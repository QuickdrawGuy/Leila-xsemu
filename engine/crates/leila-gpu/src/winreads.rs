use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crate::shadow::Shadow;

const GRAIN: u64 = 256;
pub(crate) const PAGE: u64 = 64 << 10;
const WORD_BYTES: u64 = GRAIN * 64;
const WORDS_A_PAGE: usize = (PAGE / WORD_BYTES) as usize;
pub(crate) const BUS_BYTES_A_MS: f64 = 6.4e6;
const EVERY: u64 = 600;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::asked_for!("LEILA_WINDOW_READS") || crate::pagebuf::mode() == 4)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Exact = 0,
    Wide = 1,
}

pub(crate) enum Place {
    Card,
    Bus,
    Paged(Vec<u8>),
}

impl Place {
    fn of(&self, page: usize) -> usize {
        match self {
            Place::Card => 1,
            Place::Bus => 0,
            Place::Paged(tiles) => match tiles.get(page) {
                Some(2) => 1,
                Some(1) => 0,
                _ => 2,
            },
        }
    }
}

pub(crate) struct Reads {
    marks: [Box<[AtomicU64]>; 2],
    span: [AtomicU32; 2],
    frame: AtomicU64,
    memo: AtomicU64,
    pages: Box<[AtomicU64]>,
    since: Box<[AtomicU32]>,
    sums: [AtomicU64; 5],
    known: AtomicBool,
}

impl Reads {
    pub(crate) fn new(len: u64) -> Reads {
        let words = len.div_ceil(WORD_BYTES) as usize;
        let pages = len.div_ceil(PAGE) as usize;
        let zeros = || (0..words).map(|_| AtomicU64::new(0)).collect::<Box<[AtomicU64]>>();
        Reads {
            marks: [zeros(), zeros()],
            span: [AtomicU32::new(u32::MAX), AtomicU32::new(0)],
            frame: AtomicU64::new(0),
            memo: AtomicU64::new(0),
            pages: (0..pages).map(|_| AtomicU64::new(0)).collect(),
            since: (0..pages).map(|_| AtomicU32::new(0)).collect(),
            sums: [const { AtomicU64::new(0) }; 5],
            known: AtomicBool::new(false),
        }
    }

    fn mark(&self, from: u64, to: u64, kind: Kind, frame: u64) -> bool {
        let set = &self.marks[kind as usize];
        let (g0, g1) = (from / GRAIN, (to - 1) / GRAIN);
        let (w0, w1) = ((g0 / 64) as usize, (g1 / 64) as usize);
        for w in w0..=w1.min(set.len().saturating_sub(1)) {
            let lo = if w == w0 { g0 % 64 } else { 0 };
            let hi = if w == w1 { g1 % 64 } else { 63 };
            let mask = if hi - lo == 63 { u64::MAX } else { ((1u64 << (hi - lo + 1)) - 1) << lo };
            if set[w].load(Ordering::Relaxed) & mask != mask {
                set[w].fetch_or(mask, Ordering::Relaxed);
            }
        }
        if self.span[0].load(Ordering::Relaxed) > w0 as u32 {
            self.span[0].fetch_min(w0 as u32, Ordering::Relaxed);
        }
        if self.span[1].load(Ordering::Relaxed) < w1 as u32 + 1 {
            self.span[1].fetch_max(w1 as u32 + 1, Ordering::Relaxed);
        }
        let f = frame + 1;
        self.frame.load(Ordering::Relaxed) != f && self.frame.swap(f, Ordering::Relaxed) != f
    }

    fn fold(&self, out: &mut Vec<(u32, u32, u32)>) {
        let words = self.marks[0].len();
        let w0 = self.span[0].swap(u32::MAX, Ordering::Relaxed) as usize;
        let w1 = (self.span[1].swap(0, Ordering::Relaxed) as usize).min(words);
        for w in w0..w1 {
            let exact = self.marks[0][w].swap(0, Ordering::Relaxed);
            let all = self.marks[1][w].swap(0, Ordering::Relaxed) | exact;
            if all == 0 {
                continue;
            }
            let page = (w / WORDS_A_PAGE) as u32;
            let (e, a) = (exact.count_ones() * GRAIN as u32, all.count_ones() * GRAIN as u32);
            match out.last_mut() {
                Some(last) if last.0 == page => {
                    last.1 += e;
                    last.2 += a;
                }
                _ => out.push((page, e, a)),
            }
        }
    }

    pub(crate) fn take_since(&self, page: u32) -> u32 {
        self.since.get(page as usize).map_or(0, |s| s.swap(0, Ordering::Relaxed))
    }
}

static TOUCHED: Mutex<Vec<Weak<Shadow>>> = Mutex::new(Vec::new());
static KNOWN: Mutex<Vec<Weak<Shadow>>> = Mutex::new(Vec::new());

