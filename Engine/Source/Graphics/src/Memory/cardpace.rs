use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::{D3D12_FENCE_FLAG_NONE, ID3D12Fence};

use crate::present_queue::Graphics as _;

type Ms = f64;

const NEEDS: usize = 24;
const NEEDS_LEAST: usize = 8;
const AHEAD: Ms = 2.0;
const SOONER: Ms = 2.0;
const LATER: Ms = 1.0;
const LONGEST: Ms = 40.0;
const APART: Ms = 250.0;

#[derive(Clone, Copy, Debug, Default)]
struct Frame {
    id: u64,
    step: Ms,
    sent: Option<Ms>,
    built: bool,
}

#[derive(Default)]
struct Pace {
    under_way: VecDeque<Frame>,
    last_step: Option<Ms>,
    last_done: Option<Ms>,
    needs: VecDeque<Ms>,
    works: VecDeque<Ms>,
    steps: VecDeque<Ms>,
    whole: (u32, Ms),
    idle: Ms,
}

fn keep(of: &mut VecDeque<Ms>, value: Ms, most: usize) {
    of.push_back(value);
    while of.len() > most {
        of.pop_front();
    }
}

fn middle(of: impl Iterator<Item = Ms>) -> Option<Ms> {
    let mut all: Vec<Ms> = of.collect();
    all.sort_by(f64::total_cmp);
    all.get(all.len() / 2).copied()
}

fn largest_need(needs: &VecDeque<Ms>) -> Option<Ms> {
    if needs.len() < NEEDS_LEAST {
        return None;
    }
    let mut all: Vec<Ms> = needs.iter().copied().collect();
    all.sort_by(|a, b| b.total_cmp(a));
    let rest = all[2];
    let far = rest + (rest * 0.25).max(4.0);
    all.into_iter().find(|&need| need <= far)
}

impl Pace {
    fn frame(&self) -> Option<Ms> {
        middle(self.steps.iter().rev().take(12).copied())
    }

    fn work(&self) -> Option<Ms> {
        middle(self.works.iter().rev().take(5).copied())
    }

    fn free(&self, now: Ms) -> Option<Ms> {
        let work = self.work()?;
        let need = middle(self.needs.iter().copied())?;
        let mut free = self.last_done?;
        for frame in &self.under_way {
            free = (free.max(frame.sent.unwrap_or(frame.step + need)) + work).max(now);
        }
        Some(free)
    }

    fn begin_at(&self, now: Ms) -> Option<Ms> {
        let (last, frame, work) = (self.last_step?, self.frame()?, self.work()?);
        let wanted = self.free(now)? - largest_need(&self.needs)? - AHEAD;
        let at = wanted.clamp(last + frame.min(work) - SOONER, last + frame + LATER);
        Some(at.clamp(now, now + frame.min(LONGEST)))
    }

    fn began(&mut self, id: u64, now: Ms) {
        if let Some(last) = self.last_step.replace(now) {
            let step = now - last;
            if step > APART {
                *self = Pace { last_step: Some(now), whole: self.whole, idle: self.idle, ..Pace::default() };
            } else {
                keep(&mut self.steps, step, NEEDS);
            }
        }
        self.under_way.retain(|f| f.built);
        self.under_way.push_back(Frame { id, step: now, ..Frame::default() });
    }

    fn built(&mut self, id: u64) {
        if let Some(frame) = self.under_way.iter_mut().find(|f| f.id == id) {
            frame.built = true;
        }
    }

    fn sent(&mut self, id: u64, now: Ms) {
        if let Some(frame) = self.under_way.iter_mut().find(|f| f.id == id && f.sent.is_none()) {
            frame.sent = Some(now);
            let need = now - frame.step;
            keep(&mut self.needs, need, NEEDS);
        }
    }

