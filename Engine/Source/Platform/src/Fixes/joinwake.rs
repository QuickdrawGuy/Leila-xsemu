use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use leila_loader::callhook::{self, Regs};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

const KNOWN_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const WAIT_RESET: usize = 0x0509_8940;
const WAIT_RESET_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x20];
const WAIT_END: usize = 0x0509_8990;
const WAIT_END_PROLOGUE: [u8; 7] = [0xc7, 0x41, 0x48, 0x00, 0x00, 0x00, 0x00];
const WAIT_END_AFTER: [u8; 2] = [0xeb, 0xb3];
const WAKE_WORKERS: usize = 0x04da_4240;
const WAKE_WORKERS_PREFIX: [u8; 13] = [
    0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x71, 0x14,
];
const POOLS: usize = 0x071b_fd00;
const POOL_STRIDE: usize = 0x40;
const WORKER_STRIDE: usize = 0x40;
const QUEUE_LEVEL_STRIDE: usize = 0x6008;
const MAIN_JOIN_RET: usize = 0x0067_b779;
const QUEUE_MOST: u32 = 2048;
const MARK_US: u64 = 12_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Mode {
    Off = 0,
    Report = 1,
    Queued = 2,
    All = 3,
}

impl Mode {
    fn from_u32(v: u32) -> Mode {
        match v {
            1 => Mode::Report,
            2 => Mode::Queued,
            3 => Mode::All,
            _ => Mode::Off,
        }
    }
}

fn parse_mode(raw: Option<&str>) -> Result<Mode, ()> {
    match raw.map(str::trim) {
        None | Some("") | Some("0") | Some("off") => Ok(Mode::Off),
        Some("report") => Ok(Mode::Report),
        Some("1") | Some("on") => Ok(Mode::Queued),
        Some("all") => Ok(Mode::All),
        Some(_) => Err(()),
    }
}

fn wake_request(mode: Mode, busy: u32, queued: u32, workers: u32) -> Option<u32> {
    if mode != Mode::Queued && mode != Mode::All {
        return None;
    }
    if queued == 0 || busy >= workers {
        return None;
    }
    let ask = match mode {
        Mode::Queued => busy.saturating_add(queued).min(workers),
        Mode::All => workers,
        _ => return None,
    };
    (ask > busy).then_some(ask)
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static MODE: AtomicU32 = AtomicU32::new(0);
static MAIN_TID: AtomicU32 = AtomicU32::new(0);
static STARTED: OnceLock<Instant> = OnceLock::new();

static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

thread_local! {
    static OPEN: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
}

fn mode() -> Mode {
    Mode::from_u32(MODE.load(Ordering::Relaxed))
}

fn now_us() -> u64 {
    STARTED.get().map_or(0, |s| s.elapsed().as_micros() as u64)
}

fn pool(base: usize, i: usize) -> Option<(usize, u32, u32, u32)> {
    let p = base + POOLS + i * POOL_STRIDE;
    unsafe {
        let workers = (p as *const usize).read_volatile();
        let queues = (p as *const usize).read_volatile();
        let index = ((p + 0x10) as *const u32).read_volatile();
        let n = ((p + 0x14) as *const u32).read_volatile();
        let levels = ((p + 0x18) as *const i32).read_volatile();
        if workers == 0 || queues == 0 || index as usize != i || !(1..=64).contains(&n) || !(0..16).contains(&levels) {
            return None;
        }
        let mut busy = 0u32;
        for k in 0..n as usize {
            let flag = ((workers + k * WORKER_STRIDE + 0x10) as *const u32).read_volatile();
            busy += flag.min(1);
        }
        let mut queued = 0u32;
        for l in 0..=levels as usize {
            let q = queues + l * QUEUE_LEVEL_STRIDE;
            let push = (q as *const u32).read_volatile();
            let pop = ((q + 4) as *const u32).read_volatile();
            let d = push.wrapping_sub(pop);
            if d <= QUEUE_MOST {
                queued = queued.saturating_add(d);
            }
        }
        Some((p, n, busy, queued))
    }
}

unsafe fn bytes_at(at: usize, len: usize) -> &'static [u8] {
    unsafe { std::slice::from_raw_parts(at as *const u8, len) }
}

