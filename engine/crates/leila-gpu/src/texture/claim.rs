use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_TEX_PASS_CLAIM"))
}

pub(crate) struct SlotClaims {
    held: Mutex<HashMap<(usize, u32), u64>>,
    runs: AtomicU64,
}

impl SlotClaims {
    pub(crate) fn new() -> Self {
        SlotClaims { held: Mutex::new(HashMap::new()), runs: AtomicU64::new(0) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(usize, u32), u64>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    fn claimed(&self, heap: usize, index: u32) -> bool {
        self.lock().contains_key(&(heap, index))
    }
}

pub(crate) struct RunClaims<'a> {
    claims: &'a SlotClaims,
    heap: usize,
    run: u64,
    mine: Vec<u32>,
    pub(crate) passed: u64,
}

impl<'a> RunClaims<'a> {
    pub(crate) fn new(claims: &'a SlotClaims, heap: usize) -> Self {
        let run = claims.runs.fetch_add(1, Relaxed) + 1;
        RunClaims { claims, heap, run, mine: Vec::new(), passed: 0 }
    }

    pub(crate) fn take(&mut self, index: u32) -> bool {
        let holder = *self.claims.lock().entry((self.heap, index)).or_insert(self.run);
        if holder != self.run {
            self.passed += 1;
            return false;
        }
        if self.mine.last() != Some(&index) {
            self.mine.push(index);
        }
        true
    }

    pub(crate) fn release(&mut self) {
        if self.mine.is_empty() {
            return;
        }
        let mut held = self.claims.lock();
        for index in self.mine.drain(..) {
            if held.get(&(self.heap, index)) == Some(&self.run) {
                held.remove(&(self.heap, index));
            }
        }
    }
}

impl Drop for RunClaims<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

pub(crate) static CLAIMS: std::sync::LazyLock<SlotClaims> = std::sync::LazyLock::new(SlotClaims::new);

pub(crate) static PASSED: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
mod tests {
    use super::{RunClaims, SlotClaims};

    #[test]
    fn a_second_run_passes_over_what_the_first_holds_until_it_ends() {
        let claims = SlotClaims::new();
        let mut first = RunClaims::new(&claims, 1);
        let mut second = RunClaims::new(&claims, 1);
        assert!(first.take(7));
        assert!(first.take(9));
        assert!(first.take(7));
        assert!(!second.take(7));
        assert!(second.take(8));
        assert!(!second.take(9));
        assert_eq!((first.passed, second.passed), (0, 2));
        drop(first);
        assert!(!claims.claimed(1, 7) && !claims.claimed(1, 9));
        assert!(claims.claimed(1, 8));
        let mut third = RunClaims::new(&claims, 1);
        assert!(third.take(7));
        second.release();
        assert!(!claims.claimed(1, 8));
        drop(third);
        assert!(!claims.claimed(1, 7));
    }

    #[test]
    fn claims_are_per_heap() {
        let claims = SlotClaims::new();
        let mut a = RunClaims::new(&claims, 1);
        let mut b = RunClaims::new(&claims, 2);
        assert!(a.take(5));
        assert!(b.take(5));
        assert_eq!((a.passed, b.passed), (0, 0));
    }
}