    fn done(&mut self, id: u64, now: Ms) -> Option<Ms> {
        let mut idle = None;
        while let Some(frame) = self.under_way.front().copied().filter(|f| f.id <= id) {
            self.under_way.pop_front();
            let Some(sent) = frame.sent.filter(|_| frame.id == id) else { continue };
            if let Some(last) = self.last_done {
                let work = now - last.max(sent);
                if work < APART {
                    keep(&mut self.works, work.max(0.0), NEEDS);
                    let stood = (sent - last).max(0.0);
                    self.idle += stood;
                    idle = Some(stood);
                }
            }
            self.whole = (self.whole.0 + 1, self.whole.1 + now - frame.step);
        }
        self.last_done = Some(now);
        idle
    }
}

const PLAIN: Ms = 3_000.0;
const CHECK: Ms = 10_000.0;
const BACK: Ms = 30_000.0;
const BACK_MOST: Ms = 480_000.0;
const FRAMES_LEAST: u32 = 30;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Turn {
    Plain,
    Paced,
    Back(Ms),
}

#[derive(Clone, Copy, Debug, Default)]
struct Sum {
    frames: u32,
    step: Ms,
    idle: Ms,
}

impl Sum {
    fn mean(&self) -> (Ms, Ms) {
        let n = f64::from(self.frames.max(1));
        (self.step / n, self.idle / n)
    }
}

struct Judge {
    turn: Turn,
    since: Option<Ms>,
    now: Sum,
    plain: Option<(Ms, Ms)>,
    back: Ms,
    shows: VecDeque<bool>,
}

impl Default for Judge {
    fn default() -> Self {
        Judge { turn: Turn::Plain, since: None, now: Sum::default(), plain: None, back: BACK, shows: VecDeque::new() }
    }
}

fn slower(plain: (Ms, Ms), paced: (Ms, Ms)) -> bool {
    let more = paced.0 - plain.0;
    more > (plain.0 * 0.02).max(0.5) && paced.1 - plain.1 > more * 0.25
}

impl Judge {
    fn turn(&mut self, turn: Turn, now: Ms) {
        self.turn = turn;
        self.since = Some(now);
        self.now = Sum::default();
    }

    fn give_back(&mut self, now: Ms) -> Ms {
        let long = self.back;
        self.back = (self.back * 2.0).min(BACK_MOST);
        self.shows.clear();
        self.turn(Turn::Back(now + long), now);
        long
    }

    fn shown(&mut self, took: Ms, frame: Ms) -> bool {
        self.shows.push_back(took > (frame * 0.25).max(8.0));
        while self.shows.len() > NEEDS {
            self.shows.pop_front();
        }
        self.shows.len() == NEEDS && self.shows.iter().filter(|&&b| b).count() * 3 >= NEEDS
    }

