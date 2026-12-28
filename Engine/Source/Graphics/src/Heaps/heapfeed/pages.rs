use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence};

use super::{Event, RANGE, TRANSIENT, written};
use crate::traffic::{self, Print};

const BLOCK: usize = 4096;
const JOINED: usize = 1;

struct Block {
    print: [AtomicU64; 4],
    turn: AtomicU64,
}

struct Table {
    base: usize,
    blocks: Box<[Block]>,
}

static TABLE: OnceLock<Table> = OnceLock::new();

const WHOLE_EVERY: u64 = 64;
static TOLD: AtomicU64 = AtomicU64::new(0);
static BELOW: AtomicBool = AtomicBool::new(false);
static PARTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static ANY_PART: AtomicBool = AtomicBool::new(false);

pub(super) static NOT_SENT: AtomicU64 = AtomicU64::new(0);

pub(crate) static LEFT_OUT: AtomicBool = AtomicBool::new(false);

static CARD_FROM: AtomicUsize = AtomicUsize::new(usize::MAX);

static LABELLED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];

fn labelled_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_HEAP_PAGES");
        if on {
            tracing::info!(
                "the fed graphics heap: of transient pages the title labelled read-only for the card only changed blocks go up (LEILA_HEAP_PAGES)"
            );
        }
        on
    });
    configured != crate::flip::on(crate::flip::HEAP_PAGES)
}

pub(super) fn idle_labelled() -> Option<&'static str> {
    if LABELLED[1].load(Ordering::Relaxed) {
        None
    } else if !super::coalesce_on() {
        Some("LEILA_HEAP_COALESCE=1 is needed")
    } else if LABELLED[0].load(Ordering::Relaxed) {
        Some("no block of a transient page was unchanged")
    } else {
        Some("no transient page lay in memory labelled read-only for the card")
    }
}

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_PAGES_CHANGED");
        if on {
            tracing::info!("the fed graphics heap: of the transient pages only changed blocks go up (LEILA_PAGES_CHANGED=1)");
        }
        on
    });
    configured != crate::flip::on(crate::flip::PAGES_CHANGED)
}

impl Table {
    fn new(base: usize, end: usize) -> Self {
        let block = |_| Block { print: [const { AtomicU64::new(0) }; 4], turn: AtomicU64::new(0) };
        Table { base, blocks: (0..(end - base) / BLOCK).map(block).collect() }
    }

    fn whole(&self, from: usize, to: usize) -> std::ops::Range<usize> {
        let first = from.saturating_sub(self.base).div_ceil(BLOCK);
        let end = (to.saturating_sub(self.base) / BLOCK).min(self.blocks.len());
        first..end.max(first)
    }

    fn touched(&self, from: usize, to: usize) -> std::ops::Range<usize> {
        let first = (from.saturating_sub(self.base) / BLOCK).min(self.blocks.len());
        let end = to.saturating_sub(self.base).div_ceil(BLOCK).min(self.blocks.len());
        first..end.max(first)
    }

    fn at(&self, block: usize) -> usize {
        self.base + block * BLOCK
    }

    fn get(&self, block: usize) -> Print {
        self.blocks[block].print.each_ref().map(|w| w.load(Ordering::Acquire))
    }

    fn set(&self, block: usize, print: Print) {
        for (to, word) in self.blocks[block].print.iter().zip(print) {
            to.store(word, Ordering::Release);
        }
    }

    fn turn(&self, block: usize) -> u64 {
        self.blocks[block].turn.load(Ordering::SeqCst)
    }

    fn forget(&self, from: usize, to: usize) {
        let blocks = self.touched(from, to);
        if blocks.is_empty() {
            return;
        }
        for block in blocks {
            self.blocks[block].turn.fetch_add(1, Ordering::SeqCst);
            self.set(block, [0; 4]);
        }
        fence(Ordering::SeqCst);
    }

    fn keep(&self, block: usize, turn: u64, print: Print) {
        if self.turn(block) != turn {
            return;
        }
        self.set(block, print);
        fence(Ordering::SeqCst);
        if self.turn(block) != turn {
            self.set(block, [0; 4]);
        }
    }
}

pub(super) fn forget(from: usize, to: usize) {
    if let Some(table) = TABLE.get() {
        table.forget(from, to);
    }
}

