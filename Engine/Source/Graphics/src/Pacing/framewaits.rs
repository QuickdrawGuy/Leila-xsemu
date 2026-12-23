use std::cell::Cell;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Call {
    Execute,
    Signal,
    Wait,
    Present,
    EventPoll,
    EventWait,
}

const CALLS: usize = 6;
const NAMES: [&str; CALLS] = [
    "ExecuteCommandLists",
    "a queue's Signal",
    "a queue's Wait",
    "the present",
    "polls of a frame event",
    "blocking waits for a frame event",
];

#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Then {
    Draw,
    Execute,
}

const SLICES: usize = 96;

static AFTER_PRESENT: [[AtomicU64; SLICES]; 2] = [const { [const { AtomicU64::new(0) }; SLICES] }; 2];

pub(crate) fn on() -> bool {
    crate::cardzones::times() || waits_only()
}

pub(crate) fn waits_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !crate::cardzones::times()
            && std::env::var("LEILA_FRAME_WAITS").is_ok_and(|value| !value.is_empty() && value != "0")
    })
}

static PRESENT_AT: AtomicU64 = AtomicU64::new(0);

fn now() -> u64 {
    static FIRST: OnceLock<Instant> = OnceLock::new();
    FIRST.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

pub(crate) fn happened(what: Then) {
    if !on() {
        return;
    }
    let ms = now().saturating_sub(PRESENT_AT.load(Relaxed)) / 1_000_000;
    AFTER_PRESENT[what as usize][(ms as usize).min(SLICES - 1)].fetch_add(1, Relaxed);
}

static IN: [[AtomicU64; 3]; CALLS] = [const { [const { AtomicU64::new(0) }; 3] }; CALLS];

static SLEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

thread_local! {
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

pub(crate) struct Timed(Option<(Call, Instant)>);

pub(crate) fn call(what: Call) -> Timed {
    if !on() || INSIDE.replace(true) {
        return Timed(None);
    }
    match what {
        Call::Present => {
            PRESENT_AT.store(now(), Relaxed);
            PRESENTER.store(u64::from(thread_id()), Relaxed);
        }
        Call::Execute => happened(Then::Execute),
        _ => {}
    }
    Timed(Some((what, Instant::now())))
}

impl Drop for Timed {
    fn drop(&mut self) {
        let Some((what, since)) = self.0 else { return };
        INSIDE.set(false);
        let us = since.elapsed().as_micros() as u64;
        let sum = &IN[what as usize];
        sum[0].fetch_add(1, Relaxed);
        sum[1].fetch_add(us, Relaxed);
        sum[2].fetch_max(us, Relaxed);
    }
}

pub(crate) fn slept(us: u64) {
    if us > 0 && on() {
        SLEPT[0].fetch_add(1, Relaxed);
        SLEPT[1].fetch_add(us, Relaxed);
    }
}

struct Fences {
    pending: Vec<(usize, u64, Instant)>,
    sums: Vec<(usize, [u64; 3])>,
}

static FENCES: Mutex<Fences> = Mutex::new(Fences { pending: Vec::new(), sums: Vec::new() });

const PENDING_MOST: usize = 4096;

pub(crate) fn signalled(fence: usize, value: u64) {
    crate::fence::asked(fence as crate::object::This, value);
    if !on() {
        return;
    }
    let mut fences = FENCES.lock().unwrap_or_else(|e| e.into_inner());
    if fences.pending.len() >= PENDING_MOST {
        fences.pending.clear();
    }
    fences.pending.push((fence, value, Instant::now()));
}

pub(crate) fn reached(fence: usize, value: u64) {
    if !on() {
        return;
    }
    let mut fences = FENCES.lock().unwrap_or_else(|e| e.into_inner());
    let Fences { pending, sums } = &mut *fences;
    pending.retain(|&(f, v, since)| {
        if f != fence || v > value {
            return true;
        }
        let us = since.elapsed().as_micros() as u64;
        let at = sums.iter().position(|s| s.0 == fence).unwrap_or_else(|| {
            sums.push((fence, [0; 3]));
            sums.len() - 1
        });
        let sum = &mut sums[at].1;
        (sum[0], sum[1], sum[2]) = (sum[0] + 1, sum[1] + us, sum[2].max(us));
        false
    });
}

const PLACES: usize = 256;

struct Place {
    at: AtomicUsize,
    sums: [AtomicU64; 4],
}

static SLEEPS: [Place; PLACES + 1] =
    [const { Place { at: AtomicUsize::new(0), sums: [const { AtomicU64::new(0) }; 4] } }; PLACES + 1];

fn place(key: usize) -> &'static [AtomicU64; 4] {
    for place in &SLEEPS[..PLACES] {
        let at = match place.at.load(Relaxed) {
            0 => place.at.compare_exchange(0, key, Relaxed, Relaxed).err().unwrap_or(key),
            at => at,
        };
        if at == key {
            return &place.sums;
        }
    }
    &SLEEPS[PLACES].sums
}

const LOOP_GAP: Duration = Duration::from_micros(100);

thread_local! {
    static LAST_SLEEP: Cell<Option<(usize, Instant)>> = const { Cell::new(None) };
}

pub fn title_sleep(at: usize, ms: u32, sleep: impl FnOnce()) {
    if !on() {
        return sleep();
    }
    let key = at + 1;
    let sums = place(key);
    let began = Instant::now();
    if let Some((last, returned)) = LAST_SLEEP.get()
        && last == key
    {
        let gap = began.duration_since(returned);
        if gap < LOOP_GAP {
            sums[2].fetch_add(gap.as_nanos() as u64, Relaxed);
        }
    }
    sleep();
    let returned = Instant::now();
    sums[0].fetch_add(1, Relaxed);
    sums[1].fetch_add(returned.duration_since(began).as_nanos() as u64, Relaxed);
    sums[3].fetch_max(u64::from(ms), Relaxed);
    LAST_SLEEP.set(Some((key, returned)));
}

fn sleeps(frames: f64) {
    let mut places: Vec<(usize, [u64; 4])> = SLEEPS
        .iter()
        .filter_map(|p| {
            let sums = p.sums.each_ref().map(|c| c.swap(0, Relaxed));
            (sums[0] > 0).then(|| (p.at.load(Relaxed), sums))
        })
        .collect();
    if places.is_empty() {
        return;
    }
    places.sort_by_key(|p| std::cmp::Reverse(p.1[1] + p.1[2]));
    let ms = |ns: u64| ns as f64 / 1e6 / frames;
    let all: u64 = places.iter().map(|p| p.1[1] + p.1[2]).sum();
    let named: Vec<String> = places
        .iter()
        .take(12)
        .map(|&(at, [calls, asleep, between, most])| {
            let place = match at {
                0 => "further places".to_owned(),
                1 => "below the title's image".to_owned(),
                at => format!("+{:#x}", at - 1),
            };
            format!(
                "{place} Sleep({most}) {:.1} calls, {:.3} ms asleep, {:.3} ms between the calls of a loop",
                calls as f64 / frames,
                ms(asleep),
                ms(between)
            )
        })
        .collect();
    tracing::info!(
        "the title's own Sleep calls (LEILA_CARD_TIMES), per frame over {frames:.0} frames, by the place in the title's image that called (the return address; the heaviest of {} places, {:.2} ms in all of them, threads added up): {}",
        places.len(),
        ms(all),
        named.join("; "),
    );
}

pub(crate) fn report(frames: f64) {
    sleeps(frames);
    thread_waits(frames);
    crate::submitzones::report(frames);
    let by_ms = |what: Then, decimals: usize| {
        let mut counts: Vec<u64> = AFTER_PRESENT[what as usize].iter().map(|c| c.swap(0, Relaxed)).collect();
        counts.truncate(counts.iter().rposition(|&n| n > 0).map_or(0, |last| last + 1));
        counts.iter().map(|&n| format!("{:.decimals$}", n as f64 / frames)).collect::<Vec<_>>().join(" ")
    };
    let (draws, executes) = (by_ms(Then::Draw, 0), by_ms(Then::Execute, 1));
    if !draws.is_empty() {
        tracing::info!(
            "the title's frame by the millisecond after its present (LEILA_CARD_TIMES), per frame over {frames:.0} frames, \
             from the first millisecond on (the {SLICES}th has all that came later): draws and dispatches recorded: {draws}; \
             ExecuteCommandLists begun: {executes}",
        );
    }
    let calls: Vec<String> = IN
        .iter()
        .zip(NAMES)
        .filter_map(|(sum, name)| {
            let [n, us, longest] = sum.each_ref().map(|c| c.swap(0, Relaxed));
            (n > 0).then(|| {
                format!("{name} {:.2} ({:.1}, {:.2})", us as f64 / 1e3 / frames, n as f64 / frames, longest as f64 / 1e3)
            })
        })
        .collect();
    let [slept, slept_us] = SLEPT.each_ref().map(|c| c.swap(0, Relaxed));
    let mut sums = std::mem::take(&mut FENCES.lock().unwrap_or_else(|e| e.into_inner()).sums);
    sums.sort_by_key(|s| std::cmp::Reverse(s.1[0]));
    let fences: Vec<String> = sums
        .iter()
        .map(|&(fence, [n, us, longest])| {
            format!(
                "{fence:#x} {:.1} a frame, {:.2} ms on average, {:.2} at most",
                n as f64 / frames,
                us as f64 / 1e3 / n.max(1) as f64,
                longest as f64 / 1e3
            )
        })
        .collect();
    if calls.is_empty() && fences.is_empty() {
        return;
    }
    tracing::info!(
        "the title's frame in the layer (LEILA_CARD_TIMES), per frame over {frames:.0} frames: its calls as ms inside (calls a \
         frame, the longest in ms): {}; of the waits for a frame event {:.1} a frame slept, {:.2} ms; from the title's signal \
         of a fence to the fence's value: {}",
        calls.join("; "),
        slept as f64 / frames,
        slept_us as f64 / 1e3 / frames,
        if fences.is_empty() { "none signalled".to_owned() } else { fences.join("; ") },
    );
}

static PRESENTER: AtomicU64 = AtomicU64::new(0);

fn thread_id() -> u32 {
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

pub fn waits_on() -> bool {
    waits_only()
}

pub const WAIT_KINDS: [&str; 4] =
    ["Sleep", "WaitForSingleObject", "WaitForSingleObjectEx", "WaitForMultipleObjects"];

const WAIT_SLOTS: usize = 2048;

struct WaitSlot {
    key: AtomicU64,
    calls: AtomicU64,
    ns: AtomicU64,
}

static WAITS: [WaitSlot; WAIT_SLOTS] = [const {
    WaitSlot { key: AtomicU64::new(0), calls: AtomicU64::new(0), ns: AtomicU64::new(0) }
}; WAIT_SLOTS];

pub fn title_wait<R>(kind: usize, at: usize, wait: impl FnOnce() -> R) -> R {
    let began = Instant::now();
    let result = wait();
    let ns = began.elapsed().as_nanos() as u64;
    let key = (u64::from(thread_id()) << 40) | ((kind as u64 & 0xF) << 36) | (at as u64 & 0xF_FFFF_FFFF);
    let mut i = (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 53) as usize % WAIT_SLOTS;
    for _ in 0..WAIT_SLOTS {
        let slot = &WAITS[i];
        let held = match slot.key.load(Relaxed) {
            0 => slot.key.compare_exchange(0, key, Relaxed, Relaxed).err().unwrap_or(key),
            held => held,
        };
        if held == key {
            slot.calls.fetch_add(1, Relaxed);
            slot.ns.fetch_add(ns, Relaxed);
            break;
        }
        i = (i + 1) % WAIT_SLOTS;
    }
    result
}

pub(crate) fn thread_name(id: u32) -> String {
    use windows_sys::Win32::System::Threading::{GetThreadDescription, OpenThread};
    unsafe {
        let thread = OpenThread(0x1000, 0, id);
        if thread.is_null() {
            return String::new();
        }
        let mut text: *mut u16 = std::ptr::null_mut();
        let mut name = String::new();
        if GetThreadDescription(thread, &mut text) >= 0 && !text.is_null() {
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            name = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            windows_sys::Win32::Foundation::LocalFree(text.cast());
        }
        windows_sys::Win32::Foundation::CloseHandle(thread);
        name
    }
}

fn thread_waits(frames: f64) {
    let mut rows: Vec<(u64, u64, u64)> = WAITS
        .iter()
        .filter_map(|slot| {
            let key = slot.key.load(Relaxed);
            let (calls, ns) = (slot.calls.swap(0, Relaxed), slot.ns.swap(0, Relaxed));
            (key != 0 && calls > 0).then_some((key, calls, ns))
        })
        .collect();
    if rows.is_empty() {
        return;
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.2));
    let presenter = PRESENTER.load(Relaxed);
    let ms = |ns: u64| ns as f64 / 1e6 / frames;
    let mut names = std::collections::HashMap::new();
    let mut label = |thread: u64| {
        let name = names.entry(thread).or_insert_with(|| thread_name(thread as u32)).clone();
        format!("{thread} '{name}'{}", if thread == presenter { " (presents)" } else { "" })
    };
    let row = |&(key, calls, ns): &(u64, u64, u64), label: &mut dyn FnMut(u64) -> String| {
        format!(
            "{} {} +{:#x}: {:.1} calls, {:.2} ms",
            label(key >> 40),
            WAIT_KINDS[((key >> 36) & 0xF) as usize % WAIT_KINDS.len()],
            key & 0xF_FFFF_FFFF,
            calls as f64 / frames,
            ms(ns)
        )
    };
    let top: Vec<String> = rows.iter().take(40).map(|r| row(r, &mut label)).collect();
    let presents: Vec<String> =
        rows.iter().filter(|r| r.0 >> 40 == presenter).take(24).map(|r| row(r, &mut label)).collect();
    tracing::info!(
        "the title's blocking calls by thread and place (LEILA_FRAME_WAITS), per frame over {frames:.0} frames: the presenting thread: {}; the heaviest of all: {}",
        presents.join("; "),
        top.join("; "),
    );
}
