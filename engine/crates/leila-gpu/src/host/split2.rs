use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SUBMIT_SPLIT").is_some_and(|v| v == "2"))
}

pub(crate) fn careful() -> bool {
    on() || crate::asked_for!("LEILA_PRESENT_SENT")
}

pub(crate) fn check() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SPLIT_CHECK").is_some_and(|v| v == "1"))
}

pub(crate) fn lane_pairs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LANE_PAIRS").is_some_and(|v| v == "1"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Keep {
    Beside = 0,
    PutOff = 1,
    OwnNone = 2,
    GpuOwned = 3,
}

pub(crate) fn keep_before_take(beside: bool, put_off: bool, gpu_owned: bool) -> Option<Keep> {
    if put_off {
        Some(Keep::PutOff)
    } else if beside {
        Some(Keep::Beside)
    } else if gpu_owned {
        Some(Keep::GpuOwned)
    } else {
        None
    }
}

pub(crate) fn keep_after_take(own_none_with_bytes: bool) -> Option<Keep> {
    own_none_with_bytes.then_some(Keep::OwnNone)
}

pub(crate) fn differing(was: &[u8], now: &[u8]) -> Option<(usize, usize)> {
    let mut first = None;
    let mut n = 0;
    for (i, (a, b)) in was.iter().zip(now).enumerate() {
        if a != b {
            first.get_or_insert(i);
            n += 1;
        }
    }
    first.map(|f| (f, n))
}

pub(crate) fn side_check(sides: &[(usize, usize, Vec<u8>)], i: usize, start: usize, at: usize, now: &[u8], take: u64) {
    add(stat::CHECKED, 1);
    for (copy, from, was) in sides.iter().filter(|(copy, ..)| *copy == i) {
        let (lo, hi) = (at.max(*from), (at + now.len()).min(from + was.len()));
        if lo >= hi {
            continue;
        }
        if let Some((first, n)) = differing(&was[lo - from..hi - from], &now[lo - at..hi - at]) {
            let _ = copy;
            mismatch(stat::MISMATCH_SIDES, || {
                format!(
                    "{n} bytes sent up (take {take}, no memory of its own) were read after a later write: the copy at {start:#x}, \
                     first at title address {:#x}",
                    start + lo + first
                )
            });
        }
    }
}

pub(crate) mod stat {
    pub(crate) const PUBLISHED: usize = 0;
    pub(crate) const KEPT: usize = 1;
    pub(crate) const BEFORES_LATE: usize = 5;
    pub(crate) const PREP_US: usize = 6;
    pub(crate) const SENDER_US: usize = 7;
    pub(crate) const SUBMISSIONS: usize = 8;
    pub(crate) const CHECKED: usize = 9;
    pub(crate) const MISMATCH_SENDS: usize = 10;
    pub(crate) const MISMATCH_SIDES: usize = 11;
    pub(crate) const MISMATCH_FILLS: usize = 12;
    pub(crate) const DROPPED_FILLS: usize = 13;
    pub(crate) const ARMED_LATE: usize = 14;
    pub(crate) const WAITED_SENT_US: usize = 15;
    pub(crate) const PAIRS: usize = 16;
    pub(crate) const DISJOINT: usize = 17;
    pub(crate) const BY_COPIES: usize = 18;
    pub(crate) const BY_TITLE: usize = 19;
    pub(crate) const BY_UNKNOWN: usize = 20;
    pub(crate) const PAIRABLE_US: usize = 21;
    pub(crate) const N: usize = 22;
}

pub(crate) static STATS: [AtomicU64; stat::N] = [const { AtomicU64::new(0) }; stat::N];

pub(crate) fn add(i: usize, n: u64) {
    STATS[i].fetch_add(n, Ordering::Relaxed);
}

pub(crate) fn mismatch(kind: usize, what: impl FnOnce() -> String) {
    static SAID: [AtomicU64; stat::N] = [const { AtomicU64::new(0) }; stat::N];
    add(kind, 1);
    let n = SAID[kind].fetch_add(1, Ordering::Relaxed);
    if n < 20 || n.is_multiple_of(100) {
        tracing::warn!(frame = crate::frame::current(), "split check (LEILA_SPLIT_CHECK): {}", what());
    }
}

