use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use super::Pending;

const HELPERS: usize = 3;
const PIECE: usize = 32 << 10;
const LEAST: usize = 192 << 10;

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_HEAP_SPLIT")
            && std::thread::available_parallelism().is_ok_and(|n| n.get() > 8);
        if on {
            tracing::info!(helpers = HELPERS, "the fed graphics heap: released pages copied by several threads (LEILA_HEAP_SPLIT=1)");
        }
        on
    })
}

thread_local! {
    static INSIDE: Cell<bool> = const { Cell::new(false) };
    static HELD: RefCell<Vec<Pending>> = const { RefCell::new(Vec::new()) };
}

#[inline]
pub(super) fn inside() -> bool {
    INSIDE.with(Cell::get)
}

pub(super) fn hold(pending: &mut Vec<Pending>) {
    HELD.with(|h| h.borrow_mut().append(pending));
}

struct Leave;

impl Drop for Leave {
    fn drop(&mut self) {
        INSIDE.with(|i| i.set(false));
        let mut held = HELD.with(|h| std::mem::take(&mut *h.borrow_mut()));
        copy_all(&held);
        for p in held.drain(..) {
            p.writer.fetch_sub(1, Ordering::Release);
        }
        HELD.with(|h| *h.borrow_mut() = held);
    }
}

pub fn batched<R>(f: impl FnOnce() -> R) -> R {
    if !on() || inside() {
        return f();
    }
    INSIDE.with(|i| i.set(true));
    let _leave = Leave;
    f()
}

struct Batch {
    pieces: Vec<(usize, usize, usize)>,
    next: AtomicUsize,
    left: AtomicUsize,
}

impl Batch {
    fn work(&self) {
        while let Some(&(src, dst, len)) = self.pieces.get(self.next.fetch_add(1, Ordering::Relaxed)) {
            super::take_up(src, dst as *mut u8, len);
            self.left.fetch_sub(1, Ordering::Release);
        }
    }

    fn open(&self) -> bool {
        self.next.load(Ordering::Relaxed) < self.pieces.len()
    }
}

struct Helpers {
    batches: Mutex<Vec<Arc<Batch>>>,
    more: Condvar,
}

fn helpers() -> &'static Helpers {
    static KEPT: OnceLock<&'static Helpers> = OnceLock::new();
    KEPT.get_or_init(|| {
        let kept: &'static Helpers =
            Box::leak(Box::new(Helpers { batches: Mutex::new(Vec::new()), more: Condvar::new() }));
        for i in 0..HELPERS {
            let _ = std::thread::Builder::new().name(format!("leila-heap-{i}")).spawn(move || {
                crate::host::frame_thread();
                raise();
                loop {
                    let batch = {
                        let mut batches = kept.batches.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            batches.retain(|b| b.open());
                            if let Some(b) = batches.first() {
                                break b.clone();
                            }
                            batches = kept.more.wait(batches).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    batch.work();
                }
            });
        }
        kept
    })
}

fn raise() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    }
}

fn copy_all(held: &[Pending]) {
    let total: usize = held.iter().map(|p| p.len).sum();
    if total < LEAST {
        for p in held {
            super::take_up(p.src, p.dst, p.len);
        }
        return;
    }
    let mut pieces = Vec::with_capacity(total / PIECE + held.len());
    for p in held {
        let mut at = 0;
        while at < p.len {
            let n = PIECE.min(p.len - at);
            pieces.push((p.src + at, p.dst as usize + at, n));
            at += n;
        }
    }
    let left = AtomicUsize::new(pieces.len());
    let batch = Arc::new(Batch { pieces, next: AtomicUsize::new(0), left });
    let kept = helpers();
    kept.batches.lock().unwrap_or_else(|e| e.into_inner()).push(batch.clone());
    kept.more.notify_all();
    batch.work();
    let mut spins = 0u32;
    while batch.left.load(Ordering::Acquire) != 0 {
        spins += 1;
        if spins < 256 {
            std::hint::spin_loop();
        } else {
            std::thread::yield_now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_byte_is_taken_before_the_batch_returns() {
        static WRITER: AtomicUsize = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for t in 0..4usize {
                s.spawn(move || {
                    for round in 0..50usize {
                        let sizes = [70_000usize, 1, 65_536, 200_001, 33, 131_072];
                        let from: Vec<Vec<u8>> = sizes
                            .iter()
                            .enumerate()
                            .map(|(k, &n)| (0..n).map(|i| (i * 31 + k * 7 + round + t) as u8).collect())
                            .collect();
                        let mut to: Vec<Vec<u8>> = sizes.iter().map(|&n| vec![0; n]).collect();
                        let held: Vec<Pending> = from
                            .iter()
                            .zip(&mut to)
                            .map(|(a, b)| Pending {
                                src: a.as_ptr() as usize,
                                dst: b.as_mut_ptr(),
                                len: a.len(),
                                writer: &WRITER,
                                fence: false,
                            })
                            .collect();
                        copy_all(&held);
                        assert!(from == to);
                    }
                });
            }
        });
    }

    #[test]
    fn a_batch_lets_its_writers_go_once_its_bytes_are_taken() {
        static WRITER: AtomicUsize = AtomicUsize::new(0);
        let (a, mut b) = (vec![7u8; 300_000], vec![0u8; 300_000]);
        INSIDE.with(|i| i.set(true));
        {
            let _leave = Leave;
            WRITER.fetch_add(1, Ordering::AcqRel);
            hold(&mut vec![Pending {
                src: a.as_ptr() as usize,
                dst: b.as_mut_ptr(),
                len: a.len(),
                writer: &WRITER,
                fence: false,
            }]);
            assert_eq!(WRITER.load(Ordering::Acquire), 1);
        }
        assert!(!inside());
        assert_eq!(WRITER.load(Ordering::Acquire), 0);
        assert!(a == b);
    }
}