    fn step(&mut self, step: Ms, now: Ms) -> Option<String> {
        let since = *self.since.get_or_insert(now);
        self.now.frames += 1;
        self.now.step += step;
        match self.turn {
            Turn::Back(until) => {
                if now >= until {
                    self.turn(Turn::Plain, now);
                }
                None
            }
            Turn::Plain => {
                if now - since < PLAIN || self.now.frames < FRAMES_LEAST {
                    return None;
                }
                self.plain = Some(self.now.mean());
                self.turn(Turn::Paced, now);
                Some(format!("paces now; without it a frame took {:.1} ms", self.plain?.0))
            }
            Turn::Paced => {
                if now - since < CHECK || self.now.frames < FRAMES_LEAST {
                    return None;
                }
                let (plain, paced) = (self.plain?, self.now.mean());
                if slower(plain, paced) {
                    let long = self.give_back(now);
                    return Some(format!(
                        "a frame took {:.1} ms and {:.1} without it, the card stood {:.1} ms and {:.1}; given back for {:.0} s",
                        paced.0,
                        plain.0,
                        paced.1,
                        plain.1,
                        long / 1e3
                    ));
                }
                self.back = BACK;
                self.turn(Turn::Paced, now);
                None
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Asked {
    Off,
    Log,
    Auto,
}

fn asked_from(value: Option<&str>) -> Asked {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("" | "0" | "off" | "false" | "no") => Asked::Off,
        Some("log") => Asked::Log,
        Some("auto" | "1" | "on" | "true" | "yes") => Asked::Auto,
        Some(other) => {
            tracing::warn!("LEILA_CARD_PACE: {other:?} is not auto, log or 0; off");
            Asked::Off
        }
    }
}

fn asked() -> Asked {
    static ASKED: OnceLock<Asked> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let asked = asked_from(std::env::var("LEILA_CARD_PACE").ok().as_deref());
        if asked != Asked::Off {
            tracing::info!(?asked, "card pace: a game step waits for the card while frames are generated (LEILA_CARD_PACE)");
        }
        asked
    })
}

fn ms(at: Instant) -> Ms {
    static FIRST: OnceLock<Instant> = OnceLock::new();
    at.saturating_duration_since(*FIRST.get_or_init(|| at)).as_secs_f64() * 1e3
}

#[derive(Default)]
struct State {
    pace: Pace,
    judge: Judge,
    id: u64,
    ticking: bool,
    built: Option<u64>,
    posted: VecDeque<u64>,
    current: Option<u64>,
    line: Option<Ms>,
    waited: (u32, Ms),
}

const POSTED: usize = 4;

static STATE: Mutex<Option<State>> = Mutex::new(None);
static FIRST_DUE: AtomicBool = AtomicBool::new(false);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    f(state().get_or_insert_default())
}

fn limit() -> Ms {
    let cap = match crate::frame::target_fps() {
        0 => 0.0,
        fps => 1e3 / f64::from(fps),
    };
    cap.max(crate::frame::interval_us() as f64 / 1e3).max(crate::reflex::limit_ms())
}

fn limited(frame: Ms, limit: Ms) -> bool {
    frame <= limit * 1.04
}

pub(crate) fn tick_begin() -> bool {
    let asked = asked();
    if asked == Asked::Off {
        return false;
    }
    if crate::reflex::pictures_a_frame() <= 1 || crate::xefg::latency() {
        *state() = None;
        FIRST_DUE.store(false, Relaxed);
        return false;
    }
    let limit = limit();
    let now = ms(Instant::now());
    let (at, paces) = with(|s| {
        let paces = asked == Asked::Auto
            && s.judge.turn == Turn::Paced
            && s.pace.frame().is_some_and(|frame| !limited(frame, limit));
        (if paces { s.pace.begin_at(now) } else { None }, paces)
    });
    if let Some(wait) = at.map(|at| at - now).filter(|&wait| wait > 0.05) {
        let _zone = leila_tracy::zone!("card pace: a step waits for the card");
        std::thread::sleep(Duration::from_secs_f64(wait / 1e3));
    }
    let began = ms(Instant::now());
    with(|s| {
        let step = s.pace.last_step.map(|last| began - last).filter(|&step| step <= APART);
        s.id += 1;
        s.ticking = true;
        s.pace.began(s.id, began);
        s.waited = (s.waited.0 + 1, s.waited.1 + began - now);
        if let Some(step) = step
            && asked == Asked::Auto
            && let Some(said) = s.judge.step(step, began)
        {
            tracing::info!("card pace: {said}");
        }
        s.say(began);
    });
    paces && at.is_some()
}

impl State {
    fn say(&mut self, now: Ms) {
        let since = *self.line.get_or_insert(now);
        if now - since < 10_000.0 {
            return;
        }
        let (whole, waited) = (std::mem::take(&mut self.pace.whole), std::mem::take(&mut self.waited));
        let (n, stood) = (f64::from(whole.0.max(1)), std::mem::take(&mut self.pace.idle));
        self.line = Some(now);
        tracing::info!(
            "card pace ({}): from a step to its frame made on the card {:.1} ms, a frame {:.1} ms, the card's part {:.1}; a \
             step waits {:.1} ms and its first work comes {:.1} ms after it; the card stood {:.2} ms a frame before it",
            match self.judge.turn {
                Turn::Paced => "on",
                Turn::Plain => "looking",
                Turn::Back(_) => "given back",
            },
            whole.1 / n,
            self.pace.frame().unwrap_or(0.0),
            self.pace.work().unwrap_or(0.0),
            waited.1 / f64::from(waited.0.max(1)),
            largest_need(&self.pace.needs).unwrap_or(0.0),
            stood / n,
        );
    }
}

