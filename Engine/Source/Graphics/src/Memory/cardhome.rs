use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

use crate::cardwindow::Speeds;

const TILE: u64 = 1 << 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Leave {
    Never,
    Lost,
    After(u64),
}

fn leave_of(text: Option<&str>) -> Leave {
    match text.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => Leave::Never,
        Some(t) => t.parse::<u32>().map_or(Leave::Lost, |s| Leave::After(u64::from(s) * 1000)),
        None => Leave::Lost,
    }
}

pub(crate) fn asked() -> Leave {
    static ASKED: OnceLock<Leave> = OnceLock::new();
    *ASKED.get_or_init(|| leave_of(std::env::var("LEILA_CARD_WINDOW_LEAVE").ok().as_deref()))
}

static PINNED: AtomicBool = AtomicBool::new(false);
static WANTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn due() -> bool {
    WANTED.load(Relaxed) && crate::heapfeed::movable() && WANTED.swap(false, Relaxed)
}

const LOOKS: u32 = 10;
const QUIET_MS: u64 = 30_000;
const BETWEEN_MS: u64 = 300_000;
const AGAIN_MS: u64 = 60_000;
const AGAIN_MOST_MS: u64 = 480_000;
const BACK_AGAIN_MS: u64 = 300_000;
const BACK_MOST: u32 = 3;
const PLAY_DRAWS: f64 = 1000.0;
const SOUND: u32 = 2;
const ASKS: u32 = 12;

fn room_for(used: u64, target: u64, bytes: u64) -> bool {
    used.saturating_add(bytes) <= target
}

