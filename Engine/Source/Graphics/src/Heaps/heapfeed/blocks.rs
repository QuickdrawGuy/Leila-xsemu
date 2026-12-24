use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use super::{EVENTS, Event, SMALL_MAX};
use crate::traffic::Print;

const BLOCK: usize = 1024;

static FLIPS: AtomicU64 = AtomicU64::new(0);

pub(super) fn flip() {
    FLIPS.fetch_add(1, Relaxed);
}

struct Seen {
    last: HashMap<usize, (Print, u64)>,
    bytes: [[u64; 3]; EVENTS],
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);

impl Seen {
    fn new() -> Self {
        Seen { last: HashMap::new(), bytes: [[0; 3]; EVENTS] }
    }

    fn block(&mut self, event: usize, block: usize, print: Print, flip: u64) {
        let was = self.last.insert(block, (print, flip));
        let same = was.is_some_and(|w| w.0 == print);
        let twice = same && was.is_some_and(|w| w.1 == flip);
        for (sum, counts) in self.bytes[event].iter_mut().zip([true, same, twice]) {
            *sum += if counts { BLOCK as u64 } else { 0 };
        }
    }

    fn forget(&mut self, at: usize, end: usize) {
        for block in at / BLOCK..end.div_ceil(BLOCK) {
            self.last.remove(&block);
        }
    }
}

pub(super) fn seen(event: Event, at: usize, len: usize) {
    let end = at + len;
    let (first, stop) = if len > SMALL_MAX { (at.div_ceil(BLOCK), end / BLOCK) } else { (0, 0) };
    let prints: Vec<_> = (first..stop).map(|b| crate::traffic::print(b * BLOCK, BLOCK)).collect();
    let flip = FLIPS.load(Relaxed);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Seen::new);
    if prints.is_empty() {
        return seen.forget(at, end);
    }
    seen.forget(at, first * BLOCK);
    seen.forget(stop * BLOCK, end);
    for (block, print) in (first..stop).zip(prints) {
        match print {
            Some(print) => seen.block(event as usize, block, print, flip),
            None => seen.forget(block * BLOCK, (block + 1) * BLOCK),
        }
    }
}

struct Stated {
    at: usize,
    len: usize,
    prints: Vec<Option<Print>>,
}

impl Stated {
    fn new(at: usize, len: usize, print: impl Fn(usize, usize) -> Option<Print>) -> Self {
        let prints = (0..len).step_by(BLOCK).map(|o| print(at + o, BLOCK.min(len - o))).collect();
        Stated { at, len, prints }
    }

    fn changed(&self, print: impl Fn(usize, usize) -> Option<Print>) -> usize {
        let blocks = (0..self.len).step_by(BLOCK).map(|o| (o, BLOCK.min(self.len - o)));
        blocks.zip(&self.prints).filter(|&((o, n), was)| print(self.at + o, n) != *was).map(|((_, n), _)| n).sum()
    }
}

fn take_met(all: &mut Vec<Stated>, from: usize, to: usize) -> Vec<Stated> {
    let (met, kept) = std::mem::take(all).into_iter().partition(|s| s.at < to && s.at + s.len > from);
    *all = kept;
    met
}

static STATED: Mutex<Vec<Stated>> = Mutex::new(Vec::new());
static ANY_STATED: AtomicBool = AtomicBool::new(false);
static HELD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(super) fn any_stated() -> bool {
    ANY_STATED.load(Relaxed)
}

pub(super) fn stated(at: usize, len: usize) {
    reused(at, at + len);
    let stated = Stated::new(at, len, crate::traffic::print);
    STATED.lock().unwrap_or_else(|e| e.into_inner()).push(stated);
    ANY_STATED.store(true, Relaxed);
}

