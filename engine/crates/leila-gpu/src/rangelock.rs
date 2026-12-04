use std::sync::{Condvar, Mutex, MutexGuard};

pub(crate) type Range = (usize, usize);

pub(crate) const ALL: Range = (0, usize::MAX);

pub(crate) struct RangeLock {
    state: Mutex<State>,
    changed: Condvar,
    writer: Mutex<()>,
}

struct State {
    writing: Vec<Range>,
    reading: Vec<(Range, u64)>,
    next: u64,
}

fn meets(a: Range, b: Range) -> bool {
    a.0 < b.1 && b.0 < a.1
}

fn meets_any(ranges: &[Range], r: Range) -> bool {
    let i = ranges.partition_point(|w| w.1 <= r.0);
    ranges.get(i).is_some_and(|&w| meets(w, r))
}

pub(crate) fn joined(ranges: &[Range]) -> Vec<Range> {
    let mut v: Vec<Range> = ranges.iter().copied().filter(|r| r.1 > r.0).collect();
    v.sort_unstable();
    let mut out: Vec<Range> = Vec::with_capacity(v.len());
    for r in v {
        match out.last_mut() {
            Some(last) if r.0 <= last.1 => last.1 = last.1.max(r.1),
            _ => out.push(r),
        }
    }
    out
}

pub(crate) fn range(at: usize, len: usize) -> Range {
    (at, at.saturating_add(len))
}

impl RangeLock {
    pub(crate) const fn new() -> Self {
        RangeLock {
            state: Mutex::new(State { writing: Vec::new(), reading: Vec::new(), next: 0 }),
            changed: Condvar::new(),
            writer: Mutex::new(()),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn read(&self, r: Range) -> RangeRead<'_> {
        let r = (r.0, r.1.max(r.0.saturating_add(1)));
        let mut s = self.state();
        while meets_any(&s.writing, r) {
            s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        self.enter(s, r)
    }

    pub(crate) fn try_read(&self, r: Range) -> Option<RangeRead<'_>> {
        let r = (r.0, r.1.max(r.0.saturating_add(1)));
        let s = self.state();
        if meets_any(&s.writing, r) {
            return None;
        }
        Some(self.enter(s, r))
    }

    fn enter(&self, mut s: MutexGuard<'_, State>, r: Range) -> RangeRead<'_> {
        let ticket = s.next;
        s.next += 1;
        s.reading.push((r, ticket));
        RangeRead { lock: self, ticket }
    }

    pub(crate) fn write(&self, ranges: &[Range]) -> RangeWrite<'_> {
        let writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let ranges = joined(ranges);
        let mut s = self.state();
        debug_assert!(s.writing.is_empty());
        s.writing = ranges;
        while s.reading.iter().any(|&(r, _)| meets_any(&s.writing, r)) {
            s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        drop(s);
        RangeWrite { lock: self, _writer: writer }
    }

    #[cfg(test)]
    fn readers(&self) -> usize {
        self.state().reading.len()
    }
}

pub(crate) struct RangeRead<'a> {
    lock: &'a RangeLock,
    ticket: u64,
}

impl Drop for RangeRead<'_> {
    fn drop(&mut self) {
        let mut s = self.lock.state();
        let wake = if let Some(i) = s.reading.iter().position(|&(_, t)| t == self.ticket) {
            let (r, _) = s.reading.swap_remove(i);
            meets_any(&s.writing, r)
        } else {
            false
        };
        drop(s);
        if wake {
            self.lock.changed.notify_all();
        }
    }
}

pub(crate) struct RangeWrite<'a> {
    lock: &'a RangeLock,
    _writer: MutexGuard<'a, ()>,
}

