use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Condvar, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    On,
    Check,
}

pub(crate) fn mode() -> Mode {
    static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("LEILA_ASK_FAST").as_deref().map(str::trim) {
            Ok("1") | Ok("on") => Mode::On,
            Ok("check") | Ok("2") => Mode::Check,
            _ => Mode::Off,
        };
        if mode != Mode::Off {
            tracing::info!(?mode, "the submitting thread asks the write watch without the reset; a helper resets behind it (LEILA_ASK_FAST)");
        }
        mode
    })
}

thread_local! {
    static SCOPE: std::cell::RefCell<Option<Vec<(usize, usize)>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) struct Scope(bool);

impl Scope {
    pub(crate) fn begin() -> Scope {
        if mode() == Mode::Off {
            return Scope(false);
        }
        SCOPE.with(|s| *s.borrow_mut() = Some(Vec::new()));
        Scope(true)
    }

    pub(crate) fn found(self) -> Vec<(usize, usize)> {
        if !self.0 {
            return Vec::new();
        }
        SCOPE.with(|s| s.borrow_mut().take()).unwrap_or_default()
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        if self.0 {
            SCOPE.with(|s| *s.borrow_mut() = None);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum How {
    Reset,
    FindOnly,
    Both,
}

pub(crate) fn how() -> How {
    if !SCOPE.with(|s| s.borrow().is_some()) {
        return How::Reset;
    }
    match mode() {
        Mode::On => How::FindOnly,
        Mode::Check => How::Both,
        Mode::Off => How::Reset,
    }
}

pub(crate) fn found_at(first: usize, last: usize) {
    SCOPE.with(|s| {
        if let Some(found) = s.borrow_mut().as_mut() {
            found.push((first, last));
        }
    });
}

static PENDING: (Mutex<Vec<(usize, usize)>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());
pub(crate) const MOST: usize = 1 << 15;

pub(crate) fn queue(ranges: Vec<(usize, usize)>, reset: fn(Vec<(usize, usize)>)) -> Result<(), Vec<(usize, usize)>> {
    if ranges.is_empty() {
        return Ok(());
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("leila-ask-reset".into()).spawn(move || {
            crate::cores::keep_on_fast_cores("leila-ask-reset");
            let _metered = crate::askline::Metered::new(3);
            loop {
                let batch = {
                    let mut pending = PENDING.0.lock().unwrap_or_else(|e| e.into_inner());
                    while pending.is_empty() {
                        pending = PENDING.1.wait(pending).unwrap_or_else(|e| e.into_inner());
                    }
                    std::mem::take(&mut *pending)
                };
                let began = std::time::Instant::now();
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| reset(batch)));
                STATS[HELPER_ROUNDS].fetch_add(1, Relaxed);
                STATS[HELPER_NS].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
            }
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "the write-watch resetter could not be started: the submitting thread resets itself");
        }
    });
    let mut pending = PENDING.0.lock().unwrap_or_else(|e| e.into_inner());
    if pending.len() + ranges.len() > MOST {
        return Err(ranges);
    }
    STATS[QUEUED].fetch_add(ranges.len() as u64, Relaxed);
    pending.extend(ranges);
    drop(pending);
    PENDING.1.notify_one();
    Ok(())
}

pub(crate) fn gap() -> usize {
    static GAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *GAP.get_or_init(|| {
        let kb = std::env::var("LEILA_ASK_FAST_GAP_KB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(32 << 10);
        kb.saturating_mul(1 << 10) / (64 << 10)
    })
}

pub(crate) fn group(
    mut ranges: Vec<(usize, usize)>,
    res_of: impl Fn(usize) -> Option<usize>,
    gap: usize,
) -> Vec<(usize, usize, Vec<(usize, usize)>)> {
    ranges.retain(|r| r.0 < r.1);
    ranges.sort_unstable();
    ranges.dedup();
    let mut out: Vec<(usize, usize, Option<usize>, Vec<(usize, usize)>)> = Vec::new();
    for (a, b) in ranges {
        let res = res_of(a);
        match out.last_mut() {
            Some(last) if a < last.1 || (res.is_some() && res == last.2 && a <= last.1.saturating_add(gap)) => {
                last.1 = last.1.max(b);
                if last.2.is_none() {
                    last.2 = res;
                }
                last.3.push((a, b));
            }
            _ => out.push((a, b, res, vec![(a, b)])),
        }
    }
    out.into_iter().map(|(a, b, _, parts)| (a, b, parts)).collect()
}

pub(crate) static STATS: [AtomicU64; 32] = [const { AtomicU64::new(0) }; 32];
const FIND_CALLS: usize = 0;
const FIND_NS: usize = 1;
const RESET_CALLS: usize = 2;
const RESET_NS: usize = 3;
const FOUND_CALLS: usize = 4;
const FOUND_NS: usize = 5;
const EMPTY_CALLS: usize = 6;
const EMPTY_NS: usize = 7;
const BUCKETS: usize = 8;
const CPU_CYCLES: usize = 13;
const CPU_WALL_NS: usize = 14;
pub(crate) const HELPER_ROUNDS: usize = 15;
const HELPER_CALLS: usize = 16;
pub(crate) const HELPER_NS: usize = 17;
pub(crate) const HELPER_FOUND: usize = 18;
pub(crate) const HELPER_HOLD_NS: usize = 19;
const QUEUED: usize = 20;
pub(crate) const INLINE: usize = 21;
const CHECK_CALLS: usize = 22;
const CHECK_FIND_NS: usize = 23;
const CHECK_RESET_NS: usize = 24;
const CHECK_ONLY_FAST: usize = 25;
const CHECK_ONLY_OLD: usize = 26;
const HELPER_REFUSED: usize = 27;
const HELPER_KERNEL_NS: usize = 28;

fn cpu_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_ASK_CPU").is_some_and(|v| v == "1"))
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryThreadCycleTime(thread: *mut core::ffi::c_void, cycles: *mut u64) -> i32;
}