pub(super) fn card_from(from: usize) {
    let pool = TRANSIENT.each_ref().map(|t| t.load(Ordering::Relaxed) as usize);
    if from < pool[0] || from >= pool[1] || CARD_FROM.load(Ordering::Relaxed) <= from {
        return;
    }
    if CARD_FROM.fetch_min(from, Ordering::AcqRel) == usize::MAX {
        tracing::info!(
            "the fed graphics heap: the card writes the transient pool from {from:#x} on, no length told; pages past it go up whole"
        );
    }
}

fn table(from: usize, to: usize, labelled: bool) -> Option<&'static Table> {
    let pool = TRANSIENT.each_ref().map(|t| t.load(Ordering::Relaxed) as usize);
    let heap = [1, 0].map(|i| RANGE[i].load(Ordering::Acquire) as usize);
    if heap[0] == 0 || pool[0] >= pool[1] || from < pool[0].max(heap[1]) || to > pool[1].min(heap[0]) {
        return None;
    }
    if !super::cards_own_mine(|own| own.is_none_or(|own| own.iter().all(|&(a, b)| b <= from || a >= to))) {
        return None;
    }
    if !super::coalesce_on() {
        return None;
    }
    if !labelled
        && (to > CARD_FROM.load(Ordering::Acquire)
            || super::CARD_WRITTEN.read().unwrap_or_else(|e| e.into_inner()).meets(from, to))
    {
        return None;
    }
    let table = TABLE.get_or_init(|| Table::new(pool[0], pool[1]));
    (table.base == pool[0]).then_some(table)
}

pub(super) fn idle_parts() -> Option<&'static str> {
    if BELOW.load(Ordering::Relaxed) {
        Some("a transient page was written below its last cursor")
    } else if ANY_PART.load(Ordering::Relaxed) {
        None
    } else {
        Some("no transient page's last cursor was told")
    }
}

pub(super) fn line(frames: f64) {
    let [pages, bytes] = PARTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    if pages > 0.0 {
        tracing::info!(
            "traffic, transient pages, a frame: {pages:.1} looked at from their last cursor on, {:.2} MB below it left alone",
            bytes / 1e6
        );
    }
}

fn begins(at: usize, end: usize, used: usize, base: usize) -> usize {
    if used <= at || used > end {
        return at;
    }
    (base + (used - base) / BLOCK * BLOCK).max(at)
}

pub fn page_written(at: usize, len: usize, event: Event) {
    page_written_from(at, len, event, at);
}

pub fn page_written_from(at: usize, len: usize, event: Event, used: usize) {
    if len < BLOCK || !super::on() || crate::inplace::on() || super::lent::all_on() {
        return written(at, len, event);
    }
    let labelled = labelled_on() && crate::regions::in_execute_read(at, len);
    if !labelled && !on() {
        return written(at, len, event);
    }
    let (end, full) = (at + len, len);
    let Some(table) = table(at, end, labelled) else {
        return written(at, len, event);
    };
    let below = if labelled && crate::perf_flags::feed_lean() { begins(at, end, used, table.base) } else { at };
    let whole = below == at || BELOW.load(Ordering::Relaxed) || TOLD.fetch_add(1, Ordering::Relaxed) % WHOLE_EVERY == 0;
    let (at, len) = if whole { (at, len) } else { (below, end - below) };
    if !whole {
        PARTS[0].fetch_add(1, Ordering::Relaxed);
        PARTS[1].fetch_add((below - (end - full)) as u64, Ordering::Relaxed);
        ANY_PART.store(true, Ordering::Relaxed);
        if len == 0 {
            return;
        }
    }
    let blocks = table.whole(at, end);
    let first = blocks.start;
    let turns: Vec<u64> = blocks.clone().map(|b| table.turn(b)).collect();
    fence(Ordering::SeqCst);
    let prints: Vec<Option<Print>> = blocks.map(|b| traffic::print(table.at(b), BLOCK)).collect();
    let same: Vec<bool> = prints.iter().enumerate().map(|(i, p)| *p == Some(table.get(first + i))).collect();
    if (0..same.len()).any(|i| table.at(first + i) < below && !same[i] && table.get(first + i) != [0; 4])
        && !BELOW.swap(true, Ordering::Relaxed)
    {
        tracing::warn!("the fed graphics heap: a transient page was written below its last cursor; pages are looked at whole from now on (LEILA_FEED_LEAN)");
    }
    let not_sent = NOT_SENT.load(Ordering::Acquire);
    let runs = runs(at, end, table.at(first), &same);
    let sent: usize = runs.iter().map(|(from, to)| to - from).sum();
    for &(from, to) in &runs {
        written(from, to - from, event);
    }
    traffic::add(traffic::PAGES_SEEN, len as u64);
    if labelled {
        LABELLED[0].store(true, Ordering::Relaxed);
        LABELLED[1].fetch_or(sent < len, Ordering::Relaxed);
    }
    if sent < len {
        traffic::add(traffic::PAGES_SAME, (len - sent) as u64);
        LEFT_OUT.store(true, Ordering::Relaxed);
    }
    if NOT_SENT.load(Ordering::Acquire) == not_sent {
        for block in runs.iter().flat_map(|&(from, to)| table.whole(from, to)) {
            if let Some(print) = prints[block - first] {
                table.keep(block, turns[block - first] + 1, print);
            }
        }
    }
}