impl Drop for RangeWrite<'_> {
    fn drop(&mut self) {
        self.lock.state().writing.clear();
        self.lock.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn ranges_are_joined_sorted_and_apart() {
        assert_eq!(joined(&[(10, 20), (0, 5), (5, 7), (15, 30), (40, 40)]), vec![(0, 7), (10, 30)]);
        assert!(meets((0, 10), (9, 11)) && !meets((0, 10), (10, 11)));
    }

    #[test]
    fn joined_overlap_search_matches_the_linear_reference() {
        let ranges = joined(&[(30, 40), (10, 20), (20, 25), (50, 60), (70, 70)]);
        for a in 0..=65 {
            for b in a..=65 {
                let r = (a, b);
                assert_eq!(meets_any(&ranges, r), ranges.iter().any(|&w| meets(w, r)), "{r:?}");
            }
        }
        assert!(!meets_any(&[], ALL));
        assert!(meets_any(&ranges, ALL));
        assert!(!meets_any(&ranges, (usize::MAX, usize::MAX)));
    }

    #[test]
    fn a_reader_apart_from_the_writer_does_not_wait_and_one_that_meets_it_does() {
        let lock = RangeLock::new();
        let w = lock.write(&[(100, 200)]);
        assert!(lock.try_read((0, 100)).is_some());
        assert!(lock.try_read((200, 300)).is_some());
        assert!(lock.try_read((150, 151)).is_none());
        assert!(lock.try_read((0, 101)).is_none());
        assert!(lock.try_read(ALL).is_none());
        drop(w);
        assert!(lock.try_read((150, 151)).is_some());
    }

    #[test]
    fn a_writer_waits_for_readers_that_meet_it_and_not_for_others() {
        let lock = Arc::new(RangeLock::new());
        let apart = lock.read((0, 50));
        let meeting = lock.read((90, 110));
        let done = Arc::new(AtomicBool::new(false));
        let writer = {
            let (lock, done) = (lock.clone(), done.clone());
            std::thread::spawn(move || {
                let _w = lock.write(&[(100, 200)]);
                done.store(true, Ordering::SeqCst);
            })
        };
        std::thread::sleep(Duration::from_millis(50));
        assert!(!done.load(Ordering::SeqCst), "the writer went on past a reader of its range");
        assert!(lock.try_read((150, 160)).is_none());
        assert!(lock.try_read((300, 400)).is_some());
        drop(meeting);
        writer.join().unwrap();
        assert!(done.load(Ordering::SeqCst));
        drop(apart);
        assert_eq!(lock.readers(), 0);
    }

    #[test]
    fn writers_come_one_at_a_time_even_apart() {
        let lock = Arc::new(RangeLock::new());
        let inside = Arc::new(AtomicU32::new(0));
        let threads: Vec<_> = (0..4)
            .map(|k| {
                let (lock, inside) = (lock.clone(), inside.clone());
                std::thread::spawn(move || {
                    for _ in 0..200 {
                        let _w = lock.write(&[(k * 1000, k * 1000 + 10)]);
                        assert_eq!(inside.fetch_add(1, Ordering::SeqCst), 0);
                        std::hint::spin_loop();
                        inside.fetch_sub(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
    }

    fn xorshift(s: &mut u64) -> u64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }

    #[test]
    fn a_reader_never_sees_a_page_in_the_middle_of_a_change() {
        const PAGES: usize = 64;
        const GAP: u64 = u64::MAX;
        let lock = Arc::new(RangeLock::new());
        let pages: Arc<Vec<AtomicU64>> = Arc::new((0..PAGES).map(|_| AtomicU64::new(0)).collect());
        let stop = Arc::new(AtomicBool::new(false));
        let during = Arc::new(AtomicU64::new(0));
        let changing = Arc::new(AtomicBool::new(false));
        let readers: Vec<_> = (0..6u64)
            .map(|k| {
                let (lock, pages, stop, during, changing) =
                    (lock.clone(), pages.clone(), stop.clone(), during.clone(), changing.clone());
                std::thread::spawn(move || {
                    let mut s = 0x9e37_79b9_7f4a_7c15u64 ^ (k + 1);
                    let next = xorshift;
                    let mut reads = 0u64;
                    while reads < 100 || !stop.load(Ordering::Relaxed) {
                        let a = (next(&mut s) as usize) % PAGES;
                        let n = 1 + (next(&mut s) as usize) % 8;
                        let r = (a, (a + n).min(PAGES));
                        let _held = if next(&mut s).is_multiple_of(4) {
                            match lock.try_read(r) {
                                Some(held) => held,
                                None => continue,
                            }
                        } else {
                            lock.read(r)
                        };
                        if changing.load(Ordering::SeqCst) {
                            during.fetch_add(1, Ordering::Relaxed);
                        }
                        for _ in 0..2 {
                            for p in r.0..r.1 {
                                assert_ne!(pages[p].load(Ordering::SeqCst), GAP, "page {p} read in its gap");
                            }
                            std::hint::spin_loop();
                        }
                        reads += 1;
                    }
                    reads
                })
            })
            .collect();
        let writers: Vec<_> = (0..2u64)
            .map(|k| {
                let (lock, pages, changing) = (lock.clone(), pages.clone(), changing.clone());
                std::thread::spawn(move || {
                    let mut s = 0x2545_f491_4f6c_dd1du64 ^ (k + 7);
                    let next = xorshift;
                    let started = Instant::now();
                    let mut changes = 0;
                    while changes < 3000 && started.elapsed() < Duration::from_secs(20) {
                        let ranges: Vec<Range> = (0..1 + next(&mut s) % 3)
                            .map(|_| {
                                let a = (next(&mut s) as usize) % PAGES;
                                (a, (a + 1 + (next(&mut s) as usize) % 4).min(PAGES))
                            })
                            .collect();
                        let _w = lock.write(&ranges);
                        changing.store(true, Ordering::SeqCst);
                        for &(a, b) in &ranges {
                            for p in a..b {
                                pages[p].store(GAP, Ordering::SeqCst);
                            }
                        }
                        for _ in 0..20 {
                            std::hint::spin_loop();
                        }
                        for &(a, b) in &ranges {
                            for p in a..b {
                                pages[p].store(changes + 1, Ordering::SeqCst);
                            }
                        }
                        changing.store(false, Ordering::SeqCst);
                        changes += 1;
                    }
                })
            })
            .collect();
        writers.into_iter().for_each(|t| t.join().unwrap());
        stop.store(true, Ordering::Relaxed);
        let reads: u64 = readers.into_iter().map(|t| t.join().unwrap()).sum();
        assert!(reads > 600);
        assert!(during.load(Ordering::Relaxed) > 0, "no read went on during a change apart from it");
        assert_eq!(lock.readers(), 0);
    }
}