pub(crate) fn cycles() -> u64 {
    if !cpu_on() {
        return 0;
    }
    tsc_start();
    let mut c = 0u64;
    unsafe { QueryThreadCycleTime(windows_sys::Win32::System::Threading::GetCurrentThread(), &mut c) };
    c
}

#[cfg(target_arch = "x86_64")]
fn tsc() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}

#[cfg(not(target_arch = "x86_64"))]
fn tsc() -> u64 {
    0
}

fn tsc_start() -> (u64, std::time::Instant) {
    static START: std::sync::OnceLock<(u64, std::time::Instant)> = std::sync::OnceLock::new();
    *START.get_or_init(|| (tsc(), std::time::Instant::now()))
}

pub(crate) fn call(whose: u8, reset: bool, found: Option<u64>, ns: u64, cycles: u64) {
    if whose == 3 {
        STATS[HELPER_CALLS].fetch_add(1, Relaxed);
        STATS[HELPER_KERNEL_NS].fetch_add(ns, Relaxed);
        match found {
            Some(n) => STATS[HELPER_FOUND].fetch_add(n, Relaxed),
            None => STATS[HELPER_REFUSED].fetch_add(1, Relaxed),
        };
        return;
    }
    if whose != 1 {
        return;
    }
    if reset {
        STATS[RESET_CALLS].fetch_add(1, Relaxed);
        STATS[RESET_NS].fetch_add(ns, Relaxed);
    } else {
        STATS[FIND_CALLS].fetch_add(1, Relaxed);
        STATS[FIND_NS].fetch_add(ns, Relaxed);
    }
    match found {
        Some(n) if n > 0 => {
            STATS[FOUND_CALLS].fetch_add(1, Relaxed);
            STATS[FOUND_NS].fetch_add(ns, Relaxed);
        }
        Some(_) => {
            STATS[EMPTY_CALLS].fetch_add(1, Relaxed);
            STATS[EMPTY_NS].fetch_add(ns, Relaxed);
        }
        None => {}
    }
    let bucket = match ns {
        ..10_000 => 0,
        10_000..50_000 => 1,
        50_000..200_000 => 2,
        200_000..1_000_000 => 3,
        _ => 4,
    };
    STATS[BUCKETS + bucket].fetch_add(1, Relaxed);
    if cycles > 0 {
        STATS[CPU_CYCLES].fetch_add(cycles, Relaxed);
        STATS[CPU_WALL_NS].fetch_add(ns, Relaxed);
    }
}

pub(crate) fn checked(find_ns: u64, reset_ns: u64, find: &[usize], reset: &[usize]) {
    STATS[CHECK_CALLS].fetch_add(1, Relaxed);
    STATS[CHECK_FIND_NS].fetch_add(find_ns, Relaxed);
    STATS[CHECK_RESET_NS].fetch_add(reset_ns, Relaxed);
    let (only_fast, only_old) = differ(find, reset);
    if only_fast.is_empty() && only_old.is_empty() {
        return;
    }
    STATS[CHECK_ONLY_FAST].fetch_add(only_fast.len() as u64, Relaxed);
    STATS[CHECK_ONLY_OLD].fetch_add(only_old.len() as u64, Relaxed);
    static TOLD: AtomicU64 = AtomicU64::new(0);
    if TOLD.fetch_add(1, Relaxed) < 64 {
        let hex = |v: &[usize]| v.iter().take(8).map(|a| format!("{a:#x}")).collect::<Vec<_>>().join(" ");
        if !only_fast.is_empty() {
            tracing::warn!(
                pages = only_fast.len(),
                first = %hex(&only_fast),
                "LEILA_ASK_FAST=check: the find-only call named pages the resetting call after it did not"
            );
        }
        if !only_old.is_empty() {
            tracing::info!(
                pages = only_old.len(),
                first = %hex(&only_old),
                "LEILA_ASK_FAST=check: pages written between the find-only call and the resetting call (the next asking finds them)"
            );
        }
    }
}

