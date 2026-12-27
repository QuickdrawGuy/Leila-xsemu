use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use leila_gpu::flip;

const ADD: (usize, &[u8]) = (0x25E_6310, &[0x56, 0x57, 0x53, 0xB8, 0x20, 0, 0, 0]);
const ADD_BATCH: (usize, &[u8]) = (0x4F2_AAD0, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20]);
const SCAN_NEXT: usize = 0x2_8578;
const RECORDS: usize = 0x940_BFF0;
const NEXT: usize = 0x957_F170;
const RECORD: usize = 32;
const MOST_RECORDS: usize = (NEXT - RECORDS) / RECORD;
const BATCHES: usize = 0x93F_6820;
const BATCHES_USED: usize = 0x940_BFE0;
const MOST_BATCHES: usize = (BATCHES_USED - BATCHES) / 16;

static BASE: OnceLock<usize> = OnceLock::new();
static CONFIGURED: OnceLock<bool> = OnceLock::new();
static ADD_AS_WAS: AtomicUsize = AtomicUsize::new(0);
static ADD_BATCH_AS_WAS: AtomicUsize = AtomicUsize::new(0);

#[repr(align(64))]
struct Promised(AtomicUsize);
static RECORDS_PROMISED: Promised = Promised(AtomicUsize::new(0));
static BATCHES_PROMISED: Promised = Promised(AtomicUsize::new(0));

struct Places<'a> {
    of: &'a Promised,
    n: usize,
}

impl<'a> Places<'a> {
    fn hold(of: &'a Promised, most: usize, wanted: usize, used: impl Fn() -> usize) -> Option<Self> {
        let mut n = wanted;
        while n > 0 {
            let others = of.0.fetch_add(n, Ordering::SeqCst);
            let held = Self { of, n };
            let left = most.saturating_sub(used().saturating_add(others));
            if n <= left {
                return Some(held);
            }
            drop(held);
            n = left;
        }
        None
    }
}

impl Drop for Places<'_> {
    fn drop(&mut self) {
        self.of.0.fetch_sub(self.n, Ordering::SeqCst);
    }
}

fn records_used(base: usize, next: usize) -> usize {
    match next.checked_sub(base + RECORDS) {
        Some(bytes) if bytes % RECORD == 0 => bytes / RECORD,
        _ => MOST_RECORDS,
    }
}

fn hold_records(base: usize, wanted: usize) -> Option<Places<'static>> {
    Places::hold(&RECORDS_PROMISED, MOST_RECORDS, wanted, || {
        records_used(base, unsafe { AtomicUsize::from_ptr((base + NEXT) as *mut usize) }.load(Ordering::SeqCst))
    })
}

fn hold_batch(base: usize) -> Option<Places<'static>> {
    Places::hold(&BATCHES_PROMISED, MOST_BATCHES, 1, || {
        unsafe { AtomicU32::from_ptr((base + BATCHES_USED) as *mut u32) }.load(Ordering::SeqCst) as usize
    })
}

fn looks() -> Option<usize> {
    let on = CONFIGURED.get().copied().unwrap_or(false) != flip::on(flip::SEEN_LIST);
    BASE.get().copied().filter(|_| on)
}

fn left_out(records: usize) {
    static LEFT_OUT: AtomicU64 = AtomicU64::new(0);
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let all = LEFT_OUT.fetch_add(records as u64, Ordering::Relaxed) + records as u64;
    if (CALLS.fetch_add(1, Ordering::Relaxed) + 1).is_power_of_two() {
        tracing::warn!("seen list: full; {all} records left out of their frames so far, where the title writes past its end");
    }
}

extern "system" fn add(object: usize) -> usize {
    let title: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(ADD_AS_WAS.load(Ordering::Acquire)) };
    let Some(base) = looks() else { return title(object) };
    match hold_records(base, 1) {
        Some(_held) => title(object),
        None => {
            left_out(1);
            0
        }
    }
}

