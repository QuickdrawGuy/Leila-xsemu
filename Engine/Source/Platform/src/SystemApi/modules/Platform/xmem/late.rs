use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use leila_gpu::flip;

use super::{PAGE, Physical, physical, take_away};

static WAITING: Mutex<VecDeque<(usize, usize)>> = Mutex::new(VecDeque::new());
static COUNT: AtomicUsize = AtomicUsize::new(0);
static QUEUED: AtomicU64 = AtomicU64::new(0);
static MORE: Condvar = Condvar::new();
pub(super) const MOST: usize = 2048;

static TALLY: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

fn configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_LATE_UNMAP"))
}

pub(crate) fn may() -> bool {
    configured() || flip::switches_more(flip::LATE_UNMAP)
}

fn waiting() -> MutexGuard<'static, VecDeque<(usize, usize)>> {
    WAITING.lock().unwrap_or_else(|e| e.into_inner())
}

fn helper() -> bool {
    static RUNS: OnceLock<bool> = OnceLock::new();
    *RUNS.get_or_init(|| {
        let made = std::thread::Builder::new().name("leila-unmap".into()).spawn(|| {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
            loop {
                let mut queue = waiting();
                while queue.is_empty() {
                    queue = MORE.wait(queue).unwrap_or_else(|e| e.into_inner());
                }
                drop(queue);
                while one() {}
            }
        });
        if let Err(error) = &made {
            tracing::warn!(%error, "LEILA_LATE_UNMAP: no thread, the title's own takes its views away");
        }
        made.is_ok()
    })
}

fn one() -> bool {
    let mut physical = physical();
    let Some((base, len)) = pop() else { return false };
    let since = Instant::now();
    take_away(&mut physical, base, len);
    TALLY[3].fetch_add(1, Relaxed);
    TALLY[4].fetch_add(since.elapsed().as_micros() as u64, Relaxed);
    true
}

fn pop() -> Option<(usize, usize)> {
    let mut queue = waiting();
    let run = queue.pop_front()?;
    COUNT.fetch_sub(run.1 / PAGE, Relaxed);
    Some(run)
}

fn all(physical: &mut Physical) {
    while let Some((base, len)) = pop() {
        take_away(physical, base, len);
        TALLY[5].fetch_add(1, Relaxed);
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Settled(u64);

pub(super) fn settle(
    physical: &mut Physical,
    n: usize,
    before: Option<Settled>,
    wanted: impl Fn(usize) -> (usize, Option<usize>),
) -> Settled {
    let now = Settled(QUEUED.load(Acquire));
    if n == 0 || before == Some(now) || COUNT.load(Relaxed) == 0 {
        return now;
    }
    let mut addresses: Vec<usize> = (0..n).map(|i| wanted(i).0).collect();
    addresses.sort_unstable();
    let mut places: Vec<(usize, usize)> = (0..n)
        .filter_map(|i| physical.placed_at(wanted(i).1?))
        .map(|(section, index)| (section as usize, index))
        .collect();
    places.sort_unstable();
    let runs: Vec<(usize, usize)> = waiting().iter().copied().collect();
    let shows = |at: usize| {
        #[cfg(test)]
        LOOKED_AT.set(LOOKED_AT.get() + 1);
        physical.views.range(..=at).next_back().is_some_and(|(&start, (size, slice))| {
            at < start + size
                && places.binary_search(&(Arc::as_ptr(&slice.section) as usize, slice.index + (at - start) / PAGE)).is_ok()
        })
    };
    let meets = runs.iter().any(|&(at, size)| {
        let next = addresses.partition_point(|&a| a + PAGE < at);
        addresses.get(next).is_some_and(|&a| a <= at + size)
            || !places.is_empty() && (at..at + size).step_by(PAGE).any(shows)
    });
    if meets {
        all(physical);
    }
    now
}

pub(super) fn settle_all() {
    if may() {
        settle_now();
    }
}

pub(super) fn settle_now() {
    all(&mut physical());
}

pub(super) fn cleared(pages: usize, since: Instant) {
    TALLY[0].fetch_add(1, Relaxed);
    TALLY[1].fetch_add(pages as u64, Relaxed);
    TALLY[2].fetch_add(since.elapsed().as_micros() as u64, Relaxed);
}

pub(super) fn hand_over(addresses: &[*mut c_void]) -> bool {
    let on = configured() != flip::on_more(flip::LATE_UNMAP);
    let left = !addresses.is_empty() && on && room(addresses.len()) && queue_and_wake(addresses);
    if left {
        flip::LATE_UNMAPPED.store(true, Relaxed);
    }
    left
}

pub(super) fn room(pages: usize) -> bool {
    COUNT.load(Relaxed) + pages <= MOST
}

fn queue_runs(runs: impl Iterator<Item = (usize, usize)>) {
    let mut queue = waiting();
    let before = queue.len();
    queue.extend(runs);
    let pages: usize = queue.range(before..).map(|run| run.1 / PAGE).sum();
    COUNT.fetch_add(pages, Relaxed);
    QUEUED.fetch_add(1, Release);
}

pub(super) fn queue_and_wake(addresses: &[*mut c_void]) -> bool {
    if !helper() {
        return false;
    }
    let runs = addresses.chunk_by(|a, b| *a as usize + PAGE == *b as usize);
    queue_runs(runs.map(|run| (run[0] as usize, run.len() * PAGE)));
    MORE.notify_one();
    true
}

pub(crate) fn install() {
    let _ = flip::LATE_UNMAPS.set(|| std::array::from_fn(|i| TALLY[i].load(Relaxed)));
}

#[cfg(test)]
pub(super) fn queue_for_test(runs: &[(usize, usize)]) {
    queue_runs(runs.iter().copied());
}

#[cfg(test)]
thread_local! {
    static LOOKED_AT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn looked_at() -> usize {
    LOOKED_AT.take()
}

#[cfg(test)]
pub(super) fn still_waiting() -> Vec<(usize, usize)> {
    waiting().iter().copied().collect()
}
