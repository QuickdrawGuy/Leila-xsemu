use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

const MOST_OPEN: usize = 32;

#[inline]
pub(crate) fn clock_log() -> bool {
    clock_word().0
}

#[inline]
pub(crate) fn clock_log_all() -> bool {
    clock_word().1
}

#[inline]
fn clock_word() -> (bool, bool) {
    static ON: OnceLock<(bool, bool)> = OnceLock::new();
    *ON.get_or_init(|| {
        let all = asks_for_all(std::env::var("LEILA_CARD_CLOCK_LOG").ok().as_deref());
        (all || leila_core::switch::on("LEILA_CARD_CLOCK_LOG"), all)
    })
}

fn asks_for_all(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "2")
}

fn left(value: Option<&str>) -> Option<u64> {
    match value.map(str::trim) {
        Some("1") => Some(0),
        Some("2") => Some(1),
        _ => None,
    }
}

pub(crate) fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| left(std::env::var("LEILA_FEED_EARLY").ok().as_deref()).is_some())
}

pub(crate) fn early() -> Option<u64> {
    static EARLY: OnceLock<Option<u64>> = OnceLock::new();
    *EARLY.get_or_init(|| {
        let left = left(std::env::var("LEILA_FEED_EARLY").ok().as_deref())?;
        if crate::submitahead::on() {
            tracing::warn!("feed early (LEILA_FEED_EARLY): not together with LEILA_SUBMIT_AHEAD; off");
            return None;
        }
        if !crate::host::late() || !crate::list::thin_on() {
            tracing::warn!("feed early (LEILA_FEED_EARLY): needs late submission and written-down lists; off");
            return None;
        }
        tracing::info!(
            left,
            "feed early (LEILA_FEED_EARLY): the translated front of a submission is sent while the rest is translated, \
             when the card has at most this many groups of lists left"
        );
        Some(left)
    })
}

struct Waited {
    inside: u32,
    since: u64,
    total: u64,
}

impl Waited {
    fn enter(&mut self, now: u64) {
        if self.inside == 0 {
            self.since = now;
        }
        self.inside += 1;
    }

    fn leave(&mut self, now: u64) {
        self.inside -= 1;
        if self.inside == 0 {
            self.total += now.saturating_sub(self.since);
        }
    }

    fn at(&self, now: u64) -> u64 {
        self.total + if self.inside == 0 { 0 } else { now.saturating_sub(self.since) }
    }
}

static WAITED: Mutex<Waited> = Mutex::new(Waited { inside: 0, since: 0, total: 0 });

fn waits() -> MutexGuard<'static, Waited> {
    WAITED.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn waited() -> u64 {
    if !clock_log() {
        return 0;
    }
    let waits = waits();
    waits.at(crate::host::now_us())
}

pub(crate) struct Waiting(());

impl Waiting {
    pub(crate) fn begin() -> Option<Self> {
        clock_log().then(|| {
            let mut waits = waits();
            waits.enter(crate::host::now_us());
            Waiting(())
        })
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut waits = waits();
        waits.leave(crate::host::now_us());
    }
}

pub(crate) const WAITS: usize = 0;
pub(crate) const WAITED_LISTS: usize = 1;
pub(crate) const OWN_US: usize = 2;
const IDLE_WAITED_US: usize = 3;
pub(crate) const SENT: usize = 4;
pub(crate) const SENT_LISTS: usize = 5;
pub(crate) const REFUSED: usize = 6;
const OPEN: usize = 7;
const OPEN_US: usize = 8;
pub(crate) const LIGHT: usize = 9;
pub(crate) const FIRST: usize = 10;
pub(crate) const FIRST_US: usize = 11;
pub(crate) const AHEAD: usize = 12;
pub(crate) const AHEAD_COPIES: usize = 13;
pub(crate) const AHEAD_US: usize = 14;
pub(crate) const AHEAD_BUSY: usize = 15;
pub(crate) const HEAP_COPIES: usize = 16;
pub(crate) const FIRST_COPIES: usize = 17;
const N: usize = 18;

static STATS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