static PERIOD: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

pub(crate) fn read(shadow: &Arc<Shadow>, address: u64, len: u64, kind: Kind) {
    let Some(reads) = shadow.window_reads() else {
        return;
    };
    let (start, size) = shadow.span();
    let from = address.saturating_sub(start).min(size);
    let to = address.saturating_add(len).saturating_sub(start).min(size);
    if from >= to {
        return;
    }
    reads.sums[if kind == Kind::Exact { 2 } else { 4 }].fetch_add(to - from, Ordering::Relaxed);
    let frame = crate::frame::current();
    let key = from.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ to.wrapping_mul(0xc2b2_ae3d_27d4_eb4f).rotate_left(17)
        ^ frame.wrapping_mul(0x1656_67b1_9e37_79f9).rotate_left(41)
        ^ kind as u64;
    if reads.memo.swap(key, Ordering::Relaxed) == key {
        return;
    }
    if reads.mark(from, to, kind, frame) {
        TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(shadow));
    }
}

pub(crate) fn frame_end(frame: u64) {
    if !on() {
        return;
    }
    let touched = std::mem::take(&mut *TOUCHED.lock().unwrap_or_else(|e| e.into_inner()));
    let mut sums = [0u64; 9];
    let mut pages: Vec<(u32, u32, u32)> = Vec::new();
    let mut known: Vec<Weak<Shadow>> = Vec::new();
    for weak in touched {
        let Some(shadow) = weak.upgrade() else {
            continue;
        };
        let Some(reads) = shadow.window_reads_now() else {
            continue;
        };
        pages.clear();
        reads.fold(&mut pages);
        if pages.is_empty() {
            continue;
        }
        let place = shadow.read_place();
        let paged = matches!(place, Place::Paged(_));
        let (mut exact, mut all) = (0u64, 0u64);
        for &(page, e, a) in &pages {
            let (e, a) = (u64::from(e), u64::from(a));
            if let Some(p) = reads.pages.get(page as usize) {
                p.fetch_add(a, Ordering::Relaxed);
            }
            if let Some(s) = reads.since.get(page as usize) {
                let _ = s.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |s| Some(s.saturating_add(a as u32)));
            }
            match place.of(page as usize) {
                0 => {
                    sums[0] += e;
                    sums[1] += a;
                }
                1 => {
                    sums[2] += e;
                    sums[3] += a;
                    if paged {
                        sums[8] += a;
                    }
                }
                _ => sums[4] += a,
            }
            exact += e;
            all += a;
        }
        reads.sums[0].fetch_add(exact, Ordering::Relaxed);
        reads.sums[1].fetch_add(all, Ordering::Relaxed);
        reads.sums[3].fetch_add(1, Ordering::Relaxed);
        if !reads.known.swap(true, Ordering::Relaxed) {
            known.push(weak);
        }
    }
    if !known.is_empty() {
        KNOWN.lock().unwrap_or_else(|e| e.into_inner()).extend(known);
    }
    sums[7] = 1;
    for (total, add) in PERIOD.iter().zip(sums) {
        if add != 0 {
            total.fetch_add(add, Ordering::Relaxed);
        }
    }
    static LAST: AtomicU64 = AtomicU64::new(0);
    if frame != 0 && frame.is_multiple_of(EVERY) && LAST.swap(frame, Ordering::Relaxed) != frame {
        report(frame);
    }
}

pub(crate) fn cover(pages: &mut [u64], shares: &[f64]) -> Vec<u64> {
    pages.sort_unstable_by(|a, b| b.cmp(a));
    let total: u64 = pages.iter().sum();
    shares
        .iter()
        .map(|&share| {
            if total == 0 {
                return 0;
            }
            let want = (total as f64 * share).ceil() as u64;
            let mut sum = 0u64;
            let n = pages
                .iter()
                .position(|&b| {
                    sum += b;
                    sum >= want
                })
                .map_or(pages.len(), |at| at + 1);
            n as u64 * PAGE
        })
        .collect()
}

struct Row {
    start: u64,
    len: u64,
    place: String,
    all: u64,
    exact: u64,
    asked: u64,
    frames: u64,
    pages: u64,
}

