use super::*;
use crate::texture::hoist::{Hoist, Open};
use std::sync::atomic::AtomicU64;

pub(crate) struct Pass {
    refreshes: Vec<aside::Refresh>,
}

static QUEUED: Hoist<Pass> = Hoist::new();

fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_THIN_HEAP_ORDER").is_none_or(|v| v != "0"))
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = wanted() && crate::list::thin::on();
        if on {
            tracing::info!(
                limit_us = crate::texture::hoist::wait_limit().as_micros() as u64,
                "thin lists: the heap buffer pass's refreshes are claimed by the next submission, ahead of its lists \
                 (LEILA_THIN_HEAP_ORDER)"
            );
        }
        on
    })
}

pub(crate) fn open() -> Open<'static, Pass> {
    QUEUED.open_detached()
}

static STATS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

pub(crate) fn push(open: Open<'static, Pass>, refreshes: &[aside::Refresh]) {
    if !refreshes.is_empty() {
        STATS[0].fetch_add(1, Ordering::Relaxed);
        STATS[1].fetch_add(refreshes.len() as u64, Ordering::Relaxed);
        QUEUED.push(Pass { refreshes: refreshes.to_vec() });
    }
    drop(open);
}

fn steps(passes: &[Pass]) -> (Vec<Step>, u64) {
    let mut bytes = 0;
    let steps = passes
        .iter()
        .flat_map(|p| &p.refreshes)
        .filter(|(_, from, to)| to > from)
        .map(|(shadow, from, to)| {
            bytes += to - from;
            Step::Refresh(shadow.clone(), *from as usize, (to - from) as usize)
        })
        .collect();
    (steps, bytes)
}

pub(crate) fn take_into(first: &HostList) {
    let taken = QUEUED.take(crate::texture::hoist::wait_limit());
    let us = taken.waited.as_micros() as u64;
    if us > 0 {
        STATS[5].fetch_add(1, Ordering::Relaxed);
        STATS[6].fetch_add(us, Ordering::Relaxed);
        STATS[7].fetch_max(us, Ordering::Relaxed);
    }
    STATS[8].fetch_add(u64::from(taken.timed_out), Ordering::Relaxed);
    if taken.items.is_empty() {
        return;
    }
    let (steps, bytes) = steps(&taken.items);
    STATS[2].fetch_add(taken.items.len() as u64, Ordering::Relaxed);
    STATS[3].fetch_add(steps.len() as u64, Ordering::Relaxed);
    STATS[4].fetch_add(bytes, Ordering::Relaxed);
    first.deferred().copies.splice(0..0, steps);
}

pub(crate) fn line() {
    if !on() {
        return;
    }
    let [passes, ranges, claimed, moved, bytes, waits, wait_us, longest, timeouts] =
        STATS.each_ref().map(|s| s.swap(0, Ordering::Relaxed));
    tracing::info!(
        "thin heap order: {passes} heap buffer passes queued ({ranges} ranges), {claimed} claimed ahead by a submission: \
         {moved} ranges, {:.1} MB; waited for passes {waits} times, {wait_us} us in all, longest {longest} us, {timeouts} \
         timeouts",
        bytes as f64 / 1e6
    );
}