pub(crate) fn tick_end() {
    if asked() != Asked::Off
        && let Some(s) = state().as_mut()
    {
        s.ticking = false;
    }
}

pub(crate) fn frame_built() {
    if asked() == Asked::Off {
        return;
    }
    if let Some(s) = state().as_mut().filter(|s| s.ticking) {
        s.pace.built(s.id);
        s.built = Some(s.id);
    }
}

pub(crate) fn frame_posted(new: bool) {
    if asked() == Asked::Off {
        return;
    }
    if let Some(s) = state().as_mut() {
        let built = s.built.take();
        if new {
            s.posted.push_back(built.unwrap_or(0));
            while s.posted.len() > POSTED {
                s.posted.pop_front();
            }
        }
    }
}

pub(crate) fn submit_begin() {
    if asked() == Asked::Off {
        return;
    }
    if let Some(s) = state().as_mut() {
        s.current = s.posted.pop_front().filter(|&id| id != 0);
        FIRST_DUE.store(s.current.is_some(), Relaxed);
    }
}

#[inline]
pub(crate) fn sent() {
    if FIRST_DUE.load(Relaxed) && FIRST_DUE.swap(false, Relaxed) {
        let now = ms(Instant::now());
        if let Some(s) = state().as_mut()
            && let Some(id) = s.current
        {
            s.pace.sent(id, now);
        }
    }
}

pub(crate) fn shown(took: Duration) {
    if asked() != Asked::Auto {
        return;
    }
    if let Some(s) = state().as_mut() {
        let Some(frame) = s.pace.frame() else { return };
        if s.judge.turn == Turn::Paced && s.judge.shown(took.as_secs_f64() * 1e3, frame) {
            let now = ms(Instant::now());
            let long = s.judge.give_back(now);
            tracing::info!("card pace: showing a picture blocks; given back for {:.0} s", long / 1e3);
        }
    }
}

pub(crate) fn presented() {
    if asked() == Asked::Off {
        return;
    }
    let Some(id) = state().as_mut().and_then(|s| s.current.take()) else { return };
    let (Some(host), Some(watch)) = (crate::host::host(), watch()) else { return };
    let mut next = watch.next.lock().unwrap_or_else(|e| e.into_inner());
    *next += 1;
    if host.signal(&watch.fence, *next).is_ok() {
        let _ = watch.to.send((id, *next));
    }
}

struct Watch {
    fence: ID3D12Fence,
    next: Mutex<u64>,
    to: mpsc::Sender<(u64, u64)>,
}

fn watch() -> Option<&'static Watch> {
    static WATCH: OnceLock<Option<Watch>> = OnceLock::new();
    WATCH
        .get_or_init(|| {
            let fence: ID3D12Fence = unsafe { crate::host::host()?.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
            let (to, from) = mpsc::channel();
            let watched = fence.clone();
            std::thread::Builder::new().name("leila-card-pace".into()).spawn(move || watcher(&watched, &from)).ok()?;
            Some(Watch { fence, next: Mutex::new(0), to })
        })
        .as_ref()
}