unsafe extern "C" fn entered(regs: *mut Regs) {
    let m = mode();
    if m == Mode::Off {
        return;
    }
    let (graph, ret) = unsafe { ((*regs).rcx, (*regs).ret) };
    let base = BASE.load(Ordering::Relaxed) as usize;
    if base == 0 {
        return;
    }
    let tid = unsafe { GetCurrentThreadId() };
    let main = MAIN_TID.load(Ordering::Acquire);
    if main == 0 {
        if ret.wrapping_sub(base as u64) != MAIN_JOIN_RET as u64 {
            return;
        }
        if MAIN_TID
            .compare_exchange(0, tid, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
            && MAIN_TID.load(Ordering::Acquire) != tid
        {
            return;
        }
    } else if main != tid {
        return;
    }
    if graph == 0 {
        return;
    }
    let (count, nodes) = unsafe {
        (
            ((graph + 0x48) as *const u32).read_volatile(),
            ((graph + 0xb0) as *const u32).read_volatile(),
        )
    };
    if count == 0 || nodes == 0 {
        return;
    }
    OPEN.with(|o| o.set(Some((graph, now_us()))));
    COUNTS[0].fetch_add(1, Ordering::Relaxed);
    for i in 0..2 {
        let Some((pool_at, workers, busy, queued)) = pool(base, i) else {
            continue;
        };
        if queued == 0 || busy >= workers {
            continue;
        }
        COUNTS[1].fetch_add(1, Ordering::Relaxed);
        let Some(ask) = wake_request(m, busy, queued, workers) else {
            continue;
        };
        COUNTS[2].fetch_add(1, Ordering::Relaxed);
        COUNTS[3].fetch_add(u64::from(ask), Ordering::Relaxed);
        let wake: unsafe extern "system" fn(usize, u32) = unsafe { std::mem::transmute(base + WAKE_WORKERS) };
        unsafe { wake(pool_at, ask) };
    }
}

unsafe extern "C" fn ended(regs: *mut Regs) {
    if mode() == Mode::Off {
        return;
    }
    let graph = unsafe { (*regs).rcx };
    let open = OPEN.with(|o| o.replace(None));
    let Some((opened, start)) = open else {
        return;
    };
    if opened != graph {
        return;
    }
    COUNTS[4].fetch_add(1, Ordering::Relaxed);
    let us = now_us().saturating_sub(start);
    COUNTS[6].fetch_add(us, Ordering::Relaxed);
    if us >= MARK_US {
        COUNTS[5].fetch_add(1, Ordering::Relaxed);
    }
}

pub unsafe fn install(blake3_hex: &str, base: usize) {
    let raw = std::env::var("LEILA_JOIN_WAKE").ok();
    let m = match parse_mode(raw.as_deref()) {
        Ok(m) => m,
        Err(()) => {
            tracing::warn!(asked = raw.as_deref(), "LEILA_JOIN_WAKE: expected 0, off, report, 1, on or all; not installed");
            return;
        }
    };
    if m == Mode::Off {
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(KNOWN_BLAKE3) {
        tracing::warn!("join wake: not build 1.0.2.1; not installed");
        return;
    }
    let ok = unsafe {
        bytes_at(base + WAIT_RESET, WAIT_RESET_PROLOGUE.len()) == WAIT_RESET_PROLOGUE
            && bytes_at(base + WAIT_END, WAIT_END_PROLOGUE.len()) == WAIT_END_PROLOGUE
            && bytes_at(base + WAIT_END + WAIT_END_PROLOGUE.len(), WAIT_END_AFTER.len()) == WAIT_END_AFTER
            && bytes_at(base + WAKE_WORKERS, WAKE_WORKERS_PREFIX.len()) == WAKE_WORKERS_PREFIX
    };
    if !ok {
        tracing::warn!("join wake: title bytes do not match build 1.0.2.1; not installed");
        return;
    }
    BASE.store(base, Ordering::Release);
    MODE.store(m as u32, Ordering::Release);
    let _ = STARTED.set(Instant::now());
    let entry = unsafe { callhook::hook_entry(base + WAIT_RESET, &WAIT_RESET_PROLOGUE, entered) };
    if let Err(e) = entry {
        MODE.store(Mode::Off as u32, Ordering::Release);
        tracing::warn!(error = %e, "join wake: entry hook not placed; not installed");
        return;
    }
    let exit = unsafe { callhook::hook_entry(base + WAIT_END, &WAIT_END_PROLOGUE, ended) };
    if let Err(e) = exit {
        tracing::warn!(error = %e, "join wake: exit hook not placed; join statistics are off");
    }
    tracing::info!(mode = ?m, "join wake installed (LEILA_JOIN_WAKE)");
    let spawned = std::thread::Builder::new().name("leila-join-wake".into()).spawn(|| {
        let mut before = [0u64; 7];
        loop {
            std::thread::sleep(Duration::from_secs(5));
            let now: [u64; 7] = std::array::from_fn(|i| COUNTS[i].load(Ordering::Relaxed));
            let d: [u64; 7] = std::array::from_fn(|i| now[i].wrapping_sub(before[i]));
            before = now;
            if d.iter().all(|&v| v == 0) {
                continue;
            }
            let mean_ms = if d[4] > 0 { d[6] as f64 / d[4] as f64 / 1000.0 } else { 0.0 };
            tracing::debug!(
                joins = d[0],
                queued_while_sleeping = d[1],
                wake_calls = d[2],
                workers_asked = d[3],
                joins_ended = d[4],
                joins_over_12ms = d[5],
                mean_join_ms = mean_ms,
                "join wake: 5 s"
            );
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "join wake: reporter thread not started");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_parsing_is_off_by_default_and_matches_jaxe() {
        for off in [None, Some(""), Some(" "), Some("0"), Some("off")] {
            assert_eq!(parse_mode(off), Ok(Mode::Off), "{off:?}");
        }
        assert_eq!(parse_mode(Some("report")), Ok(Mode::Report));
        assert_eq!(parse_mode(Some("1")), Ok(Mode::Queued));
        assert_eq!(parse_mode(Some(" on ")), Ok(Mode::Queued));
        assert_eq!(parse_mode(Some("all")), Ok(Mode::All));
        assert_eq!(parse_mode(Some("sometimes")), Err(()));
    }

    #[test]
    fn wake_request_counts_queued_work_and_caps_at_workers() {
        assert_eq!(wake_request(Mode::Off, 1, 3, 8), None);
        assert_eq!(wake_request(Mode::Report, 1, 3, 8), None);
        assert_eq!(wake_request(Mode::Queued, 1, 0, 8), None);
        assert_eq!(wake_request(Mode::Queued, 8, 3, 8), None);
        assert_eq!(wake_request(Mode::All, 8, 3, 8), None);
        assert_eq!(wake_request(Mode::Queued, 2, 3, 8), Some(5));
        assert_eq!(wake_request(Mode::Queued, 2, 100, 8), Some(8));
        assert_eq!(wake_request(Mode::All, 2, 1, 8), Some(8));
    }
}
