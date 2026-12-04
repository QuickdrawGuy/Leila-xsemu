use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use super::{BLOCK, DEMOTED_BITS};

pub(crate) fn on() -> bool {
    crate::asked_for!("LEILA_LAZY_BACK")
}

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

fn base() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| number("LEILA_LAZY_BACK_EAGER", 60).max(1))
}

fn most() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| number("LEILA_LAZY_BACK_EAGER_MAX", 3600).max(base()))
}

const LOG_EVERY: u64 = 600;

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Lazy,
    Eager { until: u64 },
}

#[derive(Clone, Debug)]
struct Promo {
    until: u64,
    window: u64,
    views: Vec<usize>,
    lazy: bool,
}

#[derive(Default)]
pub(crate) struct Book {
    blocks: BTreeMap<usize, Promo>,
}

impl Book {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn state(&self, block: usize, now: u64) -> State {
        match self.blocks.get(&block) {
            Some(p) if now < p.until => State::Eager { until: p.until },
            _ => State::Lazy,
        }
    }

    pub(crate) fn touched(&mut self, block: usize, views: &[usize], now: u64, base: u64, most: u64) -> (u64, bool) {
        let window = match self.blocks.get(&block) {
            Some(p) if now < p.until => return (p.window, false),
            Some(p) if now - p.until < p.window => p.window.saturating_mul(2).min(most),
            _ => base,
        };
        self.blocks.insert(block, Promo { until: now + window, window, views: views.to_vec(), lazy: false });
        (window, true)
    }

    pub(crate) fn expire(&mut self, now: u64) -> (u64, Vec<usize>) {
        let mut views = Vec::new();
        let mut blocks = 0;
        self.blocks.retain(|_, p| {
            if now < p.until {
                return true;
            }
            if !p.lazy {
                p.lazy = true;
                blocks += 1;
                views.extend_from_slice(&p.views);
            }
            now - p.until < p.window
        });
        views.retain(|v| self.blocks.values().all(|p| now >= p.until || !p.views.contains(v)));
        (blocks, views)
    }

    pub(crate) fn eager(&self, now: u64) -> usize {
        self.blocks.values().filter(|p| now < p.until).count()
    }
}

static BOOK: Mutex<Book> = Mutex::new(Book { blocks: BTreeMap::new() });

fn book() -> MutexGuard<'static, Book> {
    BOOK.lock().unwrap_or_else(|e| e.into_inner())
}

mod n {
    pub(super) const LEFT: usize = 0;
    pub(super) const BROUGHT: usize = 1;
    pub(super) const READS: usize = 2;
    pub(super) const WRITES: usize = 3;
    pub(super) const PROMOTED: usize = 4;
    pub(super) const RELAZY: usize = 5;
    pub(super) const COUNT: usize = 6;
}

static COUNTS: [AtomicU64; n::COUNT] = [const { AtomicU64::new(0) }; n::COUNT];

fn count(which: usize, by: u64) {
    COUNTS[which].fetch_add(by, Ordering::Relaxed);
}

pub(crate) fn left(blocks: u64) {
    count(n::LEFT, blocks);
}

pub(crate) fn faulted(write: bool) {
    count(if write { n::WRITES } else { n::READS }, 1);
}

pub(crate) fn brought() {
    count(n::BROUGHT, 1);
}

pub(crate) fn touched(block: usize, views: &[usize]) {
    let now = crate::frame::current();
    let (_, promoted) = book().touched(block, views, now, base(), most());
    if promoted {
        for &view in views {
            DEMOTED_BITS.set(view);
        }
        count(n::PROMOTED, 1);
    }
}