fn sound(yes: u32, no: u32, asks: u32) -> Option<bool> {
    if no > 0 {
        Some(false)
    } else if yes >= SOUND {
        Some(true)
    } else {
        (asks >= ASKS).then_some(false)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    InWindow,
    Lost,
    Trying,
    Ready,
    Own,
    OwnLost,
    Back,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum To {
    Own,
    Window,
}

#[derive(Clone, Copy, Debug, Default)]
struct Look {
    now: u64,
    news: Option<bool>,
    asked: bool,
    back: bool,
    card: Option<(u64, u64)>,
    bytes: u64,
    loaded: u64,
    trial: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Try(To),
    Drop,
    Move,
}

struct Moves {
    state: State,
    own: bool,
    lost: bool,
    asked: bool,
    to: To,
    looks: u32,
    changed: u64,
    moved: Option<u64>,
    wait: u64,
    fails: u32,
    backs: u32,
    back_wait: u64,
}

static MOVES: Mutex<Moves> = Mutex::new(Moves::new());

impl Moves {
    const fn new() -> Moves {
        Moves {
            state: State::InWindow,
            own: false,
            lost: false,
            asked: false,
            to: To::Own,
            looks: 0,
            changed: 0,
            moved: None,
            wait: 0,
            fails: 0,
            backs: 0,
            back_wait: 0,
        }
    }

    fn rest(&self) -> State {
        match (self.own, self.lost || self.asked) {
            (false, false) => State::InWindow,
            (false, true) => State::Lost,
            (true, false) => State::Own,
            (true, true) => State::OwnLost,
        }
    }

    fn failed(&mut self, now: u64) {
        self.wait = now + (AGAIN_MS << self.fails.min(3)).min(AGAIN_MOST_MS);
        self.fails += 1;
        self.looks = 0;
        self.state = self.rest();
    }

    fn may_go_back(&self, now: u64) -> bool {
        self.own && self.state != State::Back && !self.goes_back() && self.backs < BACK_MOST && now >= self.back_wait
    }

    fn goes_back(&self) -> bool {
        self.to == To::Window && matches!(self.state, State::Trying | State::Ready)
    }

    fn step(&mut self, l: Look) -> Option<Act> {
        if let Some(lost) = l.news {
            self.lost = lost;
            self.changed = l.now;
            self.looks = 0;
        }
        self.asked |= l.asked;
        match self.state {
            State::Back => None,
            State::InWindow | State::Lost | State::Own | State::OwnLost => {
                self.state = self.rest();
                if l.back && self.may_go_back(l.now) {
                    self.backs += 1;
                    (self.state, self.to) = (State::Trying, To::Window);
                    return Some(Act::Try(To::Window));
                }
                let room = l.card.is_some_and(|(used, target)| room_for(used, target, l.bytes));
                self.looks = if room { self.looks + 1 } else { 0 };
                let since = |at: u64, ms: u64| l.now >= at.saturating_add(ms);
                let due = matches!(self.state, State::Lost | State::OwnLost)
                    && self.looks >= LOOKS
                    && since(self.changed, QUIET_MS)
                    && since(l.loaded, QUIET_MS)
                    && since(self.wait, 0)
                    && self.moved.is_none_or(|at| since(at, BETWEEN_MS));
                due.then(|| {
                    (self.state, self.to) = (State::Trying, To::Own);
                    Act::Try(To::Own)
                })
            }
            State::Trying | State::Ready if self.to == To::Window => match l.trial {
                Some(true) if self.state == State::Trying => {
                    self.state = State::Ready;
                    Some(Act::Move)
                }
                Some(false) => {
                    self.back_wait = l.now + BACK_AGAIN_MS;
                    self.state = self.rest();
                    Some(Act::Drop)
                }
                _ => None,
            },
            State::Trying | State::Ready => {
                let room = l.card.is_some_and(|(used, target)| room_for(used, target, 0));
                if !(self.lost || self.asked) {
                    self.looks = 0;
                    self.state = self.rest();
                    Some(Act::Drop)
                } else if !room || l.trial == Some(false) {
                    self.failed(l.now);
                    Some(Act::Drop)
                } else if l.trial == Some(true) && self.state == State::Trying {
                    self.state = State::Ready;
                    Some(Act::Move)
                } else {
                    None
                }
            }
        }
    }

    fn moved(&mut self, to: To, done: bool, now: u64) {
        (self.changed, self.looks) = (now, 0);
        if !done {
            self.wait = now + BETWEEN_MS;
            if to == To::Window {
                self.back_wait = now + BACK_AGAIN_MS;
            }
            self.state = self.rest();
            return;
        }
        self.moved = Some(now);
        (self.own, self.lost, self.asked, self.fails, self.wait) = (true, false, false, 0, 0);
        self.state = if to == To::Window { State::Back } else { State::Own };
    }
}

pub(crate) struct Trial {
    pub(crate) to: To,
    pub(crate) heap: ID3D12Heap,
    pub(crate) probe: crate::cardwindow::Probe,
    pub(crate) speeds: Speeds,
    pub(crate) asks: u32,
}

enum Place {
    None,
    Made(u64),
    Known(Result<Trial, &'static str>),
}

static PLACE: Mutex<Place> = Mutex::new(Place::None);

fn place() -> std::sync::MutexGuard<'static, Place> {
    PLACE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn tried(host: &crate::host::Host, to: To, bytes: u64, wanted: impl Fn() -> bool) -> Result<Trial, &'static str> {
    let pool = crate::hostmem::Pool::FedHeap;
    let (heap, rank) = match to {
        To::Own => (host.buffer_heap(pool, bytes).ok_or("no such heap")?, crate::residency::Priority::Critical),
        To::Window => (host.window_heap(pool, bytes).ok_or("the driver refused such a heap")?, crate::residency::Priority::Elevated),
    };
    crate::residency::set_heap(&host.device, &heap, rank);
    crate::cardroom::stays(&host.device, &heap);
    let mut probe = match crate::cardwindow::Probe::new(&host.device, &heap, bytes) {
        Ok(probe) => probe,
        Err(e) => {
            tracing::warn!(error = %e, "card window (LEILA_CARD_WINDOW_LEAVE): a new place for the graphics heap could not be timed; not used");
            return Err("the new place could not be timed");
        }
    };
    let mut speeds = probe.ask();
    let (mut yes, mut no, mut asks) = (0, 0, 0);
    while speeds.is_some() && wanted() {
        speeds = probe.ask();
        let Some(s) = speeds else { break };
        asks += 1;
        match crate::cardwindow::told(s) {
            Some(true) => yes += 1,
            Some(false) => no += 1,
            None => {}
        }
        let sound = if to == To::Window { Some(true) } else { sound(yes, no, asks) };
        match sound {
            Some(true) => return Ok(Trial { to, heap, probe, speeds: s, asks }),
            Some(false) => {
                tracing::info!(
                    "card window (LEILA_CARD_WINDOW_LEAVE): a new place of {} MiB for the graphics heap is not the card's memory \
                     ({}; {yes} of {asks} answers said it was, {no} the PC's): freed, the heap stays where it is",
                    bytes >> 20,
                    s.said(),
                );
                return Err("the new place is not the card's memory");
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    if speeds.is_none() {
        tracing::warn!("card window (LEILA_CARD_WINDOW_LEAVE): the card did not answer for the new place; the graphics heap stays where it is");
        PINNED.store(true, Relaxed);
        std::mem::forget((probe, heap));
        return Err("the card did not answer");
    }
    Err("not wanted any more")
}

fn try_place(to: To, bytes: u64) {
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    let number = NUMBER.fetch_add(1, Relaxed);
    *place() = Place::Made(number);
    let wanted = move || matches!(*place(), Place::Made(n) if n == number);
    let started = std::thread::Builder::new().name("leila-card-home".into()).spawn(move || {
        let trial = crate::host::host_if_initialized().ok_or("no host").and_then(|host| tried(host, to, bytes, wanted));
        let mut place = place();
        if matches!(*place, Place::Made(n) if n == number) {
            *place = Place::Known(trial);
        }
    });
    if started.is_err() {
        *place() = Place::Known(Err("no thread to try it with"));
    }
}

fn say_back_failed(why: &str) {
    let tries = MOVES.lock().unwrap_or_else(|e| e.into_inner()).backs;
    let next = if !can() {
        "it cannot move any more in this run".to_owned()
    } else if tries < BACK_MOST {
        format!("tried again after {} minutes at the earliest", BACK_AGAIN_MS / 60_000)
    } else {
        "not tried again in this run".to_owned()
    };
    tracing::warn!(
        "card window (LEILA_CARD_WINDOW_LEAVE): the graphics heap did not go back to a heap of the window's kind: {why} (try \
         {tries} of {BACK_MOST}; {next})"
    );
}

pub(crate) fn taken() -> Option<Trial> {
    let mut place = place();
    match std::mem::replace(&mut *place, Place::None) {
        Place::Known(trial) => trial.ok(),
        other => {
            *place = other;
            None
        }
    }
}

static LOADED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn drew(draws: f64) {
    if draws < PLAY_DRAWS {
        LOADED.store(crate::host::now_ms(), Relaxed);
    }
}

pub(crate) fn plays(now: u64) -> bool {
    now >= LOADED.load(Relaxed) + QUIET_MS
}

static BACK: AtomicBool = AtomicBool::new(false);

pub(crate) fn may_go_back() -> bool {
    can() && MOVES.lock().unwrap_or_else(|e| e.into_inner()).may_go_back(crate::host::now_ms())
}

pub(crate) fn back() -> bool {
    let may = may_go_back();
    if may {
        BACK.store(true, Relaxed);
    }
    may
}

pub(crate) fn goes_back() -> bool {
    can() && (BACK.load(Relaxed) || MOVES.lock().unwrap_or_else(|e| e.into_inner()).goes_back())
}

pub(crate) fn has_left() -> bool {
    MOVES.lock().unwrap_or_else(|e| e.into_inner()).own
}

pub(crate) fn state() -> (State, Option<u64>) {
    let moves = MOVES.lock().unwrap_or_else(|e| e.into_inner());
    (moves.state, moves.moved.map(|at| crate::host::now_ms().saturating_sub(at)))
}

const SAID_MS: u64 = 300_000;

pub(crate) fn second(now: u64, bytes: u64, news: Option<bool>, asked: bool) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    let mut moves = MOVES.lock().unwrap_or_else(|e| e.into_inner());
    if !can() {
        if news == Some(true) {
            tracing::info!("card window (LEILA_CARD_WINDOW_LEAVE): the graphics heap cannot move in this run; it is written where it lies");
        }
        let failed = moves.goes_back().then(|| match &*place() {
            Place::Known(Err(why)) => Some(*why),
            _ => None,
        });
        if let Some(Some(why)) = failed {
            moves.state = moves.rest();
            *place() = Place::None;
            drop(moves);
            say_back_failed(why);
        }
        return;
    }
    let (trial, why) = match &*place() {
        Place::Known(trial) => (Some(trial.is_ok()), trial.as_ref().err().copied()),
        _ => (None, None),
    };
    let card = crate::cardmem::figures().map(|f| (f.used, f.target()));
    let before = moves.state;
    let look = Look { now, news, asked, back: BACK.swap(false, Relaxed), card, bytes, loaded: LOADED.load(Relaxed), trial };
    let went_back = moves.goes_back();
    let act = moves.step(look);
    if look.back && moves.to == To::Own && matches!(moves.state, State::Trying | State::Ready) {
        BACK.store(true, Relaxed);
    }
    let after = moves.state;
    let (fails, looks) = (moves.fails, moves.looks);
    let wait = moves.wait.saturating_sub(now) / 1000;
    drop(moves);
    let waits = matches!(after, State::Lost | State::OwnLost);
    if after != before || waits && now >= SAID.load(Relaxed) + SAID_MS {
        SAID.store(now, Relaxed);
        let [used, target] = card.map_or([0; 2], |(used, target)| [used >> 20, target >> 20]);
        let room = if waits {
            format!("; it moves once {} MB more fit under the target ({looks} looks in a row did), not before {wait} s from now", bytes >> 20)
        } else {
            String::new()
        };
        tracing::info!(
            "card window (LEILA_CARD_WINDOW_LEAVE): the graphics heap: {before:?} -> {after:?}; the card {used} MB in use of a \
             target of {target} MB; {fails} places in a row were none{room}"
        );
    }
    match act {
        Some(Act::Try(to)) => try_place(to, bytes),
        Some(Act::Drop) => {
            WANTED.store(false, Relaxed);
            *place() = Place::None;
            if went_back {
                say_back_failed(why.unwrap_or("there was no place"));
            }
        }
        Some(Act::Move) => WANTED.store(true, Relaxed),
        None => {}
    }
}

pub(crate) fn moved(to: To, done: bool) {
    let now = crate::host::now_ms();
    MOVES.lock().unwrap_or_else(|e| e.into_inner()).moved(to, done, now);
    if !done && to == To::Window {
        say_back_failed("the card was not done in time or the bytes were not copied");
    }
}

struct Turner {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    sent: u64,
}

static TURNER: Mutex<Option<Turner>> = Mutex::new(None);

impl Turner {
    fn new(device: &ID3D12Device) -> windows::core::Result<Turner> {
        let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() };
        unsafe { Ok(Turner { queue: device.CreateCommandQueue(&desc)?, fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?, sent: 0 }) }
    }

    fn wait(&mut self) -> windows::core::Result<()> {
        self.sent += 1;
        unsafe { self.queue.Signal(&self.fence, self.sent)? };
        let since = Instant::now();
        while unsafe { self.fence.GetCompletedValue() } < self.sent {
            if since.elapsed() > Duration::from_secs(2) {
                return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
            }
            std::thread::sleep(Duration::from_micros(100));
        }
        Ok(())
    }

    fn turn(&self, buffer: &ID3D12Resource, heap: &ID3D12Heap, from: u64, bytes: u64) {
        let tiles = (bytes / TILE) as u32;
        let size = D3D12_TILE_REGION_SIZE { NumTiles: tiles, UseBox: false.into(), ..Default::default() };
        unsafe {
            self.queue.UpdateTileMappings(
                buffer,
                1,
                Some(&D3D12_TILED_RESOURCE_COORDINATE::default()),
                Some(&size),
                heap,
                1,
                Some(&D3D12_TILE_RANGE_FLAG_NONE),
                Some(&((from / TILE) as u32)),
                Some(&tiles),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
    }
}

fn with_turner<R>(device: &ID3D12Device, f: impl FnOnce(&mut Turner) -> windows::core::Result<R>) -> windows::core::Result<R> {
    let mut held = TURNER.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_none() {
        *held = Some(Turner::new(device)?);
    }
    f(held.as_mut().expect("just made"))
}

pub(crate) fn movable(host: &crate::host::Host, heap: &ID3D12Heap, from: u64, bytes: u64) -> Option<ID3D12Resource> {
    if asked() == Leave::Never || PINNED.load(Relaxed) || !crate::cardwindow::by_the_driver(host) || crate::host::on_wine() {
        PINNED.store(true, Relaxed);
        return None;
    }
    debug_assert!(from.is_multiple_of(TILE) && bytes.is_multiple_of(TILE));
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let made = with_turner(&host.device, |turner| {
        let mut made: Option<ID3D12Resource> = None;
        unsafe { host.device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)? };
        let made = made.ok_or_else(windows::core::Error::empty)?;
        turner.turn(&made, heap, from, bytes);
        if let Err(e) = turner.wait() {
            std::mem::forget((made, heap.clone()));
            return Err(e);
        }
        Ok(made)
    });
    match made {
        Ok(made) => Some(made),
        Err(e) => {
            tracing::info!(error = %e, "card window (LEILA_CARD_WINDOW): the graphics heap cannot be moved later on this host");
            PINNED.store(true, Relaxed);
            None
        }
    }
}

pub(crate) fn can() -> bool {
    !PINNED.load(Relaxed)
}

pub(crate) fn turn(
    host: &crate::host::Host,
    old: &ID3D12Heap,
    new: &ID3D12Heap,
    bytes: u64,
    buffers: &[(ID3D12Resource, u64, u64)],
) -> windows::core::Result<()> {
    let whole = |heap| host.uav_buffer_from(heap, 0, bytes).ok_or_else(windows::core::Error::empty);
    let (from, to) = (whole(old)?, whole(new)?);
    with_turner(&host.device, |turner| {
        unsafe {
            let kind = D3D12_COMMAND_LIST_TYPE_COPY;
            let alloc: ID3D12CommandAllocator = host.device.CreateCommandAllocator(kind)?;
            let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, kind, &alloc, None)?;
            list.CopyBufferRegion(&to, 0, &from, 0, bytes);
            list.Close()?;
            turner.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
            if let Err(e) = turner.wait() {
                std::mem::forget((alloc, list, from, to, old.clone(), new.clone()));
                return Err(e);
            }
        }
        for (buffer, from, bytes) in buffers {
            turner.turn(buffer, new, *from, *bytes);
        }
        if turner.wait().is_err() {
            std::mem::forget(old.clone());
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_leaves_when_lost_unless_told_otherwise() {
        assert_eq!([None, Some(""), Some("auto"), Some(" AUTO ")].map(leave_of), [Leave::Lost; 4]);
        assert_eq!([Some("0"), Some("off")].map(leave_of), [Leave::Never; 2]);
        assert_eq!(leave_of(Some("60")), Leave::After(60_000));
    }

    #[test]
    fn it_waits_for_a_heap_that_lies_there() {
        crate::host::alone_in_process::alone(module_path!(), "it_waits_for_a_heap_that_lies_there", &[], || {
            WANTED.store(true, Relaxed);
            assert!(!due() && WANTED.load(Relaxed));
        });
    }

    const MB: u64 = 1 << 20;
    const HEAP: u64 = 174 * MB;
    const EMPTY: Option<(u64, u64)> = Some((5315 * MB, 6786 * MB));
    const FULL: Option<(u64, u64)> = Some((7037 * MB, 6764 * MB));

    #[test]
    fn a_full_card_has_no_room_for_the_move() {
        assert!(!room_for(7037 * MB, 6764 * MB, HEAP));
        assert!(room_for(7037 * MB, 7215 * MB, HEAP));
        assert!(room_for(5315 * MB, 6786 * MB, HEAP));
        assert!(room_for(MB, 2 * MB, MB) && !room_for(MB + 1, 2 * MB, MB));
    }

    #[test]
    fn two_answers_make_a_place_and_one_unmakes_it() {
        assert_eq!([sound(0, 0, 0), sound(1, 0, 1), sound(1, 0, 11)], [None; 3]);
        assert_eq!([sound(2, 0, 2), sound(2, 0, ASKS)], [Some(true); 2]);
        assert_eq!([sound(0, 1, 1), sound(2, 1, 3), sound(1, 0, ASKS), sound(0, 0, ASKS)], [Some(false); 4]);
    }

    fn looks(m: &mut Moves, from: u64, secs: u64, look: Look) -> Option<(u64, Act)> {
        (0..secs).find_map(|i| {
            let news = look.news.filter(|_| i == 0);
            let now = from + i * 1000;
            m.step(Look { now, news, bytes: HEAP, ..look }).map(|act| (now, act))
        })
    }

    #[test]
    fn a_lost_heap_stays_on_a_full_card() {
        let mut m = Moves::new();
        let lost = Look { news: Some(true), card: FULL, ..Look::default() };
        assert_eq!(looks(&mut m, 1_000_000, 3600, lost), None);
        assert_eq!(m.state, State::Lost);
        assert_eq!(looks(&mut m, 5_000_000, 100, Look { card: None, ..Look::default() }), None);
        for i in 0..100 {
            let card = if i % LOOKS as u64 == 9 { FULL } else { EMPTY };
            assert_eq!(m.step(Look { now: 6_000_000 + i * 1000, card, bytes: HEAP, ..Look::default() }), None);
        }
        assert_eq!(m.step(Look { now: 7_000_000, news: Some(false), card: EMPTY, bytes: HEAP, ..Look::default() }), None);
        assert_eq!(m.state, State::InWindow);
        assert_eq!(looks(&mut m, 7_001_000, 100, Look { card: EMPTY, ..Look::default() }), None);
    }

    fn ready(m: &mut Moves, from: u64) -> u64 {
        let (at, act) = looks(m, from, 400, Look { news: Some(true), card: EMPTY, ..Look::default() }).unwrap();
        assert_eq!((act, m.state), (Act::Try(To::Own), State::Trying));
        assert_eq!(looks(m, at + 1000, 5, Look { card: EMPTY, ..Look::default() }), None);
        let act = m.step(Look { now: at + 6000, card: EMPTY, trial: Some(true), bytes: HEAP, ..Look::default() });
        assert_eq!((act, m.state), (Some(Act::Move), State::Ready));
        at
    }

    #[test]
    fn with_room_it_moves_after_a_quiet_time_to_a_place_that_was_tried() {
        let mut m = Moves::new();
        assert_eq!(ready(&mut m, 1_000_000), 1_000_000 + QUIET_MS);
        m.moved(To::Own, true, 1_040_000);
        assert_eq!(m.state, State::Own);
        assert_eq!(ready(&mut m, 1_100_000), 1_040_000 + BETWEEN_MS);
        let mut m = Moves::new();
        let look = Look { news: Some(true), card: EMPTY, loaded: 1_020_000, ..Look::default() };
        assert_eq!(looks(&mut m, 1_000_000, 100, look), Some((1_020_000 + QUIET_MS, Act::Try(To::Own))));
    }

    #[test]
    fn a_new_place_is_let_go_when_the_room_or_the_reason_goes() {
        let trying = || {
            let mut m = Moves::new();
            looks(&mut m, 1_000_000, 100, Look { news: Some(true), card: EMPTY, ..Look::default() }).unwrap();
            m
        };
        let now = 1_100_000;
        for (look, state) in [
            (Look { card: FULL, trial: Some(true), ..Look::default() }, State::Lost),
            (Look { card: FULL, ..Look::default() }, State::Lost),
            (Look { card: EMPTY, trial: Some(false), ..Look::default() }, State::Lost),
            (Look { card: EMPTY, trial: Some(true), news: Some(false), ..Look::default() }, State::InWindow),
        ] {
            let mut m = trying();
            assert_eq!(m.step(Look { now, bytes: HEAP, ..look }), Some(Act::Drop), "{look:?}");
            assert_eq!(m.state, state, "{look:?}");
        }
        let mut m = Moves::new();
        ready(&mut m, 1_000_000);
        assert_eq!(m.step(Look { now, card: EMPTY, trial: Some(true), bytes: HEAP, ..Look::default() }), None);
        assert_eq!(m.step(Look { now, card: FULL, trial: Some(true), bytes: HEAP, ..Look::default() }), Some(Act::Drop));
        assert_eq!(m.state, State::Lost);
    }

    #[test]
    fn it_waits_longer_after_each_place_that_was_none() {
        let mut m = Moves::new();
        let mut now = 1_000_000;
        m.step(Look { now, news: Some(true), bytes: HEAP, ..Look::default() });
        now += QUIET_MS;
        let mut waited = Vec::new();
        for _ in 0..6 {
            let (at, act) = looks(&mut m, now, 1000, Look { card: EMPTY, ..Look::default() }).unwrap();
            assert_eq!(act, Act::Try(To::Own));
            waited.push((at - now) / 1000);
            now = at;
            assert_eq!(m.step(Look { now, card: EMPTY, trial: Some(false), bytes: HEAP, ..Look::default() }), Some(Act::Drop));
        }
        assert_eq!(waited, [9, 60, 120, 240, 480, 480]);
    }

    #[test]
    fn it_goes_back_once_without_room() {
        let mut m = Moves::new();
        let back = Look { back: true, card: FULL, bytes: HEAP, ..Look::default() };
        assert_eq!(m.step(Look { now: 500_000, ..back }), None);
        ready(&mut m, 1_000_000);
        m.moved(To::Own, true, 1_040_000);
        assert_eq!(m.step(Look { now: 1_041_000, ..back }), Some(Act::Try(To::Window)));
        assert_eq!(m.step(Look { now: 1_042_000, card: FULL, trial: Some(true), ..Look::default() }), Some(Act::Move));
        m.moved(To::Window, true, 1_043_000);
        assert_eq!(m.state, State::Back);
        for news in [Some(true), Some(false), None] {
            assert_eq!(looks(&mut m, 2_000_000, 1000, Look { news, back: true, card: EMPTY, asked: true, ..Look::default() }), None);
            assert_eq!(m.state, State::Back);
        }
    }

    #[test]
    fn a_way_back_that_failed_is_tried_again_after_a_rest() {
        let back = Look { back: true, card: FULL, bytes: HEAP, ..Look::default() };
        let mut m = Moves::new();
        ready(&mut m, 1_000_000);
        m.moved(To::Own, true, 1_040_000);
        let mut now = 1_041_000;
        for i in 0..BACK_MOST {
            assert!(m.may_go_back(now) && !m.goes_back());
            assert_eq!(m.step(Look { now, ..back }), Some(Act::Try(To::Window)));
            assert!(m.goes_back() && !m.may_go_back(now));
            now += 1000;
            if i == 1 {
                assert_eq!(m.step(Look { now, card: FULL, trial: Some(true), ..Look::default() }), Some(Act::Move));
                m.moved(To::Window, false, now);
                assert_eq!(m.moved, Some(1_040_000));
            } else {
                assert_eq!(m.step(Look { now, card: FULL, trial: Some(false), ..Look::default() }), Some(Act::Drop));
            }
            assert_eq!(m.state, State::Own);
            assert_eq!(m.step(Look { now: now + BACK_AGAIN_MS - 1, ..back }), None, "not yet");
            now += BACK_AGAIN_MS;
        }
        assert!(!m.may_go_back(u64::MAX) && m.step(Look { now: now + 1_000_000, ..back }).is_none(), "tried often enough");
    }

    #[test]
    fn a_stop_that_failed_leaves_it_where_it_was_for_a_while() {
        let mut m = Moves::new();
        ready(&mut m, 1_000_000);
        m.moved(To::Own, false, 1_040_000);
        assert_eq!(m.state, State::Lost);
        let next = looks(&mut m, 1_041_000, 1000, Look { card: EMPTY, ..Look::default() });
        assert_eq!(next, Some((1_040_000 + BETWEEN_MS, Act::Try(To::Own))));
    }

    #[test]
    fn asked_for_it_goes_by_the_same_rule() {
        let mut m = Moves::new();
        let asked = Look { asked: true, card: FULL, ..Look::default() };
        assert_eq!(looks(&mut m, 1_000_000, 100, asked), None);
        assert_eq!(m.state, State::Lost);
        assert!(looks(&mut m, 2_000_000, 100, Look { asked: true, card: EMPTY, ..Look::default() }).is_some());
    }

    fn held(host: &crate::host::Host, each: u64, more: impl Fn(u64) -> bool) -> Vec<ID3D12Heap> {
        let mut held = Vec::new();
        while more(held.len() as u64 * each) {
            held.push(host.buffer_heap(crate::hostmem::Pool::FedHeap, each).expect("a heap"));
        }
        held
    }

    #[test]
    #[ignore = "started by the test of a full card"]
    fn fills_the_card() {
        let Some(mb) = std::env::var("TEST_FILL_MB").ok().and_then(|v| v.parse::<u64>().ok()) else { return };
        const EACH: u64 = 256 * MB;
        let host = crate::host::host().expect("a D3D12 device");
        let held = held(host, EACH, |had| had < mb * MB);
        let buffers: Vec<_> = held.iter().map(|heap| host.uav_buffer_from(heap, 0, EACH).expect("a buffer")).collect();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        std::thread::spawn({
            let stop = stop.clone();
            move || {
                let _ = std::io::Read::read(&mut std::io::stdin(), &mut [0]);
                stop.store(true, Relaxed);
            }
        });
        let since = Instant::now();
        let mut said = false;
        while !stop.load(Relaxed) && since.elapsed() < Duration::from_secs(120) {
            with_turner(&host.device, |turner| {
                unsafe {
                    let kind = D3D12_COMMAND_LIST_TYPE_COPY;
                    let alloc: ID3D12CommandAllocator = host.device.CreateCommandAllocator(kind)?;
                    let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, kind, &alloc, None)?;
                    for pair in buffers.chunks_exact(2) {
                        list.CopyBufferRegion(&pair[1], 0, &pair[0], 0, EACH / 8);
                    }
                    list.Close()?;
                    turner.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                    turner.wait()
                }
            })
            .expect("a copy");
            if !std::mem::replace(&mut said, true) {
                println!("FILLED");
            }
        }
    }

    #[test]
    #[ignore = "fills the memory of an NVIDIA card without a large BAR; run alone"]
    fn a_full_card_refuses_the_move_or_holds_it() {
        use std::io::BufRead;
        let host = crate::host::host().expect("a D3D12 device");
        let figures = || {
            let [budget, used, ..] = host.video_memory().expect("the system's figures");
            crate::cardmem::Figures { budget, system: budget, used, small: false }
        };
        let said = |what: &str| {
            let f = figures();
            println!("{what}: {} MB in use, target {}, budget {}", f.used / MB, f.target() / MB, f.budget / MB);
        };
        let try_it = |what: &str| {
            said(what);
            let trial = tried(host, To::Own, HEAP, || true);
            if let Ok(mut trial) = trial {
                let again = trial.probe.ask().expect("an answer");
                println!("  taken after {} answers: {}; once more: {}", trial.asks, trial.speeds.said(), again.said());
                assert_ne!(crate::cardwindow::told(again), Some(false));
                true
            } else {
                let heap = host.buffer_heap(crate::hostmem::Pool::FedHeap, HEAP).expect("a heap");
                let mut probe = crate::cardwindow::Probe::new(&host.device, &heap, HEAP).expect("a probe");
                let read: Vec<String> = (0..3).filter_map(|_| probe.ask()).map(|s| s.said()).collect();
                println!("  refused; such a heap reads at {}", read.join(" | "));
                false
            }
        };
        let moves = || {
            let mut m = Moves::new();
            let f = figures();
            looks(&mut m, 1_000_000, 200, Look { news: Some(true), card: Some((f.used, f.target())), ..Look::default() }).is_some()
        };
        assert!(moves() && try_it("empty"));
        let to_target = held(host, 128 * MB, |_| figures().used + HEAP <= figures().target());
        said("full to the target");
        assert!(!moves(), "no room under the target");
        let near = held(host, 16 * MB, |_| figures().used + HEAP + 16 * MB <= figures().budget);
        assert!(!moves());
        try_it("it still fits the budget");
        let to_budget = held(host, 128 * MB, |_| figures().used <= figures().budget);
        assert!(!moves());
        try_it("this process past its budget");
        drop((to_target, near, to_budget));
        let mut other = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "cardhome::tests::fills_the_card", "--include-ignored", "--nocapture"])
            .env("TEST_FILL_MB", "7168")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("the other process");
        let mut lines = std::io::BufReader::new(other.stdout.take().unwrap()).lines();
        assert!(lines.any(|l| l.is_ok_and(|l| l.contains("FILLED"))), "the other process holds nothing");
        for _ in 0..3 {
            println!("by the rule it moves: {}", moves());
            try_it("another process fills the card");
        }
        drop(other.stdin.take());
        other.wait().unwrap();
        assert!(moves() && try_it("empty again"));
    }
}