pub(crate) fn maybe_line() {
    const EVERY: u64 = 600;
    static LAST: AtomicU64 = AtomicU64::new(0);
    let frame = crate::frame::current();
    let last = LAST.load(Ordering::Relaxed);
    if last == 0 {
        LAST.store(frame.max(1), Ordering::Relaxed);
        return;
    }
    if frame < last + EVERY || LAST.compare_exchange(last, frame, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let frames = (frame - last) as f64;
    let s: [f64; stat::N] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let mode = if on() { 2 } else if super::split_send() { 1 } else { 0 };
    tracing::info!(
        "submission split per frame over {frames:.0} frames (LEILA_SUBMIT_SPLIT={mode}): {:.1} submissions, {:.1} published, \
         {:.2} kept on the line's thread (fills beside {:.2}, fills put off {:.2}, no own send memory {:.2}, blocks left on the \
         card {:.2}); the line's thread prepared {:.1} ms, the sender worked {:.1} ms (moved off the line's thread), {:.1} ms \
         waited for it; {:.2} reads of copies' hashes made after their take (held to the take with mode 2)",
        s[stat::SUBMISSIONS],
        s[stat::PUBLISHED],
        (0..4).map(|k| s[stat::KEPT + k]).sum::<f64>(),
        s[stat::KEPT + Keep::Beside as usize],
        s[stat::KEPT + Keep::PutOff as usize],
        s[stat::KEPT + Keep::OwnNone as usize],
        s[stat::KEPT + Keep::GpuOwned as usize],
        s[stat::PREP_US] / 1000.0,
        s[stat::SENDER_US] / 1000.0,
        s[stat::WAITED_SENT_US] / 1000.0,
        s[stat::BEFORES_LATE],
    );
    if check() {
        tracing::info!(
            "split check per frame (LEILA_SPLIT_CHECK=1): {:.1} published submissions checked; mismatches: sends {:.2}, CPU sides \
             read late {:.2}, fills {:.2}; fills never made {:.2}, gpu-owned blocks armed by the sender {:.2}, reads of hashes \
             made after their take {:.2}",
            s[stat::CHECKED],
            s[stat::MISMATCH_SENDS],
            s[stat::MISMATCH_SIDES],
            s[stat::MISMATCH_FILLS],
            s[stat::DROPPED_FILLS],
            s[stat::ARMED_LATE],
            s[stat::BEFORES_LATE],
        );
    }
    if lane_pairs() {
        tracing::info!(
            "lane pairs per frame (LEILA_LANE_PAIRS=1): {:.1} pairs of submissions next to each other, {:.1} disjoint; the others \
             conflict by a shared copy {:.1}, by title memory written {:.1}, by a wait or a step on the card {:.1}; up to {:.1} ms of \
             preparing a second lane could take (the shorter of each disjoint pair, pairs not overlapping)",
            s[stat::PAIRS],
            s[stat::DISJOINT],
            s[stat::BY_COPIES],
            s[stat::BY_TITLE],
            s[stat::BY_UNKNOWN],
            s[stat::PAIRABLE_US] / 1000.0,
        );
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Touch {
    pub(crate) copies: Vec<usize>,
    pub(crate) title_reads: bool,
    pub(crate) title_writes: bool,
    pub(crate) unknown: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Conflict {
    Unknown,
    TitleMemory,
    Copies,
}

impl Touch {
    pub(crate) fn seal(mut self) -> Self {
        self.copies.sort_unstable();
        self.copies.dedup();
        self
    }

    fn reads_title(&self) -> bool {
        self.title_reads || self.title_writes || !self.copies.is_empty()
    }
}

pub(crate) fn conflict(a: &Touch, b: &Touch) -> Option<Conflict> {
    if a.unknown || b.unknown {
        return Some(Conflict::Unknown);
    }
    if (a.title_writes && b.reads_title()) || (b.title_writes && a.reads_title()) {
        return Some(Conflict::TitleMemory);
    }
    let (mut i, mut j) = (0, 0);
    while i < a.copies.len() && j < b.copies.len() {
        match a.copies[i].cmp(&b.copies[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => return Some(Conflict::Copies),
        }
    }
    None
}

static LAST_TOUCH: std::sync::Mutex<Option<(Touch, u64, bool)>> = std::sync::Mutex::new(None);

pub(crate) fn note_pair(touch: Touch, us: u64) {
    let mut last = LAST_TOUCH.lock().unwrap_or_else(|e| e.into_inner());
    let paired = match last.as_ref() {
        Some((before, before_us, before_paired)) => {
            add(stat::PAIRS, 1);
            match conflict(before, &touch) {
                None => {
                    add(stat::DISJOINT, 1);
                    if !before_paired {
                        add(stat::PAIRABLE_US, (*before_us).min(us));
                        true
                    } else {
                        false
                    }
                }
                Some(Conflict::Copies) => {
                    add(stat::BY_COPIES, 1);
                    false
                }
                Some(Conflict::TitleMemory) => {
                    add(stat::BY_TITLE, 1);
                    false
                }
                Some(Conflict::Unknown) => {
                    add(stat::BY_UNKNOWN, 1);
                    false
                }
            }
        }
        None => false,
    };
    *last = Some((touch, us, paired));
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn lanes(touches: &[Touch]) -> Vec<bool> {
    let mut out = Vec::with_capacity(touches.len());
    let mut i = 0;
    while i < touches.len() {
        out.push(false);
        if i + 1 < touches.len() && conflict(&touches[i], &touches[i + 1]).is_none() {
            out.push(true);
            i += 2;
        } else {
            i += 1;
        }
    }
    out
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn publish_order(ends: &[usize]) -> Vec<usize> {
    let mut done = vec![false; ends.len()];
    let mut next = 0;
    let mut out = Vec::with_capacity(ends.len());
    for &e in ends {
        done[e] = true;
        while next < done.len() && done[next] {
            out.push(next);
            next += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(copies: &[usize], reads: bool, writes: bool) -> Touch {
        Touch { copies: copies.to_vec(), title_reads: reads, title_writes: writes, unknown: false }.seal()
    }

    #[test]
    fn disjoint_copies_do_not_conflict() {
        assert_eq!(conflict(&t(&[1, 5, 9], true, false), &t(&[2, 6], true, false)), None);
    }

    #[test]
    fn a_shared_copy_conflicts_reads_or_writes() {
        assert_eq!(conflict(&t(&[9, 1, 5], false, false), &t(&[7, 5], false, false)), Some(Conflict::Copies));
    }

    #[test]
    fn title_writes_conflict_with_any_reader() {
        assert_eq!(conflict(&t(&[], false, true), &t(&[3], false, false)), Some(Conflict::TitleMemory));
        assert_eq!(conflict(&t(&[3], false, false), &t(&[], true, true)), Some(Conflict::TitleMemory));
        assert_eq!(conflict(&t(&[], false, true), &t(&[], false, false)), None);
    }

    #[test]
    fn unknown_always_conflicts() {
        let mut u = t(&[], false, false);
        u.unknown = true;
        assert_eq!(conflict(&u, &t(&[], false, false)), Some(Conflict::Unknown));
        assert_eq!(conflict(&t(&[], false, false), &u), Some(Conflict::Unknown));
    }

    #[test]
    fn conflict_is_symmetric() {
        let all = [t(&[1], false, false), t(&[1, 2], true, false), t(&[], false, true), t(&[3], true, true), t(&[], false, false)];
        for a in &all {
            for b in &all {
                assert_eq!(conflict(a, b), conflict(b, a));
            }
        }
    }

    #[test]
    fn lanes_pair_only_disjoint_neighbours_and_never_three() {
        let touches = [t(&[1], false, false), t(&[2], false, false), t(&[2], false, false), t(&[2], false, false), t(&[4], false, false)];
        assert_eq!(lanes(&touches), vec![false, true, false, false, true]);
    }

    #[test]
    fn publishing_follows_title_order_whatever_ends_first() {
        assert_eq!(publish_order(&[1, 0, 2]), vec![0, 1, 2]);
        assert_eq!(publish_order(&[0, 2, 1, 3]), vec![0, 1, 2, 3]);
        assert_eq!(publish_order(&[3, 2, 1, 0]), vec![0, 1, 2, 3]);
    }

    #[test]
    fn kept_reasons_in_order() {
        assert_eq!(keep_before_take(false, false, false), None);
        assert_eq!(keep_before_take(true, false, false), Some(Keep::Beside));
        assert_eq!(keep_before_take(true, true, true), Some(Keep::PutOff));
        assert_eq!(keep_before_take(false, false, true), Some(Keep::GpuOwned));
        assert_eq!(keep_after_take(false), None);
        assert_eq!(keep_after_take(true), Some(Keep::OwnNone));
    }

    #[test]
    fn kept_counters_do_not_overlap_the_others() {
        assert!(stat::KEPT + Keep::GpuOwned as usize == 4);
        const { assert!(4 < stat::BEFORES_LATE) };
    }

    #[test]
    fn differing_bytes() {
        assert_eq!(differing(&[1, 2, 3], &[1, 2, 3]), None);
        assert_eq!(differing(&[1, 2, 3, 4], &[1, 9, 3, 8]), Some((1, 2)));
    }

    #[test]
    fn pairs_counted_without_overlap() {
        for s in &STATS {
            s.store(0, Ordering::Relaxed);
        }
        *LAST_TOUCH.lock().unwrap() = None;
        note_pair(t(&[1], false, false), 10);
        note_pair(t(&[2], false, false), 4);
        note_pair(t(&[3], false, false), 7);
        note_pair(t(&[3], false, false), 7);
        assert_eq!(STATS[stat::PAIRS].load(Ordering::Relaxed), 3);
        assert_eq!(STATS[stat::DISJOINT].load(Ordering::Relaxed), 2);
        assert_eq!(STATS[stat::BY_COPIES].load(Ordering::Relaxed), 1);
        assert_eq!(STATS[stat::PAIRABLE_US].load(Ordering::Relaxed), 4);
    }
}