fn runs(from: usize, to: usize, first: usize, same: &[bool]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut add = |a: usize, b: usize| {
        if a >= b {
            return;
        }
        match out.last_mut() {
            Some(last) if a - last.1 <= JOINED * BLOCK => last.1 = b,
            _ => out.push((a, b)),
        }
    };
    if same.is_empty() {
        add(from, to);
        return out;
    }
    add(from, first);
    for (i, same) in same.iter().enumerate() {
        if !same {
            add(first + i * BLOCK, first + (i + 1) * BLOCK);
        }
    }
    add(first + same.len() * BLOCK, to);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: usize = BLOCK;

    #[test]
    fn unchanged_blocks_are_left_out_and_edges_always_go() {
        assert_eq!(runs(0, 6 * B, 0, &[true, true, false, true, true, true]), [(2 * B, 3 * B)]);
        assert!(runs(0, 2 * B, 0, &[true, true]).is_empty());
        assert_eq!(runs(0, 6 * B, 0, &[false, true, false, true, true, false]), [(0, 3 * B), (5 * B, 6 * B)]);
        assert_eq!(runs(100, 4 * B + 7, B, &[true, true, true]), [(100, B), (4 * B, 4 * B + 7)]);
        assert_eq!(runs(100, B - 4, B, &[]), [(100, B - 4)]);
    }

    #[test]
    fn a_page_is_looked_at_from_the_block_of_its_cursor() {
        let (at, end) = (0x10_0000, 0x10_0000 + 32 * B);
        assert_eq!(begins(at, end, at, at), at);
        assert_eq!(begins(at, end, 0, at), at, "not known");
        assert_eq!(begins(at, end, at + 5 * B, at), at + 5 * B);
        assert_eq!(begins(at, end, at + 5 * B - 1, at), at + 4 * B);
        assert_eq!(begins(at, end, end, at), end, "nothing used");
        assert_eq!(begins(at, end, end + 1, at), at, "not of this page");
        assert_eq!(begins(at + 0x80, end, at + 3 * B, at + 0x40), at + 0x40 + 2 * B);
        assert_eq!(begins(at + 0x80, end, at + 0x100, at), at + 0x80);
        assert!(idle_parts().is_some_and(|why| !why.contains(';')));
    }

    #[test]
    fn what_lies_below_a_cursor_may_wait() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |most: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize % most
        };
        let mut title = vec![0u8; 16 * B];
        let (base, len) = (title.as_ptr() as usize, title.len());
        let table = Table::new(base, base + len);
        let mut card = vec![0xaau8; len];
        let mut left = 0;
        for _ in 0..400 {
            let cursor = next(len + 1);
            for at in cursor..len {
                if next(97) == 0 {
                    title[at] = next(256) as u8;
                }
            }
            let from = begins(base, base + len, base + cursor, base);
            left += from - base;
            let blocks = table.whole(from, base + len);
            let first = blocks.start;
            let prints: Vec<_> = blocks.map(|b| traffic::print(table.at(b), B).unwrap()).collect();
            let same: Vec<_> = prints.iter().enumerate().map(|(i, p)| *p == table.get(first + i)).collect();
            for (a, b) in runs(from, base + len, table.at(first), &same) {
                card[a - base..b - base].copy_from_slice(&title[a - base..b - base]);
                let turns: Vec<_> = table.whole(a, b).map(|i| (i, table.turn(i))).collect();
                table.forget(a, b);
                turns.into_iter().for_each(|(i, turn)| table.keep(i, turn + 1, prints[i - first]));
            }
            assert!(card[cursor..] == title[cursor..]);
            for i in 0..16 {
                let known = table.get(i);
                assert!(known == [0; 4] || known == traffic::print(card.as_ptr() as usize + i * B, B).unwrap());
            }
        }
        assert!(left > 0);
    }

    #[test]
    fn without_it_no_page_is_looked_at_and_the_arm_says_so() {
        crate::host::alone_in_process::alone(module_path!(), "without_it_no_page_is_looked_at_and_the_arm_says_so", &[("LEILA_HEAP_PAGES", "0")], without_it_no_page_is_looked_at_and_the_arm_says_so_body);
    }

    fn without_it_no_page_is_looked_at_and_the_arm_says_so_body() {
        assert!(!labelled_on());
        assert!(idle_labelled().is_some_and(|why| !why.contains(';')));
    }

    #[test]
    fn a_range_the_card_may_write_is_met_at_any_byte() {
        let written = super::super::CardWritten { ranges: vec![(100, 200), (5000, 6000)], full: false };
        assert!(written.meets(199, 300) && written.meets(0, 101) && written.meets(5500, 5501) && written.meets(0, 9000));
        assert!(!written.meets(200, 5000) && !written.meets(0, 100) && !written.meets(6000, 7000));
        assert!(super::super::CardWritten { ranges: Vec::new(), full: true }.meets(1, 2));
    }

    #[test]
    fn a_table_forgets_every_block_a_write_touches_and_knows_only_whole_ones() {
        let table = Table::new(0x10_0000, 0x10_0000 + 4 * B);
        (0..4).for_each(|b| table.set(b, [b as u64 + 1; 4]));
        assert_eq!(table.whole(0x10_0001, 0x10_0000 + 3 * B + 1), 1..3);
        assert!(table.whole(0x10_0001, 0x10_0000 + B + 5).is_empty());
        table.forget(0x10_0000 + B + 5, 0x10_0000 + 2 * B + 1);
        assert_eq!([0, 1, 2, 3].map(|b| table.get(b)[0]), [1, 0, 0, 4]);
        table.forget(0x1000, 0x2000);
        table.forget(0x10_0000 + 4 * B, 0x10_0000 + 9 * B);
        assert_eq!([0, 3].map(|b| table.get(b)[0]), [1, 4]);
    }

    #[test]
    fn a_block_another_thread_sent_meanwhile_stays_unknown() {
        let table = Table::new(0x10_0000, 0x10_0000 + 2 * B);
        let turn = table.turn(1);
        table.forget(0x10_0000 + B, 0x10_0000 + 2 * B);
        table.keep(1, turn + 1, [7; 4]);
        assert_eq!(table.get(1), [7; 4]);
        let turn = table.turn(1);
        table.forget(0x10_0000 + B, 0x10_0000 + 2 * B);
        table.forget(0x10_0000 + B + 8, 0x10_0000 + B + 16);
        table.keep(1, turn + 1, [7; 4]);
        assert_eq!(table.get(1), [0; 4]);
        assert_eq!(table.turn(0), 0);
    }

    #[test]
    fn the_card_holds_every_byte_after_each_send() {
        let mut seed = 0x51ed_270b_9f3a_44c1u64;
        let mut next = |most: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize % most
        };
        let mut title = vec![0u8; 8 * B];
        let base = title.as_ptr() as usize;
        let table = Table::new(base, base + title.len());
        let mut card = title.clone();
        for _ in 0..300 {
            for _ in 0..next(4) {
                let at = next(title.len());
                title[at] = next(256) as u8;
            }
            let blocks = table.whole(base, base + title.len());
            let prints: Vec<_> = blocks.map(|b| traffic::print(table.at(b), B).unwrap()).collect();
            let same: Vec<_> = prints.iter().enumerate().map(|(i, p)| *p == table.get(i)).collect();
            for (a, b) in runs(base, base + title.len(), base, &same) {
                card[a - base..b - base].copy_from_slice(&title[a - base..b - base]);
                let turns: Vec<_> = table.whole(a, b).map(|i| (i, table.turn(i))).collect();
                table.forget(a, b);
                turns.into_iter().for_each(|(i, turn)| table.keep(i, turn + 1, prints[i]));
            }
            assert!(prints.iter().enumerate().all(|(i, p)| table.get(i) == *p));
            assert!(card == title);
        }
    }
}