extern "system" fn add_batch(job: *const usize, batch: *mut u32) -> usize {
    let title: extern "system" fn(*const usize, *mut u32) -> usize =
        unsafe { std::mem::transmute(ADD_BATCH_AS_WAS.load(Ordering::Acquire)) };
    let Some(base) = looks() else { return title(job, batch) };
    let found = unsafe { *batch.add(1) };
    if found == 0 || unsafe { *((*job + SCAN_NEXT) as *const usize) } != base + NEXT {
        return title(job, batch);
    }
    let batch_place = hold_batch(base);
    let held = batch_place.as_ref().and_then(|_| hold_records(base, found as usize));
    let kept = held.as_ref().map_or(0, |h| h.n as u32);
    if kept < found {
        left_out((found - kept) as usize);
        unsafe { *batch.add(1) = kept };
    }
    title(job, batch)
}

pub fn install(hash: &str, base: usize) {
    let asked = leila_core::switch::on("LEILA_SEEN_LIST");
    if !asked && !flip::switches(flip::SEEN_LIST) {
        return;
    }
    if hash != crate::hooks::RETAIL_BUILD {
        tracing::warn!("LEILA_SEEN_LIST: not known for this build of the title, left off");
        return;
    }
    let _ = CONFIGURED.set(asked);
    let both: [(_, usize, &AtomicUsize); 2] =
        [(ADD, add as *const () as usize, &ADD_AS_WAS), (ADD_BATCH, add_batch as *const () as usize, &ADD_BATCH_AS_WAS)];
    let _ = BASE.set(base);
    for ((rva, entry), hook, as_was) in both {
        let put = unsafe {
            if std::slice::from_raw_parts((base + rva) as *const u8, entry.len()) != entry {
                Err("other code there".to_owned())
            } else {
                leila_loader::detour(base + rva, entry, &[], hook, as_was).map_err(|e| e.to_string())
            }
        };
        match put {
            Ok(_) => flip::SEEN_LIST_PLACED.store(true, Ordering::Relaxed),
            Err(e) => tracing::warn!("seen list: title+{rva:#x} left as it is ({e})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_places_make_the_titles_room() {
        assert_eq!((MOST_RECORDS, MOST_BATCHES), (47_500, 5_500));
        assert_eq!(((NEXT - RECORDS) % RECORD, (BATCHES_USED - BATCHES) % 16), (0, 0));
    }

    #[test]
    fn a_pointer_that_is_none_of_the_lists_is_full() {
        const BASE: usize = 0x7FF6_1234_0000;
        let first = BASE + RECORDS;
        assert_eq!([0, 32, 32 * 9].map(|b| records_used(BASE, first + b)), [0, 1, 9]);
        assert_eq!(records_used(BASE, BASE + NEXT), MOST_RECORDS);
        for next in [0, first - 32, first + 8, 0x2_1234_5678, usize::MAX] {
            assert!(records_used(BASE, next) >= MOST_RECORDS, "{next:#x}");
        }
    }

    #[test]
    fn a_call_holds_what_is_left() {
        let of = Promised(AtomicUsize::new(0));
        let n = |wanted, used: usize| Places::hold(&of, 100, wanted, || used).map(|h| h.n);
        assert_eq!([n(20, 80), n(20, 85), n(20, 100), n(1, 99), n(1, 400)], [Some(20), Some(15), None, Some(1), None]);
        let one = Places::hold(&of, 100, 30, || 60).unwrap();
        assert_eq!(n(30, 60), Some(10));
        drop(one);
        assert_eq!((n(30, 60), of.0.load(Ordering::Relaxed)), (Some(30), 0));
    }

    #[test]
    fn threads_together_never_pass_the_end() {
        const MOST: usize = 10_007;
        let of = Promised(AtomicUsize::new(0));
        let used = AtomicUsize::new(0);
        let past = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for t in 0..8 {
                let (of, used, past) = (&of, &used, &past);
                s.spawn(move || {
                    for i in 0..3_000 {
                        let Some(held) = Places::hold(of, MOST, 1 + (i * 7 + t) % 40, || used.load(Ordering::SeqCst)) else { continue };
                        if used.fetch_add(held.n, Ordering::SeqCst) + held.n > MOST {
                            past.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                });
            }
        });
        assert_eq!((past.load(Ordering::SeqCst), of.0.load(Ordering::SeqCst)), (0, 0));
        let left = MOST - used.load(Ordering::SeqCst);
        assert_eq!(Places::hold(&of, MOST, MOST, || MOST - left).map_or(0, |h| h.n), left);
    }
}
