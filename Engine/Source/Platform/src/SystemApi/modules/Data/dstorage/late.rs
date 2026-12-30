use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use super::{Lanes, PRIORITY_CLASSES};

const AFTER: Duration = Duration::from_millis(20);
const LATE_US: u64 = 250_000;

fn configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_DSTORAGE_HELP");
        tracing::info!(on, "more storage threads while a batch of requests waits long (LEILA_DSTORAGE_HELP)");
        on
    })
}

pub(super) static SEEKS: AtomicBool = AtomicBool::new(false);

pub(super) fn helps() -> bool {
    configured() != leila_gpu::flip::on_more(leila_gpu::flip::STREAM_HELP) && !SEEKS.load(Relaxed)
}

pub(super) fn loads() -> bool {
    super::read_order() && !SEEKS.load(Relaxed) && leila_gpu::reflex::stands_still()
}

pub(super) fn helpers(processors: usize) -> usize {
    (processors / 4).min(4)
}

impl Lanes {
    pub(super) fn waiting(&self, now: Instant) -> (usize, Duration) {
        let oldest = self.lanes.values().filter_map(|l| l.statuses.front().map(|s| s.2)).min();
        let count = self.lanes.values().map(|l| l.statuses.len()).sum();
        (count, oldest.map_or(Duration::ZERO, |at| now.saturating_duration_since(at)))
    }

    pub(super) fn late(&self, now: Instant) -> bool {
        self.lanes.values().any(|l| {
            !l.reads.is_empty() && l.statuses.front().is_some_and(|s| now.saturating_duration_since(s.2) >= AFTER)
        })
    }
}

pub(super) static HELPERS: AtomicU64 = AtomicU64::new(0);
pub(super) static HELPED: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
pub(super) enum Part {
    Request,
    Read,
    Land,
}

static SPENT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(super) fn timed<T>(part: Part, f: impl FnOnce() -> T) -> T {
    let began = Instant::now();
    let done = f();
    SPENT[part as usize].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    done
}

static FULL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(super) fn stood_full(took: Duration) {
    FULL[0].fetch_add(1, Relaxed);
    FULL[1].fetch_add(took.as_micros() as u64, Relaxed);
    if took >= Duration::from_millis(10) {
        leila_gpu::hitch::note("a thread of the title waited for room in a storage queue", Some(took));
    }
}

pub(super) struct Waited {
    count: AtomicU64,
    us: AtomicU64,
    longest_us: AtomicU64,
    late: AtomicU64,
}

static WAITED: [Waited; PRIORITY_CLASSES] = [const { Waited::new() }; PRIORITY_CLASSES];
const CLASSES: [&str; PRIORITY_CLASSES] = ["low", "normal", "high", "real time"];

pub(super) fn waited(class: usize, took: Duration) {
    WAITED[class.min(PRIORITY_CLASSES - 1)].add(took);
}

impl Waited {
    pub(super) const fn new() -> Waited {
        Waited { count: AtomicU64::new(0), us: AtomicU64::new(0), longest_us: AtomicU64::new(0), late: AtomicU64::new(0) }
    }

    pub(super) fn add(&self, took: Duration) {
        let us = took.as_micros() as u64;
        self.count.fetch_add(1, Relaxed);
        self.us.fetch_add(us, Relaxed);
        self.longest_us.fetch_max(us, Relaxed);
        self.late.fetch_add(u64::from(us >= LATE_US), Relaxed);
    }

    pub(super) fn take(&self) -> [u64; 4] {
        [&self.count, &self.us, &self.longest_us, &self.late].map(|a| a.swap(0, Relaxed))
    }
}

fn told([count, us, longest, late]: [u64; 4]) -> String {
    let mean = us as f64 / 1e3 / count.max(1) as f64;
    format!("{count} batches, {mean:.1} ms on average, {} at most, {late} of 250 ms or more", longest / 1000)
}

pub(super) fn say(seconds: f64, threads: usize) {
    let by: Vec<[u64; 4]> = WAITED.iter().map(Waited::take).collect();
    let all = by.iter().fold([0; 4], |a, b| [a[0] + b[0], a[1] + b[1], a[2].max(b[2]), a[3] + b[3]]);
    let classes: Vec<String> =
        by.iter().zip(CLASSES).filter(|(b, _)| b[0] > 0).map(|(&b, name)| format!("{name}: {}", told(b))).collect();
    tracing::info!(
        "dstorage: the title's streaming in the last minute, from its asking to their end: {}; by priority: {}",
        told(all),
        classes.join("; ")
    );
    let [request, read, land] = SPENT.each_ref().map(|a| a.swap(0, Relaxed) as f64 / 1e6);
    let full = FULL.each_ref().map(|a| a.swap(0, Relaxed));
    tracing::info!(
        rank = leila_gpu::rank::on(),
        help = helps(),
        "dstorage: the storage threads worked {:.1} s of the {seconds:.0} s times {threads} (and {} helpers): reading {read:.1}, unpacking and \
         writing {:.1}, passing textures on {land:.1}; {} requests by helpers; the title stood {} times at a full queue, {:.0} ms",
        request + land,
        HELPERS.load(Relaxed),
        (request - read).max(0.0),
        HELPED.swap(0, Relaxed),
        full[0],
        full[1] as f64 / 1e3,
    );
}

pub(super) static STARTED: AtomicBool = AtomicBool::new(false);

pub(super) fn state() -> Option<(u32, u32)> {
    if !STARTED.load(Relaxed) {
        return None;
    }
    let lanes = super::scheduler()?.lanes.try_lock().ok()?;
    let (count, oldest) = lanes.waiting(Instant::now());
    Some((count as u32, oldest.as_millis() as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quarter_of_the_processors_help_and_never_more_than_four() {
        assert_eq!([1, 2, 4, 6, 8, 12, 16, 32].map(helpers), [0, 0, 1, 1, 2, 3, 4, 4]);
    }

    #[test]
    fn batches_are_counted_until_they_are_told() {
        let waited = Waited::new();
        for ms in [1, 5, 300] {
            waited.add(Duration::from_millis(ms));
        }
        assert_eq!(waited.take(), [3, 306_000, 300_000, 1]);
        assert_eq!(waited.take(), [0; 4]);
        assert_eq!(told([3, 306_000, 300_000, 1]), "3 batches, 102.0 ms on average, 300 at most, 1 of 250 ms or more");
        assert_eq!(told([0; 4]), "0 batches, 0.0 ms on average, 0 at most, 0 of 250 ms or more");
    }
}
