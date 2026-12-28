use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

const PLACES: usize = 16;

#[repr(align(128))]
struct Place(AtomicU64);

pub(crate) struct Tally([Place; PLACES]);

impl Tally {
    pub(crate) const fn new() -> Self {
        Tally([const { Place(AtomicU64::new(0)) }; PLACES])
    }

    #[inline]
    pub(crate) fn add(&self, n: u64) {
        self.0[place()].0.fetch_add(n, Relaxed);
    }

    pub(crate) fn sum(&self) -> u64 {
        self.0.iter().map(|p| p.0.load(Relaxed)).sum()
    }
}

#[inline]
fn place() -> usize {
    thread_local!(static PLACE: Cell<usize> = const { Cell::new(usize::MAX) });
    PLACE.with(|p| {
        if p.get() == usize::MAX {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            p.set(NEXT.fetch_add(1, Relaxed) % PLACES);
        }
        p.get()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_all_threads_added_is_summed() {
        static COUNT: Tally = Tally::new();
        std::thread::scope(|s| {
            for _ in 0..PLACES + 4 {
                s.spawn(|| (0..100).for_each(|n| COUNT.add(n % 2)));
            }
        });
        COUNT.add(0);
        assert_eq!(COUNT.sum(), 50 * (PLACES as u64 + 4));
    }
}