fn watcher(fence: &ID3D12Fence, from: &mpsc::Receiver<(u64, u64)>) {
    crate::host::frame_thread();
    while let Ok((id, value)) = from.recv() {
        if unsafe { fence.SetEventOnCompletion(value, HANDLE::default()) }.is_err() {
            return;
        }
        let now = ms(Instant::now());
        if let Some(s) = state().as_mut()
            && let Some(idle) = s.pace.done(id, now)
        {
            s.judge.now.idle += idle;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Title {
        pace: Pace,
        now: Ms,
        card: Ms,
        done: VecDeque<(u64, Ms)>,
        id: u64,
        steps: Vec<Ms>,
        whole: Vec<Ms>,
    }

    impl Title {
        fn new() -> Self {
            Title { pace: Pace::default(), now: 0.0, card: 0.0, done: VecDeque::new(), id: 0, steps: Vec::new(), whole: Vec::new() }
        }

        fn land(&mut self, until: Ms) {
            while let Some(&(id, at)) = self.done.front().filter(|d| d.1 <= until) {
                self.done.pop_front();
                self.pace.done(id, at);
            }
        }

        fn frame(&mut self, paced: bool, cpu: Ms, need: Ms, work: Ms) {
            while self.done.len() >= 2 {
                let at = self.done[0].1;
                self.now = self.now.max(at);
                self.land(at);
            }
            self.land(self.now);
            if paced && let Some(at) = self.pace.begin_at(self.now) {
                assert!(at >= self.now && at <= self.now + LONGEST);
                self.now = at;
                self.land(at);
            }
            self.id += 1;
            let step = self.now;
            self.steps.push(step);
            self.pace.began(self.id, step);
            self.pace.built(self.id);
            let sent = step + need;
            self.pace.sent(self.id, sent);
            self.card = self.card.max(sent) + work;
            self.done.push_back((self.id, self.card));
            self.whole.push(self.card - step);
            self.now = step + cpu;
        }

        fn mean(of: &[Ms]) -> Ms {
            of.iter().sum::<Ms>() / of.len() as Ms
        }

        fn last(&self, n: usize) -> (Ms, Ms) {
            let s = &self.steps[self.steps.len() - n - 1..];
            ((s[n] - s[0]) / n as Ms, Self::mean(&self.whole[self.whole.len() - n..]))
        }
    }

    #[test]
    fn steady_frames_keep_their_rate_and_come_sooner_from_step_to_picture() {
        let (mut plain, mut paced) = (Title::new(), Title::new());
        for _ in 0..200 {
            plain.frame(false, 20.0, 25.0, 50.0);
            paced.frame(true, 20.0, 25.0, 50.0);
        }
        let (a, b) = (plain.last(60), paced.last(60));
        assert!((b.0 - a.0).abs() < 0.2, "a frame {a:?} {b:?}");
        assert!(b.1 < a.1 - 15.0, "from step to picture {a:?} {b:?}");
        assert!((b.1 - (25.0 + AHEAD + 50.0)).abs() < 1.5, "{b:?}");
    }

    #[test]
    fn a_title_its_own_threads_hold_back_never_waits() {
        let (mut plain, mut paced) = (Title::new(), Title::new());
        for _ in 0..200 {
            plain.frame(false, 40.0, 30.0, 20.0);
            paced.frame(true, 40.0, 30.0, 20.0);
        }
        assert!((paced.last(60).0 - plain.last(60).0).abs() < 0.1);
    }

    #[test]
    fn needs_that_vary_and_one_hitch_cost_next_to_nothing() {
        let run = |paced: bool| {
            let mut t = Title::new();
            for i in 0..400u32 {
                let need = 22.0 + f64::from(i * 7 % 5);
                let work = 50.0 + f64::from(i * 11 % 7) - 3.0;
                let (cpu, need) = if i == 200 { (180.0, 160.0) } else { (20.0, need) };
                t.frame(paced, cpu, need, work);
            }
            (t.last(150), t.steps[399] - t.steps[199])
        };
        let (plain, paced) = (run(false), run(true));
        assert!(paced.0.0 < plain.0.0 * 1.02, "{plain:?} {paced:?}");
        assert!(paced.1 < plain.1 + 40.0, "over the hitch {plain:?} {paced:?}");
        assert!(paced.0.1 < plain.0.1 - 10.0);
    }

    #[test]
    fn a_lighter_place_is_followed_at_once_and_steps_stay_even() {
        let mut t = Title::new();
        for i in 0..200 {
            t.frame(true, 15.0, 15.0, if i < 100 { 50.0 } else { 30.0 });
        }
        assert!((t.last(60).0 - 30.0).abs() < 0.3, "{:?}", t.last(60));
        let gaps: Vec<Ms> = t.steps.windows(2).skip(60).take(30).map(|w| w[1] - w[0]).collect();
        assert!(gaps.iter().all(|g| (g - 50.0).abs() < 2.5), "{gaps:?}");
    }

    #[test]
    fn up_to_two_needs_far_above_the_rest_do_not_count() {
        let mut needs: VecDeque<Ms> = (0..20).map(|i| 20.0 + f64::from(i % 3)).collect();
        assert_eq!(largest_need(&needs), Some(22.0));
        needs.push_back(90.0);
        needs.push_back(70.0);
        assert_eq!(largest_need(&needs), Some(22.0));
        needs.push_back(80.0);
        assert_eq!(largest_need(&needs), Some(80.0));
        assert_eq!(largest_need(&needs.iter().copied().take(7).collect()), None);
    }

    #[test]
    fn a_step_that_builds_nothing_and_a_load_leave_no_frame_behind() {
        let mut t = Title::new();
        for _ in 0..30 {
            t.frame(true, 20.0, 25.0, 50.0);
        }
        t.pace.began(1000, t.now);
        t.pace.began(1001, t.now + 1.0);
        assert!(t.pace.under_way.iter().all(|f| f.built || f.id == 1001));
        t.pace.began(1002, t.now + 5_000.0);
        assert_eq!((t.pace.under_way.len(), t.pace.begin_at(t.now + 5_001.0)), (1, None));
    }

    #[test]
    fn slower_frames_give_the_pace_back_and_a_heavier_place_does_not() {
        let run = |judge: &mut Judge, from: Ms, long: Ms, step: Ms, idle: Ms| {
            let mut now = from;
            while now < from + long {
                now += step;
                judge.now.idle += idle;
                judge.step(step, now);
            }
            now
        };
        let mut judge = Judge::default();
        let now = run(&mut judge, 0.0, 3_200.0, 50.0, 0.0);
        assert_eq!(judge.turn, Turn::Paced);
        let now = run(&mut judge, now, 10_500.0, 58.0, 0.0);
        assert_eq!(judge.turn, Turn::Paced);
        let now = run(&mut judge, now, 11_000.0, 53.0, 2.0);
        assert!(matches!(judge.turn, Turn::Back(until) if until > now + 25_000.0));
        let now = run(&mut judge, now, 34_000.0, 50.0, 0.0);
        assert_eq!(judge.turn, Turn::Paced);
        run(&mut judge, now, 11_000.0, 53.0, 2.0);
        assert!(matches!(judge.turn, Turn::Back(_)) && judge.back == 4.0 * BACK);
    }

    #[test]
    fn a_present_that_blocks_is_told_from_single_long_ones() {
        let mut judge = Judge::default();
        assert!(!(0..100).any(|i| judge.shown(if i % 5 == 0 { 30.0 } else { 0.3 }, 50.0)));
        assert!((0..24).any(|_| judge.shown(14.0, 50.0)));
    }

    #[test]
    fn a_limit_that_holds_the_frame_is_left_alone() {
        assert!(limited(33.4, 33.3) && limited(16.7, 16.7));
        assert!(!limited(50.0, 33.3) && !limited(50.0, 0.0));
    }

    #[test]
    fn the_word_is_off_unless_asked() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("what")] {
            assert_eq!(asked_from(off), Asked::Off);
        }
        assert_eq!((asked_from(Some(" Auto ")), asked_from(Some("1")), asked_from(Some("log"))), (Asked::Auto, Asked::Auto, Asked::Log));
    }
}