pub(super) fn reused(from: usize, to: usize) {
    if !any_stated() {
        return;
    }
    let met = take_met(&mut STATED.lock().unwrap_or_else(|e| e.into_inner()), from, to);
    for stated in met {
        HELD[0].fetch_add(stated.len as u64, Relaxed);
        HELD[1].fetch_add(stated.changed(crate::traffic::print) as u64, Relaxed);
    }
}

pub(super) fn line(frames: f64) {
    if any_stated() {
        let [held, changed] = HELD.each_ref().map(|n| n.swap(0, Relaxed) as f64 / 1e6 / frames);
        tracing::info!(
            "traffic, fed heap (LEILA_TRAFFIC_SAME), MB a frame of the frame heaps' write-backs held against title memory when \
             their buffer came round or they were announced again: {held:.2}, of it in blocks of 1 KiB that had changed since \
             the announcement {changed:.4} (not 0: LEILA_HEAP_IN_PLACE may read other bytes than were announced)"
        );
    }
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(seen) = seen.as_mut() else { return };
    let bytes = std::mem::replace(&mut seen.bytes, [[0; 3]; EVENTS]);
    let of = |event: Event| {
        let [all, same, twice] = bytes[event as usize].map(|n| n as f64 / 1e6 / frames);
        format!("{same:.2} of {all:.2} ({twice:.2} sent since the last flip)")
    };
    tracing::info!(
        "traffic, fed heap (LEILA_TRAFFIC_SAME), MB a frame of large ranges in blocks of 1 KiB that went up with the same \
         bytes before: cache write-backs {}, transient releases {}",
        of(Event::WriteBack),
        of(Event::TransientRelease)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_counts_as_the_same_until_a_small_write_touches_it() {
        let mut seen = Seen::new();
        for (print, flip) in [([1; 4], 5), ([1; 4], 5), ([1; 4], 6), ([2; 4], 6)] {
            seen.block(0, 40, print, flip);
        }
        let b = BLOCK as u64;
        assert_eq!(seen.bytes[0], [4 * b, 2 * b, b]);
        seen.forget(41 * BLOCK - 1, 41 * BLOCK);
        seen.block(0, 40, [2; 4], 6);
        assert_eq!(seen.bytes[0], [5 * b, 2 * b, b]);
        seen.forget(40 * BLOCK, 40 * BLOCK);
        seen.block(0, 40, [2; 4], 7);
        assert_eq!(seen.bytes[0], [6 * b, 3 * b, b]);
    }

    #[test]
    fn a_write_back_that_changed_is_told_by_its_blocks() {
        let mut memory = vec![7u8; 3 * BLOCK];
        let print = |memory: &[u8], at: usize, n: usize| Some([memory[at..at + n].iter().map(|&b| u64::from(b)).sum(), n as u64, 0, 0]);
        let stated = Stated::new(5, 2 * BLOCK + 10, |at, n| print(&memory, at, n));
        assert_eq!(stated.prints.len(), 3);
        (memory[4], memory[2 * BLOCK + 15]) = (0, 0);
        assert_eq!(stated.changed(|at, n| print(&memory, at, n)), 0);
        memory[2 * BLOCK + 14] = 0;
        assert_eq!(stated.changed(|at, n| print(&memory, at, n)), 10);
        memory[5] = 0;
        assert_eq!(stated.changed(|at, n| print(&memory, at, n)), BLOCK + 10);
        assert_eq!(stated.changed(|_, _| None), 2 * BLOCK + 10);
    }

    #[test]
    fn only_the_write_backs_met_are_taken() {
        let one = |at, len| Stated { at, len, prints: Vec::new() };
        let mut all = vec![one(0, 100), one(100, 100), one(300, 50)];
        assert_eq!(take_met(&mut all, 99, 100).iter().map(|s| s.at).collect::<Vec<_>>(), [0]);
        assert!(take_met(&mut all, 200, 300).is_empty());
        assert_eq!(take_met(&mut all, 0, 1000).len(), 2);
        assert!(all.is_empty());
    }
}
