use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

pub(crate) const SIZE: u64 = 1 << 16;

fn kept() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("LEILA_BUFFERS_KEPT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1024).min(16384))
}

fn card_pct() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("LEILA_AHEAD_CARD_PCT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(70).clamp(10, 97))
}

struct Shared(ID3D12Resource, usize);

unsafe impl Send for Shared {}

struct Card(ID3D12Resource);

unsafe impl Send for Card {}

static SHARED: Mutex<Vec<Shared>> = Mutex::new(Vec::new());
static CARD: Mutex<Vec<Card>> = Mutex::new(Vec::new());
static CARD_WANTED: AtomicBool = AtomicBool::new(false);
static TAKEN: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

fn first() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        crate::residency::scaled_default(
            std::env::var("LEILA_BUFFERS_AHEAD").ok().and_then(|v| v.trim().parse::<u64>().ok()),
            512,
            4096,
        )
        .min(16384) as usize
    })
}

pub(crate) fn start() {
    if first() == 0 {
        return;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if std::thread::Builder::new().name("leila-ahead".into()).spawn(fill).is_err() {
            tracing::warn!("no thread for the buffers made ahead: each is made when it is asked for");
        }
    });
}

pub(crate) fn want_card() {
    CARD_WANTED.store(true, Ordering::Relaxed);
    start();
}

pub(crate) fn shared() -> Option<(ID3D12Resource, *mut u8)> {
    if first() == 0 {
        return None;
    }
    let made = SHARED.lock().unwrap_or_else(|e| e.into_inner()).pop()?;
    TAKEN[0].fetch_add(1, Ordering::Relaxed);
    Some((made.0, made.1 as *mut u8))
}

pub(crate) fn card() -> Option<ID3D12Resource> {
    if first() == 0 {
        return None;
    }
    CARD_WANTED.store(true, Ordering::Relaxed);
    let made = CARD.lock().unwrap_or_else(|e| e.into_inner()).pop()?;
    TAKEN[1].fetch_add(1, Ordering::Relaxed);
    Some(made.0)
}

fn adaptive() -> bool {
    std::env::var_os("LEILA_LOWSPEC_ADAPTIVE").is_some_and(|v| v == "1")
}

const GIB: u64 = 1 << 30;

fn ram_pressure(was: bool, physical: u64, commit_free: u64) -> bool {
    if was {
        physical < 3 * GIB || commit_free < 2 * GIB
    } else {
        physical < 2 * GIB || commit_free < GIB
    }
}

fn card_pressure(was: bool, budget: u64, used: u64) -> bool {
    budget == 0 || used >= budget / 100 * if was { 65 } else { 80 }
}

fn system_commit_free() -> Option<u64> {
    use crate::memcalls::ps::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};
    let mut info = PERFORMANCE_INFORMATION {
        cb: std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32,
        ..Default::default()
    };
    if unsafe { K32GetPerformanceInfo(&mut info, info.cb) } == 0 {
        return None;
    }
    Some((info.CommitLimit.saturating_sub(info.CommitTotal) as u64).saturating_mul(info.PageSize as u64))
}

fn card_keep_floor() -> Option<usize> {
    static N: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        let n = std::env::var("LEILA_AHEAD_CARD_KEEP").ok().and_then(|v| v.trim().parse::<usize>().ok());
        if let Some(n) = n {
            tracing::info!(floor = n, "buffers made ahead on the card are kept to what is taken (LEILA_AHEAD_CARD_KEEP)");
        }
        n
    })
}

const RATE_SECONDS: usize = 8;

fn card_keep(floor: usize, taken: &[usize], most: usize) -> usize {
    let busiest = taken.iter().copied().max().unwrap_or(0);
    busiest.saturating_mul(2).max(floor).min(most.max(floor))
}

fn trim_idle<T>(pool: &Mutex<Vec<T>>, keep: usize) {
    let gone = {
        let mut pool = pool.lock().unwrap_or_else(|e| e.into_inner());
        let keep = keep.min(pool.len());
        pool.split_off(keep)
    };
    drop(gone);
}

pub(crate) fn card_if_ready() -> Option<ID3D12Resource> {
    if first() == 0 || !CARD_WANTED.load(Ordering::Relaxed) {
        return None;
    }
    let made = CARD.lock().unwrap_or_else(|e| e.into_inner()).pop()?;
    TAKEN[1].fetch_add(1, Ordering::Relaxed);
    Some(made.0)
}

const RETRY_DELAY: Duration = Duration::from_millis(50);