pub(crate) fn add(i: usize, n: u64) {
    STATS[i].fetch_add(n, Relaxed);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sent {
    Graphics = 0,
    Compute = 1,
    Around = 2,
    Present = 3,
    Generated = 4,
}

const SENTS: [&str; 5] = [
    "a graphics submission's lists",
    "a compute submission's lists",
    "our sends around a submission",
    "the present's copy",
    "frame generation",
];

static ENDED: [[AtomicU64; 2]; SENTS.len()] = [const { [const { AtomicU64::new(0) }; 2] }; SENTS.len()];

pub(crate) fn idle_ended(by: Sent, us: u64, waiting: u64) {
    if !clock_log() {
        return;
    }
    ENDED[by as usize][0].fetch_add(1, Relaxed);
    ENDED[by as usize][1].fetch_add(us, Relaxed);
    add(IDLE_WAITED_US, waiting.min(us));
}

#[derive(Default)]
struct Open {
    kinds: Option<HashSet<(usize, usize)>>,
    found: usize,
}

impl Open {
    fn may_cut(&self, kind: (usize, usize)) -> bool {
        self.found < MOST_OPEN && !self.kinds.as_ref().is_some_and(|kinds| kinds.contains(&kind))
    }

    fn note(&mut self, kind: (usize, usize)) -> bool {
        self.kinds.get_or_insert_with(HashSet::new).insert(kind);
        self.found += 1;
        self.found == MOST_OPEN
    }
}

static FOUND_OPEN: Mutex<Open> = Mutex::new(Open { kinds: None, found: 0 });

pub(crate) fn may_cut(queue: usize, lists: usize) -> bool {
    FOUND_OPEN.lock().unwrap_or_else(|e| e.into_inner()).may_cut((queue, lists))
}

pub(crate) fn found_open(queue: usize, lists: usize, us: u64) {
    add(OPEN, 1);
    add(OPEN_US, us);
    if FOUND_OPEN.lock().unwrap_or_else(|e| e.into_inner()).note((queue, lists)) {
        tracing::warn!("feed early (LEILA_FEED_EARLY): {MOST_OPEN} cuts were found open; no more in this run");
    }
}

pub(crate) fn line(frames: f64) {
    let early = early().is_some();
    if !clock_log() && !early {
        return;
    }
    let frames = frames.max(1.0);
    let s = STATS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    crate::waits::line(frames);
    crate::host::joined::line(frames);
    if clock_log() {
        let ended: Vec<String> = SENTS
            .iter()
            .zip(&ENDED)
            .filter_map(|(what, [n, us])| {
                let (n, us) = (n.swap(0, Relaxed) as f64, us.swap(0, Relaxed) as f64);
                (n > 0.0).then(|| format!("{what} {:.2} ms ({:.1} times)", us / 1000.0 / frames, n / frames))
            })
            .collect();
        tracing::info!(
            "the title's submissions per frame: {:.1} waited for {:.1} lists to be translated, {:.2} ms, {:.2} ms of it \
             translating themselves; the card idle {:.2} ms of that; idle stretches by what ended them: {}",
            s[WAITS],
            s[WAITED_LISTS],
            waited_since() / 1000.0 / frames,
            s[OWN_US] / 1000.0,
            s[IDLE_WAITED_US] / 1000.0,
            if ended.is_empty() { "none".to_owned() } else { ended.join(", ") },
        );
        if clock_log_all() {
            crate::gapcount::line(frames);
        }
    }
    if clock_log() {
        crate::traffic::line(frames);
        crate::ownmem::line(frames);
    }
    if clock_log() && crate::flip::switches(crate::flip::COPIES_FIRST | crate::flip::COPIES_AHEAD) {
        tracing::info!(
            "the fed heap's copies per frame (LEILA_FLIP): {:.0} in all; sent {:.1} times ({:.0} copies) at the start \
             of a submission, {:.2} ms; {:.1} times ({:.0} copies) while one waited for its lists, {:.2} ms, {:.1} looks found the lock taken",
            s[HEAP_COPIES],
            s[FIRST],
            s[FIRST_COPIES],
            s[FIRST_US] / 1000.0,
            s[AHEAD],
            s[AHEAD_COPIES],
            s[AHEAD_US] / 1000.0,
            s[AHEAD_BUSY],
        );
    }
    if early {
        tracing::info!(
            "feed early (LEILA_FEED_EARLY) per frame: {:.2} first parts sent ({:.1} lists), {:.2} looks found too \
             little in one, {:.2} not closed; {:.3} found open afterwards, {:.2} ms landing flights for them",
            s[SENT],
            s[SENT_LISTS],
            s[LIGHT],
            s[REFUSED],
            s[OPEN],
            s[OPEN_US] / 1000.0,
        );
    }
}

fn waited_since() -> f64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = waited();
    now.saturating_sub(LAST.swap(now, Relaxed)) as f64
}

#[cfg(test)]
mod tests {
    use super::{MOST_OPEN, Open, Waited, asks_for_all, left};

    #[test]
    fn only_two_asks_for_the_counts_that_lock() {
        assert!(asks_for_all(Some("2")) && asks_for_all(Some(" 2 ")));
        for less in [None, Some(""), Some("0"), Some("1"), Some("on")] {
            assert!(!asks_for_all(less), "{less:?}");
        }
    }

    #[test]
    fn only_one_and_two_turn_it_on() {
        assert_eq!(left(Some("1")), Some(0));
        assert_eq!(left(Some(" 2 ")), Some(1));
        for off in [None, Some(""), Some("0"), Some("3"), Some("off")] {
            assert_eq!(left(off), None, "{off:?}");
        }
    }

    #[test]
    fn waits_at_the_same_time_count_once() {
        let mut waited = Waited { inside: 0, since: 0, total: 0 };
        waited.enter(10);
        waited.enter(20);
        assert_eq!(waited.at(25), 15);
        waited.leave(30);
        waited.leave(50);
        assert_eq!(waited.at(90), 40);
        waited.enter(100);
        assert_eq!(waited.at(105), 45);
    }

    #[test]
    fn an_open_cut_is_not_tried_again_and_enough_of_them_end_it() {
        let mut open = Open::default();
        assert!(open.may_cut((0, 88)));
        assert!(!open.note((0, 88)));
        assert!(!open.may_cut((0, 88)));
        assert!(open.may_cut((1, 88)) && open.may_cut((0, 87)));
        for i in 1..MOST_OPEN {
            assert_eq!(open.note((0, 100 + i)), i + 1 == MOST_OPEN);
        }
        assert!(!open.may_cut((1, 5)));
    }
}