pub(crate) fn tick() {
    if !on() {
        return;
    }
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::frame::current();
    let last = LAST.load(Ordering::Relaxed);
    if now == last || LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let (blocks, views) = book().expire(now);
    for &view in &views {
        DEMOTED_BITS.clear(view);
    }
    count(n::RELAZY, blocks);
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    let logged = LOGGED.load(Ordering::Relaxed);
    if logged == 0 {
        LOGGED.store(now.max(1), Ordering::Relaxed);
        return;
    }
    if now < logged + LOG_EVERY || LOGGED.compare_exchange(logged, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    log((now - logged) as f64);
}

fn log(frames: f64) {
    let c: Vec<u64> = COUNTS.iter().map(|c| c.swap(0, Ordering::Relaxed)).collect();
    let mb = |blocks: u64| blocks as f64 * BLOCK as f64 / (1 << 20) as f64 / frames;
    let now = crate::frame::current();
    let eager = book().eager(now);
    tracing::info!(
        "lazy copy-back per frame over {frames:.0} frames (LEILA_LAZY_BACK=1): {:.2} MB not copied back ({:.2} MB left on the \
         card, {:.2} MB brought back on a touch); {} faults ({} reads, {} writes); {} blocks promoted back to eager, {} lazy \
         again, {} eager now, {} on the card now (eager {}-{} frames)",
        mb(c[n::LEFT].saturating_sub(c[n::BROUGHT])),
        mb(c[n::LEFT]),
        mb(c[n::BROUGHT]),
        c[n::READS] + c[n::WRITES],
        c[n::READS],
        c[n::WRITES],
        c[n::PROMOTED],
        c[n::RELAZY],
        eager,
        super::ACTIVE_COUNT.load(Ordering::Relaxed),
        base(),
        most(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazy_then_fault_then_eager_then_lazy_again() {
        let mut book = Book::default();
        assert_eq!(book.state(7, 100), State::Lazy);
        assert_eq!(book.touched(7, &[7, 9], 100, 60, 3600), (60, true));
        assert_eq!(book.state(7, 100), State::Eager { until: 160 });
        assert_eq!(book.state(7, 159), State::Eager { until: 160 });
        assert_eq!(book.eager(120), 1);
        assert_eq!(book.touched(7, &[7, 9], 130, 60, 3600), (60, false));
        assert_eq!(book.state(7, 130), State::Eager { until: 160 });
        assert_eq!(book.expire(159), (0, vec![]));
        assert_eq!(book.expire(160), (1, vec![7, 9]));
        assert_eq!(book.state(7, 160), State::Lazy);
        assert_eq!(book.expire(161), (0, vec![]));
        assert_eq!(book.eager(161), 0);
    }

    #[test]
    fn a_block_read_again_soon_gets_longer_windows_up_to_the_most() {
        let mut book = Book::default();
        let mut now = 0;
        let mut windows = Vec::new();
        for _ in 0..8 {
            let (window, promoted) = book.touched(3, &[3], now, 60, 400);
            assert!(promoted);
            windows.push(window);
            now += window;
            assert_eq!(book.expire(now), (1, vec![3]));
            now += 1;
        }
        assert_eq!(windows, vec![60, 120, 240, 400, 400, 400, 400, 400]);
    }

    #[test]
    fn a_block_left_alone_long_enough_starts_over() {
        let mut book = Book::default();
        assert_eq!(book.touched(5, &[5], 0, 60, 3600), (60, true));
        assert_eq!(book.expire(60), (1, vec![5]));
        assert_eq!(book.touched(5, &[5], 61, 60, 3600), (120, true));
        assert_eq!(book.expire(181), (1, vec![5]));
        assert_eq!(book.expire(301), (0, vec![]));
        assert!(book.blocks.is_empty());
        assert_eq!(book.touched(5, &[5], 400, 60, 3600), (60, true));
    }

    #[test]
    fn promotion_and_expiry_set_and_clear_the_eager_bits() {
        let views = [0x7_0000_0000usize / BLOCK, 0x7_1000_0000usize / BLOCK];
        let mut book = Book::default();
        let (_, promoted) = book.touched(views[0], &views, 10, 5, 50);
        assert!(promoted);
        for &v in &views {
            DEMOTED_BITS.set(v);
        }
        assert!(views.iter().all(|&v| super::super::is_demoted(v)));
        for v in book.expire(15).1 {
            DEMOTED_BITS.clear(v);
        }
        assert!(views.iter().all(|&v| !super::super::is_demoted(v)));
    }
}