#[derive(Default)]
struct RetryGate(Option<Instant>);

impl RetryGate {
    fn ready(&self, needed: bool, now: Instant) -> bool {
        needed && self.0.is_none_or(|at| now >= at)
    }

    fn completed(&mut self, now: Instant, success: bool) {
        self.0 = if success { None } else { Some(now + RETRY_DELAY) };
    }
}

fn fill() {
    crate::cores::keep_off_the_frames_cores("leila-ahead");
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL};
        let priority = if std::env::var_os("LEILA_AHEAD_NORMAL").is_some_and(|v| v == "1") {
            THREAD_PRIORITY_NORMAL
        } else {
            THREAD_PRIORITY_BELOW_NORMAL
        };
        unsafe { SetThreadPriority(GetCurrentThread(), priority) };
    }
    let mut waited = 0;
    let host = loop {
        if let Some(host) = crate::host::host() {
            break host;
        }
        waited += 1;
        if waited > 1200 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let began = std::time::Instant::now();
    let mut want = first();
    let mut said = false;
    let adaptive = adaptive();
    let mut ram_high = false;
    let mut card_high = false;
    let mut sampled = None::<std::time::Instant>;
    let mut shared_retry = RetryGate::default();
    let mut card_retry = RetryGate::default();
    let mut card_want = want;
    let mut taken_ring = std::collections::VecDeque::<usize>::with_capacity(RATE_SECONDS);
    let mut taken_before = 0usize;
    let mut looked = Instant::now();
    loop {
        if said
            && let Some(floor) = card_keep_floor()
            && looked.elapsed() >= Duration::from_secs(1)
        {
            looked = Instant::now();
            let taken = TAKEN[1].load(Ordering::Relaxed);
            if taken_ring.len() == RATE_SECONDS {
                taken_ring.pop_front();
            }
            taken_ring.push_back(taken.saturating_sub(taken_before));
            taken_before = taken;
            card_want = card_keep(floor, taken_ring.make_contiguous(), want);
            trim_idle(&CARD, card_want);
        } else if !said {
            card_want = want;
            taken_before = TAKEN[1].load(Ordering::Relaxed);
        }
        if adaptive && sampled.is_none_or(|t| t.elapsed().as_secs() >= 1) {
            let physical = crate::host::available_physical_ram();
            let commit = system_commit_free();
            let memory = host.video_memory();
            let next_ram = match (physical, commit) {
                (Some(p), Some(c)) => ram_pressure(ram_high, p, c),
                _ => true,
            };
            let next_card = memory.is_none_or(|[budget, used, ..]| card_pressure(card_high, budget, used));
            if sampled.is_none() || next_ram != ram_high || next_card != card_high {
                tracing::info!(?physical, ?commit, ?memory, ram_pressure = next_ram, card_pressure = next_card,
                    "lowspec ahead pool pressure (bytes)");
            }
            ram_high = next_ram;
            card_high = next_card;
            if ram_high {
                trim_idle(&SHARED, 0);
            }
            if ram_high || card_high {
                trim_idle(&CARD, 0);
            }
            sampled = Some(std::time::Instant::now());
        }
        let shared = SHARED.lock().unwrap_or_else(|e| e.into_inner()).len();
        let card = CARD.lock().unwrap_or_else(|e| e.into_inner()).len();
        let card_wanted = CARD_WANTED.load(Ordering::Relaxed);
        let card_room = card_wanted
            && host.video_memory().is_none_or(|[budget, used, ..]| used + SIZE <= budget / 100 * card_pct());
        let (more_shared, more_card) = (
            shared < want && !ram_high,
            card < card_want && card_room && !ram_high && !card_high,
        );
        if !more_shared && !more_card {
            if !said && shared >= want && (card >= want || !card_room) && card_wanted {
                said = true;
                tracing::info!(
                    "buffers of 64 KiB made ahead (LEILA_BUFFERS_AHEAD={}): {} the CPU maps, {} on the card, in store {:.1} s after \
                     the first title buffer got its copy on the card; taken meanwhile {} and {}; from now on {} are kept",
                    first(),
                    shared,
                    card,
                    began.elapsed().as_secs_f64(),
                    TAKEN[0].load(Ordering::Relaxed),
                    TAKEN[1].load(Ordering::Relaxed),
                    first().min(kept())
                );
                want = first().min(kept());
                card_want = want;
            }
            std::thread::sleep(std::time::Duration::from_millis(if said { 20 } else { 50 }));
            continue;
        }
        if crate::residency::pressured() || crate::residency::critical_commit() {
            std::thread::sleep(std::time::Duration::from_millis(200));
            continue;
        }
        let try_shared = shared_retry.ready(more_shared, Instant::now());
        if try_shared {
            let made = host.shared_buffer_now(SIZE);
            shared_retry.completed(Instant::now(), made.is_some());
            if let Some((buffer, data)) = made {
                SHARED.lock().unwrap_or_else(|e| e.into_inner()).push(Shared(buffer, data as usize));
            }
        }
        let try_card = card_retry.ready(more_card, Instant::now());
        if try_card {
            let made = host.uav_buffer_now(SIZE);
            card_retry.completed(Instant::now(), made.is_some());
            if let Some(buffer) = made {
                crate::cardledger::retag(&buffer, crate::cardledger::Kind::AheadStore);
                CARD.lock().unwrap_or_else(|e| e.into_inner()).push(Card(buffer));
            }
        }
        if !try_shared && !try_card {
            std::thread::sleep(Duration::from_millis(10));
        }
        if adaptive {
            let shared_now = SHARED.lock().unwrap_or_else(|e| e.into_inner()).len();
            let card_now = CARD.lock().unwrap_or_else(|e| e.into_inner()).len();
            if shared_now <= shared && card_now <= card {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_pressure_has_hysteresis() {
        assert!(ram_pressure(false, GIB, 4 * GIB));
        assert!(ram_pressure(false, 4 * GIB, GIB - 1));
        assert!(ram_pressure(true, 2 * GIB, 3 * GIB));
        assert!(!ram_pressure(true, 3 * GIB, 2 * GIB));
        assert!(!ram_pressure(false, 2 * GIB, GIB));
    }

    #[test]
    fn card_pressure_has_hysteresis() {
        assert!(card_pressure(false, 1000, 800));
        assert!(card_pressure(true, 1000, 700));
        assert!(!card_pressure(true, 1000, 649));
        assert!(card_pressure(false, 0, 0));
    }

    #[test]
    fn the_card_store_keeps_twice_the_busiest_second_between_its_floor_and_its_most() {
        assert_eq!(card_keep(64, &[], 1024), 64);
        assert_eq!(card_keep(64, &[0, 0, 0], 1024), 64);
        assert_eq!(card_keep(64, &[10, 200, 35], 1024), 400);
        assert_eq!(card_keep(64, &[900], 1024), 1024);
        assert_eq!(card_keep(2048, &[900], 1024), 2048);
        assert_eq!(card_keep(0, &[usize::MAX], 1024), 1024);
    }

    #[test]
    fn only_idle_pool_is_trimmed() {
        let pool = Mutex::new(vec![1, 2, 3]);
        trim_idle(&pool, 1);
        assert_eq!(*pool.lock().unwrap(), vec![1]);
        trim_idle(&pool, 0);
        assert!(pool.lock().unwrap().is_empty());
    }
}

#[cfg(test)]
mod card_tests {
    use super::*;

    #[test]
    fn card_if_ready_stays_inert_without_starting_ahead_thread() {
        if !CARD_WANTED.load(Ordering::Relaxed) {
            assert!(card_if_ready().is_none());
            assert!(!CARD_WANTED.load(Ordering::Relaxed));
        }
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn failed_refills_are_rate_limited_and_success_clears_the_gate() {
        let start = Instant::now();
        let mut gate = RetryGate::default();
        let mut calls = 0;
        for ms in 0..1000 {
            let now = start + Duration::from_millis(ms);
            if gate.ready(true, now) {
                calls += 1;
                gate.completed(now, false);
            }
        }
        assert_eq!(calls, 20);
        let now = start + Duration::from_secs(1);
        assert!(gate.ready(true, now));
        gate.completed(now, true);
        assert!(gate.ready(true, now));
        assert!(!gate.ready(false, now));
    }

    #[test]
    fn failing_one_refill_lane_does_not_throttle_the_other() {
        let start = Instant::now();
        let mut shared = RetryGate::default();
        let mut card = RetryGate::default();
        shared.completed(start, false);
        let before = start + RETRY_DELAY - Duration::from_millis(1);
        assert!(!shared.ready(true, before));
        for _ in 0..400 {
            assert!(card.ready(true, before));
            card.completed(before, true);
        }
        assert!(shared.ready(true, start + RETRY_DELAY));
        card.completed(start + RETRY_DELAY, false);
        assert!(!card.ready(true, start + RETRY_DELAY));
        assert!(shared.ready(true, start + RETRY_DELAY));
    }
}