fn report(frame: u64) {
    let mut p: [u64; 9] = std::array::from_fn(|i| PERIOD[i].swap(0, Ordering::Relaxed));
    let frames = p[7].max(1) as f64;
    let mb = |b: u64| b as f64 / f64::from(1u32 << 20);
    let known = std::mem::take(&mut *KNOWN.lock().unwrap_or_else(|e| e.into_inner()));
    let mut rows: Vec<Row> = Vec::with_capacity(known.len());
    let mut pc_pages: Vec<u64> = Vec::new();
    for weak in known {
        let Some(shadow) = weak.upgrade() else {
            continue;
        };
        let Some(reads) = shadow.window_reads_now() else {
            continue;
        };
        reads.known.store(false, Ordering::Relaxed);
        let place = shadow.read_place();
        let mut read_pages = 0u64;
        for (page, bytes) in reads.pages.iter().enumerate() {
            let b = bytes.swap(0, Ordering::Relaxed);
            if b == 0 {
                continue;
            }
            read_pages += 1;
            if place.of(page) == 0 {
                pc_pages.push(b);
            }
        }
        let [exact, all, asked, frames_read, asked_wide] = reads.sums.each_ref().map(|s| s.swap(0, Ordering::Relaxed));
        p[5] += asked;
        p[6] += asked_wide;
        let (start, len) = shadow.span();
        let place = match &place {
            Place::Card => "card".to_string(),
            Place::Bus => "PC".to_string(),
            Place::Paged(tiles) => format!(
                "paged ({} of {} tiles on the card, {} in the PC's memory)",
                tiles.iter().filter(|&&t| t == 2).count(),
                tiles.len(),
                tiles.iter().filter(|&&t| t == 1).count()
            ),
        };
        rows.push(Row { start, len, place, all, exact, asked: asked + asked_wide, frames: frames_read, pages: read_pages });
    }
    let read_pc_pages = pc_pages.len() as u64;
    let covers = cover(&mut pc_pages, &[0.5, 0.8, 0.95]);
    tracing::info!(
        "window reads a frame over {frames:.0} frames to frame {frame} (LEILA_WINDOW_READS): from windows in the PC's memory {:.1} MB \
         (exact {:.1} MB; wide: root views to the end and the heap's views, an upper bound), from the card {:.1} MB (exact {:.1} MB; \
         of it hot pages {:.1} MB), from tiles with no memory {:.1} MB; asked {:.1} MB exact + {:.1} MB wide (every draw counted); \
         {} windows read, {} pages ({:.0} MB) read in the PC's memory, the most read of them covering 50/80/95 % of those bytes: \
         {:.0}/{:.0}/{:.0} MB; the bus at 6.4 GB/s: {:.1} ms a frame (exact {:.1} ms)",
        mb(p[1]) / frames,
        mb(p[0]) / frames,
        mb(p[3]) / frames,
        mb(p[2]) / frames,
        mb(p[8]) / frames,
        mb(p[4]) / frames,
        mb(p[5]) / frames,
        mb(p[6]) / frames,
        rows.len(),
        read_pc_pages,
        mb(read_pc_pages * PAGE),
        mb(covers[0]),
        mb(covers[1]),
        mb(covers[2]),
        p[1] as f64 / frames / BUS_BYTES_A_MS,
        p[0] as f64 / frames / BUS_BYTES_A_MS,
    );
    rows.sort_unstable_by_key(|a| std::cmp::Reverse(a.all));
    let mut running = 0u64;
    for row in rows.iter().take(20) {
        running += row.all;
        tracing::info!(
            "  window reads: {:#x} {:7.2} MB, {}: {:6.2} MB a frame (exact {:.2}), asked {:.2} MB a frame, read in {} frames, {} pages read; {:.1} MB a frame down the table",
            row.start,
            mb(row.len),
            row.place,
            mb(row.all) / frames,
            mb(row.exact) / frames,
            mb(row.asked) / frames,
            row.frames,
            row.pages,
            mb(running) / frames,
        );
    }
    if crate::pagebuf::four() {
        crate::hotpages::report(frames, p[8], p[1], p[3]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frames_reads_are_counted_once_and_by_page() {
        let reads = Reads::new(4 * PAGE);
        assert!(reads.mark(100, 300, Kind::Exact, 7), "the first mark of the frame");
        assert!(!reads.mark(100, 300, Kind::Exact, 7), "not the first");
        reads.mark(0, 512, Kind::Wide, 7);
        reads.mark(PAGE + PAGE / 2, 2 * PAGE + 256, Kind::Exact, 7);
        let mut out = Vec::new();
        reads.fold(&mut out);
        assert_eq!(out[0], (0, 512, 512));
        assert_eq!(out[1], (1, (PAGE / 2) as u32, (PAGE / 2) as u32));
        assert_eq!(out[2], (2, 256, 256));
        out.clear();
        reads.fold(&mut out);
        assert!(out.is_empty());
        assert!(reads.mark(0, 1, Kind::Exact, 8), "a new frame");
    }

    #[test]
    fn the_cover_counts_the_most_read_pages_first() {
        let mut pages = vec![10, 70, 20];
        assert_eq!(cover(&mut pages, &[0.5, 0.8, 0.95, 1.0]), vec![PAGE, 2 * PAGE, 3 * PAGE, 3 * PAGE]);
        assert_eq!(cover(&mut [], &[0.5]), vec![0]);
    }
}
