use std::cell::Cell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use crate::heapfeed::Event;
use crate::shadow::Shadow;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_UPLOAD_RETRY");
        if on {
            tracing::info!("uploads that find no memory are made again (LEILA_UPLOAD_RETRY=1)");
        }
        on
    })
}

const REST_MS: u64 = 100;
const WAITS_MS: [u64; 4] = [0, 1, 4, 8];

static SHORT_UNTIL: AtomicU64 = AtomicU64::new(0);

fn short() -> bool {
    crate::host::now_ms() < SHORT_UNTIL.load(Ordering::Relaxed)
}

pub(crate) fn persist<T>(mut ask: impl FnMut(bool) -> Option<T>) -> Option<T> {
    if let Some(made) = ask(false) {
        return Some(made);
    }
    if !on() {
        return None;
    }
    let waits = if short() { &WAITS_MS[..1] } else { &WAITS_MS[..] };
    for &ms in waits {
        if ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        if let Some(made) = ask(true) {
            return Some(made);
        }
    }
    SHORT_UNTIL.store(crate::host::now_ms() + REST_MS, Ordering::Relaxed);
    None
}

enum Lost {
    Heap(usize, usize, Event),
    Copy { shadow: Weak<Shadow>, once: bool },
    Piece(crate::pieces::Unsent),
}

impl Lost {
    fn once(&self) -> bool {
        matches!(self, Lost::Copy { once: true, .. })
    }
}

static LOST: Mutex<Vec<Lost>> = Mutex::new(Vec::new());
static ANY: AtomicBool = AtomicBool::new(false);

thread_local! {
    static AGAIN: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn under_way() -> bool {
    AGAIN.get()
}

fn lost() -> MutexGuard<'static, Vec<Lost>> {
    LOST.lock().unwrap_or_else(|e| e.into_inner())
}

fn note(what: Lost) {
    if !on() || (what.once() && under_way()) {
        return;
    }
    let mut lost = lost();
    lost.push(what);
    ANY.store(true, Ordering::Release);
}

pub(crate) fn heap(from: usize, to: usize, event: Event) {
    if from < to {
        note(Lost::Heap(from, to, event));
    }
}

pub(crate) fn copy(shadow: &Arc<Shadow>) {
    note(Lost::Copy { shadow: Arc::downgrade(shadow), once: !shadow.uploaded() || shadow.readback().is_some() });
}

pub(crate) fn piece(unsent: crate::pieces::Unsent) {
    note(Lost::Piece(unsent));
}

fn joined<E>(mut ranges: Vec<(usize, usize, E)>) -> Vec<(usize, usize, E)> {
    ranges.sort_by_key(|r| r.0);
    let mut out: Vec<(usize, usize, E)> = Vec::with_capacity(ranges.len());
    for (from, to, event) in ranges {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to, event)),
        }
    }
    out
}

pub(crate) fn again() {
    if !ANY.load(Ordering::Acquire) {
        return;
    }
    let taken = {
        let mut lost = lost();
        let all = std::mem::take(&mut *lost);
        let (now, later): (Vec<_>, Vec<_>) = if short() { all.into_iter().partition(Lost::once) } else { (all, Vec::new()) };
        *lost = later;
        ANY.store(!lost.is_empty(), Ordering::Release);
        now
    };
    if taken.is_empty() {
        return;
    }
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(uploads = taken.len(), "uploads that found no memory are made again (said once)"));
    AGAIN.set(true);
    let mut ranges = Vec::new();
    let mut seen = HashSet::new();
    for what in taken {
        match what {
            Lost::Heap(from, to, event) => ranges.push((from, to, event)),
            Lost::Copy { shadow, once } => {
                if !seen.insert(shadow.as_ptr() as usize) {
                    continue;
                }
                if short() && !once {
                    note(Lost::Copy { shadow, once });
                } else {
                    crate::shadow::upload_again(&shadow);
                }
            }
            Lost::Piece(unsent) => {
                if short() {
                    note(Lost::Piece(unsent));
                } else {
                    crate::pieces::go_up_again(unsent);
                }
            }
        }
    }
    for (from, to, event) in joined(ranges) {
        if short() {
            note(Lost::Heap(from, to, event));
        } else {
            crate::heapfeed::written(from, to - from, event);
        }
    }
    AGAIN.set(false);
}

#[cfg(test)]
mod tests {
    use super::joined;

    #[test]
    fn ranges_that_meet_go_up_as_one() {
        let ranges = vec![(40, 50, 'a'), (0, 10, 'b'), (10, 20, 'c'), (45, 48, 'd'), (21, 22, 'e')];
        assert_eq!(joined(ranges), [(0, 20, 'b'), (21, 22, 'e'), (40, 50, 'a')]);
        assert!(joined::<()>(Vec::new()).is_empty());
    }
}