pub(crate) fn differ(a: &[usize], b: &[usize]) -> (Vec<usize>, Vec<usize>) {
    let (mut only_a, mut only_b) = (Vec::new(), Vec::new());
    let (mut i, mut k) = (0, 0);
    while i < a.len() || k < b.len() {
        match (a.get(i), b.get(k)) {
            (Some(&x), Some(&y)) if x == y => {
                i += 1;
                k += 1;
            }
            (Some(&x), Some(&y)) if x < y => {
                only_a.push(x);
                i += 1;
            }
            (Some(_), Some(&y)) => {
                only_b.push(y);
                k += 1;
            }
            (Some(&x), None) => {
                only_a.push(x);
                i += 1;
            }
            (None, Some(&y)) => {
                only_b.push(y);
                k += 1;
            }
            (None, None) => break,
        }
    }
    (only_a, only_b)
}

pub(crate) fn line_part(frames: f64) -> String {
    let s: [f64; 32] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed) as f64);
    let ms = |ns: f64| ns / 1e6 / frames;
    let per = |n: f64| n / frames;
    let cpu = if s[CPU_WALL_NS] > 0.0 {
        let (t0, at) = tsc_start();
        let hz = (tsc().wrapping_sub(t0)) as f64 / at.elapsed().as_secs_f64().max(1e-9);
        format!("{:.0}%", s[CPU_CYCLES] / hz * 1e9 / s[CPU_WALL_NS] * 100.0)
    } else {
        "not read (LEILA_ASK_CPU=1)".into()
    };
    format!(
        "Its kernel calls (LEILA_ASK_FAST {}): {:.1} that reset ({:.2} ms), {:.1} that only found ({:.2} ms); {:.1} found \
         something ({:.2} ms), {:.1} nothing ({:.2} ms); by length under 10 us {:.1}, 10-50 {:.1}, 50-200 {:.1}, 0.2-1 ms \
         {:.1}, longer {:.1}; on the processor {cpu} of their time. Reset behind on the helper: {:.1} rounds, {:.1} calls \
         ({:.2} ms in the kernel, {:.2} ms in all, {:.2} ms holding), {:.0} pages of 4 KiB captured, {:.1} refused, {:.1} \
         ranges queued, {:.1} reset by the submitting thread (queue full). Checked: {:.1} calls, find-only {:.2} ms against \
         resetting {:.2} ms (saved {:.2} ms), {:.1} pages named only by the find-only call (must be 0), {:.1} only by the \
         resetting call (written between the two)",
        match mode() {
            Mode::Off => "off",
            Mode::On => "on",
            Mode::Check => "check",
        },
        per(s[RESET_CALLS]),
        ms(s[RESET_NS]),
        per(s[FIND_CALLS]),
        ms(s[FIND_NS]),
        per(s[FOUND_CALLS]),
        ms(s[FOUND_NS]),
        per(s[EMPTY_CALLS]),
        ms(s[EMPTY_NS]),
        per(s[BUCKETS]),
        per(s[BUCKETS + 1]),
        per(s[BUCKETS + 2]),
        per(s[BUCKETS + 3]),
        per(s[BUCKETS + 4]),
        per(s[HELPER_ROUNDS]),
        per(s[HELPER_CALLS]),
        ms(s[HELPER_KERNEL_NS]),
        ms(s[HELPER_NS]),
        ms(s[HELPER_HOLD_NS]),
        per(s[HELPER_FOUND]),
        per(s[HELPER_REFUSED]),
        per(s[QUEUED]),
        per(s[INLINE]),
        per(s[CHECK_CALLS]),
        ms(s[CHECK_FIND_NS]),
        ms(s[CHECK_RESET_NS]),
        ms(s[CHECK_RESET_NS] - s[CHECK_FIND_NS]),
        per(s[CHECK_ONLY_FAST]),
        per(s[CHECK_ONLY_OLD]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_ranges_are_one_call_and_far_or_unknown_ones_are_not() {
        let res = |p: usize| match p {
            0..=99 => Some(7),
            100..=150 => Some(7),
            _ => None,
        };
        let g = group(vec![(20, 22), (11, 14), (10, 12), (100, 101), (200, 201), (201, 202), (10, 12)], res, 8);
        let spans: Vec<(usize, usize)> = g.iter().map(|&(a, b, _)| (a, b)).collect();
        assert_eq!(spans, vec![(10, 22), (100, 101), (200, 201), (201, 202)]);
        assert_eq!(g[0].2, vec![(10, 12), (11, 14), (20, 22)]);
    }

    #[test]
    fn ranges_of_two_reservations_are_never_joined_across_a_gap() {
        let res = |p: usize| Some(if p < 50 { 1 } else { 2 });
        let g = group(vec![(40, 49), (50, 51)], res, 100);
        assert_eq!(g.len(), 2);
    }

    #[test]
    fn the_two_answers_are_told_apart_page_by_page() {
        let (a, b) = differ(&[1, 3, 5, 9], &[1, 2, 5, 9, 11]);
        assert_eq!(a, vec![3]);
        assert_eq!(b, vec![2, 11]);
        let (a, b) = differ(&[], &[]);
        assert!(a.is_empty() && b.is_empty());
    }
}
