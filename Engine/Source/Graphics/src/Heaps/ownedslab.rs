use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, ID3D12Heap,
};

const HEAP: u64 = 16 << 20;
const LARGEST: u64 = 1 << 20;
const ALIGN: u64 = 1 << 16;
const SLACK: u64 = 64 << 20;

#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
    reserved: AtomicU64,
}

static DEFAULT_COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
    reserved: AtomicU64::new(0),
};

static SHARED_COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
    reserved: AtomicU64::new(0),
};

struct Reservation(&'static Counts);

impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.reserved.fetch_sub(HEAP, Relaxed);
    }
}

#[inline]
fn slab_reserve() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::opt_in(&ON, "LEILA_SLAB_RESERVE", "bound concurrent owned-copy heap creation")
}

struct Book {
    counts: &'static Counts,
}

impl Drop for Book {
    fn drop(&mut self) {
        self.counts.kept.fetch_sub(HEAP, Relaxed);
    }
}

pub(crate) struct Placed {
    book: Arc<Book>,
    bytes: u64,
}

impl Drop for Placed {
    fn drop(&mut self) {
        self.book.counts.live.fetch_sub(self.bytes, Relaxed);
    }
}

fn fit(next: u64, size: u64) -> Option<(u64, u64)> {
    let at = next.checked_next_multiple_of(ALIGN)?;
    let end = at.checked_add(size.checked_next_multiple_of(ALIGN)?)?;
    (end <= HEAP).then_some((at, end))
}

fn may_grow(live: u64, kept: u64, size: u64) -> bool {
    kept.saturating_add(HEAP)
        <= live
            .saturating_add(size)
            .saturating_mul(2)
            .saturating_add(SLACK)
}

struct Now<H> {
    heap: H,
    next: u64,
    book: Arc<Book>,
}

struct Slabs<H> {
    counts: &'static Counts,
    now: Option<Now<H>>,
}

impl<H: Clone> Slabs<H> {
    fn take_empty_now(&mut self) -> Option<H> {
        let empty = self.now.as_ref().is_some_and(|n| Arc::strong_count(&n.book) == 1);
        if empty {
            let Now { heap, book, .. } = self.now.take().unwrap();
            drop(book);
            Some(heap)
        } else {
            None
        }
    }

    fn try_fit(&mut self, bytes: u64) -> Option<(H, u64, Placed)> {
        let counts = self.counts;
        let n = self.now.as_mut()?;
        let (at, end) = fit(n.next, bytes)?;
        n.next = end;
        counts.live.fetch_add(bytes, Relaxed);
        let placed = Placed {
            book: n.book.clone(),
            bytes,
        };
        Some((n.heap.clone(), at, placed))
    }

    #[cfg(test)]
    fn try_place_or_need_heap(&mut self, bytes: u64) -> (Result<Option<(H, u64, Placed)>, ()>, Option<H>) {
        let counts = self.counts;
        if let Some(hit) = self.try_fit(bytes) {
            return (Ok(Some(hit)), None);
        }
        let retired_empty = self.take_empty_now();
        if !may_grow(counts.live.load(Relaxed), counts.kept.load(Relaxed), bytes) {
            return (Ok(None), retired_empty);
        }
        (Err(()), retired_empty)
    }

    fn install_after_make(
        &mut self,
        bytes: u64,
        heap: Option<H>,
    ) -> (Option<(H, u64, Placed)>, Option<H>, Option<Now<H>>, Option<H>) {
        let counts = self.counts;
        if let Some(hit) = self.try_fit(bytes) {
            return (Some(hit), heap, None, None);
        }
        let retired_empty = self.take_empty_now();
        if !may_grow(counts.live.load(Relaxed), counts.kept.load(Relaxed), bytes) {
            return (None, heap, None, retired_empty);
        }
        let Some(heap) = heap else {
            return (None, None, None, retired_empty);
        };
        let Some((at, end)) = fit(0, bytes) else {
            return (None, Some(heap), None, retired_empty);
        };
        let old_now = self.now.take();
        counts.kept.fetch_add(HEAP, Relaxed);
        let book = Arc::new(Book { counts });
        counts.live.fetch_add(bytes, Relaxed);
        let placed = Placed {
            book: book.clone(),
            bytes,
        };
        self.now = Some(Now {
            heap: heap.clone(),
            next: end,
            book,
        });
        (Some((heap, at, placed)), None, old_now, retired_empty)
    }

    #[cfg(test)]
    fn install_and_place(
        &mut self,
        bytes: u64,
        heap: H,
    ) -> (Option<(H, u64, Placed)>, Option<H>, Option<Now<H>>, Option<H>) {
        self.install_after_make(bytes, Some(heap))
    }

    #[cfg(test)]
    fn place(&mut self, size: u64, make: impl FnOnce() -> Option<H>) -> Option<(H, u64, Placed)> {
        if size == 0 || size > LARGEST {
            return None;
        }
        let bytes = size.next_multiple_of(ALIGN);
        match self.try_place_or_need_heap(bytes).0 {
            Ok(hit) => hit,
            Err(()) => {
                let heap = make()?;
                self.install_and_place(bytes, heap).0
            }
        }
    }
}

fn place_unlocked<H: Clone>(
    slabs: &Mutex<Slabs<H>>,
    size: u64,
    make: impl FnOnce() -> Option<H>,
) -> Option<(H, u64, Placed)> {
    place_in(slabs, size, make, slab_reserve())
}

fn place_in<H: Clone>(
    slabs: &Mutex<Slabs<H>>,
    size: u64,
    make: impl FnOnce() -> Option<H>,
    reserve: bool,
) -> Option<(H, u64, Placed)> {
    if size == 0 || size > LARGEST {
        return None;
    }
    let bytes = size.next_multiple_of(ALIGN);
    let mut retired: Vec<H> = Vec::new();
    let reservation = {
        let mut guard = slabs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = guard.try_fit(bytes) {
            return Some(hit);
        }
        if let Some(heap) = guard.take_empty_now() {
            retired.push(heap);
        }
        let counts = guard.counts;
        let pressure = if reserve {
            counts.kept.load(Relaxed).saturating_add(counts.reserved.load(Relaxed))
        } else {
            counts.kept.load(Relaxed)
        };
        if !may_grow(counts.live.load(Relaxed), pressure, bytes) {
            return None;
        }
        if reserve {
            counts.reserved.fetch_add(HEAP, Relaxed);
            Some(Reservation(counts))
        } else {
            None
        }
    };
    let heap = make();
    let (res, unused, old_now, retired_empty) = {
        let mut guard = slabs.lock().unwrap_or_else(|e| e.into_inner());
        drop(reservation);
        guard.install_after_make(bytes, heap)
    };
    drop(unused);
    drop(old_now);
    drop(retired_empty);
    drop(retired);
    res
}

static DEFAULT_SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &DEFAULT_COUNTS,
    now: None,
});

static SHARED_SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &SHARED_COUNTS,
    now: None,
});

pub(crate) fn place(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    place_unlocked(&DEFAULT_SLABS, size, make_default)
}

pub(crate) fn place_shared(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    place_unlocked(&SHARED_SLABS, size, make_shared)
}

fn make_default() -> Option<ID3D12Heap> {
    make_heap(
        D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        },
        crate::residency::Priority::Elevated,
        &DEFAULT_COUNTS,
        &DEFAULT_SAID,
        "host copies of memory the GPU owns",
    )
}

fn make_shared() -> Option<ID3D12Heap> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0,
    };
    make_heap(
        D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        },
        crate::residency::Priority::Low,
        &SHARED_COUNTS,
        &SHARED_SAID,
        "host copies of mirrored buffers (shared)",
    )
}

static DEFAULT_SAID: std::sync::Once = std::sync::Once::new();
static SHARED_SAID: std::sync::Once = std::sync::Once::new();

fn make_heap(
    properties: D3D12_HEAP_PROPERTIES,
    priority: crate::residency::Priority,
    counts: &Counts,
    said: &'static std::sync::Once,
    label: &'static str,
) -> Option<ID3D12Heap> {
    let host = crate::host::host()?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: HEAP,
        Properties: properties,
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        said.call_once(|| {
            tracing::warn!(error = ?made.err(), "host copies: no heap to place them in ({label}): each is made on its own (said once)")
        });
        return None;
    };
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    crate::residency::set_heap(&host.device, &heap, priority);
    crate::host::name(&heap, || label.to_owned());
    tracing::debug!(
        live_mb = counts.live.load(Relaxed) >> 20,
        kept_mb = (counts.kept.load(Relaxed) + HEAP) >> 20,
        "host copies: a heap made ({label})"
    );
    Some(heap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    #[test]
    fn copies_are_placed_one_after_another_on_64_kib() {
        assert_eq!(fit(0, 1), Some((0, ALIGN)));
        assert_eq!(fit(ALIGN, 3 * ALIGN), Some((ALIGN, 4 * ALIGN)));
        assert_eq!(fit(ALIGN + 1, ALIGN), Some((2 * ALIGN, 3 * ALIGN)));
    }

    #[test]
    fn a_copy_that_does_not_fit_asks_for_a_new_heap() {
        assert_eq!(fit(HEAP - ALIGN, ALIGN), Some((HEAP - ALIGN, HEAP)));
        assert_eq!(fit(HEAP - ALIGN, ALIGN + 1), None);
        assert_eq!(fit(HEAP, 1), None);
        assert_eq!(fit(u64::MAX - 1, ALIGN), None);
    }

    #[test]
    fn the_largest_copy_fits_a_fresh_heap_many_times() {
        const { assert!(LARGEST <= HEAP / 16) };
        assert_eq!(fit(0, LARGEST), Some((0, LARGEST)));
    }

    #[test]
    fn copies_and_heaps_are_counted_until_let_go() {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let a = slabs.place(1, || Some(1)).unwrap();
        let b = slabs.place(ALIGN + 1, || unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert_eq!(
            (c.live.load(Relaxed), c.kept.load(Relaxed)),
            (3 * ALIGN, HEAP)
        );
        assert!(slabs.place(LARGEST + 1, || unreachable!()).is_none());
        drop((a, b));
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), HEAP);
        slabs.now = None;
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    fn churn(life: impl Fn(u32) -> Option<u32>) -> (u32, u32, u64, u64) {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let mut alive: std::collections::BTreeMap<u32, Vec<Placed>> = Default::default();
        let mut forever = Vec::new();
        let (mut placed, mut committed, mut most) = (0, 0, 0);
        for n in 0..200_000u32 {
            alive.remove(&n);
            match slabs.place(ALIGN, || Some(n)) {
                Some((_, _, p)) => {
                    placed += 1;
                    match life(n) {
                        Some(l) => alive.entry(n + l.max(1)).or_default().push(p),
                        None => forever.push(p),
                    }
                }
                None => committed += 1,
            }
            let (live, kept) = (c.live.load(Relaxed), c.kept.load(Relaxed));
            most = most.max(live);
            assert!(
                kept <= 2 * most + SLACK + HEAP,
                "kept {kept} most alive {most} at {n}"
            );
        }
        (
            placed,
            committed,
            c.live.load(Relaxed),
            c.kept.load(Relaxed),
        )
    }

    #[test]
    fn short_lived_copies_are_all_placed() {
        let (placed, committed, _, kept) = churn(|n| Some(200 + n % 300));
        assert_eq!((placed, committed), (200_000, 0));
        assert!(kept <= 3 * HEAP, "kept {kept}");
    }

    #[test]
    fn staggered_lifetimes_stay_within_the_bound() {
        let (placed, committed, _, _) = churn(|n| Some(n.wrapping_mul(2_654_435_761) % 100_000));
        assert_eq!(placed + committed, 200_000);
    }

    #[test]
    fn copies_kept_for_good_fall_back_to_their_own_buffers() {
        let (placed, committed, _, _) = churn(|n| (n % 7 != 0).then_some(300));
        assert!(
            placed > 0 && committed > 0,
            "placed {placed} committed {committed}"
        );
    }

    #[test]
    fn concurrent_misses_near_the_budget_create_at_most_one_heap() {
        const THREADS: usize = 5;
        let c = counts();
        c.kept.store(3 * HEAP, Relaxed);
        let slabs = Arc::new(Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
        }));
        let creators = Arc::new(AtomicU64::new(0));
        let peak = Arc::new(AtomicU64::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(THREADS));
        let mut handles = Vec::with_capacity(THREADS);

        for id in 0..THREADS {
            let slabs = Arc::clone(&slabs);
            let creators = Arc::clone(&creators);
            let peak = Arc::clone(&peak);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                place_in(&slabs, ALIGN, || {
                    creators.fetch_add(1, Relaxed);
                    let in_flight = c.kept.load(Relaxed) + c.reserved.load(Relaxed);
                    peak.fetch_max(in_flight, Relaxed);
                    Some(id as u32 + 1)
                }, true)
            }));
        }
        let results: Vec<Option<(u32, u64, Placed)>> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();

        assert!(creators.load(Relaxed) <= 1, "creators {}", creators.load(Relaxed));
        assert!(peak.load(Relaxed) <= 4 * HEAP, "peak {}", peak.load(Relaxed));
        let placed = results.iter().filter(|r| r.is_some()).count();
        assert!(placed >= 1, "the creating miss is placed");
        assert_eq!(c.reserved.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 4 * HEAP);
        assert_eq!(c.live.load(Relaxed), placed as u64 * ALIGN);

        drop(results);
        let old = slabs.lock().unwrap().now.take();
        drop(old);
    }

    #[test]
    fn a_panicking_heap_factory_releases_its_reservation() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = place_in(&slabs, ALIGN, || -> Option<u32> { panic!("simulated heap creation panic") }, true);
        }));
        assert!(result.is_err());
        assert_eq!(c.reserved.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
        assert_eq!(c.live.load(Relaxed), 0);
    }

    #[test]
    fn failed_creation_can_still_use_a_concurrent_placement() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
        });
        let second = place_in(
            &slabs,
            ALIGN,
            || {
                let first = place_in(&slabs, ALIGN, || Some(7), true).expect("other heap");
                assert_eq!((first.0, first.1), (7, 0));
                None
            },
            true,
        )
        .expect("reuse the installed heap");
        assert_eq!((second.0, second.1), (7, ALIGN));
        assert_eq!(c.kept.load(Relaxed), HEAP);
        assert_eq!(c.live.load(Relaxed), ALIGN);
        assert_eq!(c.reserved.load(Relaxed), 0);
    }

    #[test]
    fn concurrent_unlocked_create_reuses_winning_heap_and_keeps_now_when_capped() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
        });

        let mut g = slabs.lock().unwrap();
        assert!(g.try_place_or_need_heap(ALIGN).0.is_err());
        drop(g);

        let h1 = 101u32;
        let h2 = 202u32;
        let mut g = slabs.lock().unwrap();
        let (first, unused1, _, _) = g.install_and_place(ALIGN, h1);
        let first = first.unwrap();
        assert_eq!((first.0, first.1), (101, 0));
        assert!(unused1.is_none());

        let (second, unused2, _, _) = g.install_and_place(ALIGN, h2);
        let second = second.unwrap();
        assert_eq!((second.0, second.1), (101, ALIGN));
        assert_eq!(unused2, Some(202));
        assert_eq!(c.kept.load(Relaxed), HEAP);

        let book3 = Arc::new(Book { counts: c });
        let _live_pin = book3.clone();
        let mut g2_slabs = Slabs::<u32> {
            counts: c,
            now: Some(Now {
                heap: 303,
                next: HEAP,
                book: book3,
            }),
        };
        c.kept.store(2 * c.live.load(Relaxed) + SLACK, Relaxed);
        assert!(matches!(g2_slabs.try_place_or_need_heap(ALIGN), (Ok(None), None)));
        assert_eq!(g2_slabs.now.as_ref().unwrap().heap, 303);

        let (capped, unused3, old3, empty3) = g2_slabs.install_and_place(ALIGN, 404);
        assert!(capped.is_none());
        assert_eq!(unused3, Some(404));
        assert!(old3.is_none());
        assert!(empty3.is_none());
        assert_eq!(g2_slabs.now.as_ref().unwrap().heap, 303);
    }

    #[test]
    fn default_and_shared_pools_keep_independent_counts() {
        let default_before = (
            DEFAULT_COUNTS.live.load(Relaxed),
            DEFAULT_COUNTS.kept.load(Relaxed),
        );
        let shared_before = (
            SHARED_COUNTS.live.load(Relaxed),
            SHARED_COUNTS.kept.load(Relaxed),
        );
        let shared_slabs = Mutex::new(Slabs::<u32> {
            counts: &SHARED_COUNTS,
            now: None,
        });
        let got = place_unlocked(&shared_slabs, ALIGN, || Some(77)).unwrap();
        assert_eq!(got.0, 77);
        assert_eq!(
            (
                DEFAULT_COUNTS.live.load(Relaxed),
                DEFAULT_COUNTS.kept.load(Relaxed),
            ),
            default_before
        );
        assert_eq!(SHARED_COUNTS.live.load(Relaxed), shared_before.0 + ALIGN);
        assert_eq!(SHARED_COUNTS.kept.load(Relaxed), shared_before.1 + HEAP);
        drop(got);
        drop(shared_slabs);
        assert_eq!(SHARED_COUNTS.live.load(Relaxed), shared_before.0);
        assert_eq!(SHARED_COUNTS.kept.load(Relaxed), shared_before.1);
    }

    fn warnings_or_worse(queue: &windows::Win32::Graphics::Direct3D12::ID3D12InfoQueue) -> Vec<String> {
        use windows::Win32::Graphics::Direct3D12::{D3D12_MESSAGE, D3D12_MESSAGE_SEVERITY_WARNING};
        let mut said = Vec::new();
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut size = 0;
                if queue.GetMessage(i, None, &mut size).is_err() || size == 0 {
                    continue;
                }
                let mut buffer = vec![0u64; size.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(message), &mut size).is_ok() {
                    let m = &*message;
                    if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                        let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                        said.push(format!("{}: {}", m.Severity.0, String::from_utf8_lossy(text).trim_end_matches('\0')));
                    }
                }
            }
            queue.ClearStoredMessages();
        }
        said
    }

    #[test]
    #[ignore = "requires D3D12 with the debug layer (Graphics Tools); run alone"]
    fn placed_copies_of_both_pools_draw_no_debug_layer_message() {
        use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
        use windows::core::Interface;
        unsafe { std::env::set_var("LEILA_D3D12_DEBUG", "1") };
        let host = crate::host::host().expect("a D3D12 host");
        let queue: windows::Win32::Graphics::Direct3D12::ID3D12InfoQueue =
            host.device.cast().expect("the debug layer's messages");
        let _ = warnings_or_worse(&queue);
        let sizes = [ALIGN, 300 << 10, LARGEST, 5 << 10, 700 << 10];
        let (mut default_heaps, mut shared_heaps) = (Vec::new(), Vec::new());
        let mut copies: Vec<(ID3D12Resource, Placed)> = Vec::new();
        for i in 0..48 {
            let size = sizes[i % sizes.len()];
            let (heap, offset, placed) = place(size).expect("a default heap");
            let buffer = host.uav_buffer_from(&heap, offset, size).expect("a placed buffer");
            assert!(crate::poolheap::hold(&buffer, &heap));
            if !default_heaps.iter().any(|h: &ID3D12Heap| h.as_raw() == heap.as_raw()) {
                default_heaps.push(heap.clone());
            }
            copies.push((buffer, placed));

            let (heap, offset, placed) = place_shared(size).expect("a shared heap");
            let (buffer, data) = host.shared_buffer_from(&heap, offset, size).expect("a placed mapped buffer");
            assert!(crate::poolheap::hold(&buffer, &heap));
            unsafe {
                assert_eq!(*data, 0, "a fresh range starts zeroed");
                std::ptr::write_bytes(data, i as u8 + 1, size as usize);
                assert_eq!(*data.add(size as usize - 1), i as u8 + 1);
            }
            if !shared_heaps.iter().any(|h: &ID3D12Heap| h.as_raw() == heap.as_raw()) {
                shared_heaps.push(heap.clone());
            }
            copies.push((buffer, placed));
        }
        assert!(default_heaps.len() > 1, "the copies did not pass one default heap");
        assert!(shared_heaps.len() > 1, "the copies did not pass one shared heap");
        drop(default_heaps);
        drop(shared_heaps);
        assert_eq!(warnings_or_worse(&queue), Vec::<String>::new(), "placing");
        let mut rest = Vec::new();
        for (i, copy) in copies.into_iter().enumerate() {
            if i % 3 == 0 {
                drop(copy);
            } else {
                rest.push(copy);
            }
        }
        while let Some(copy) = rest.pop() {
            drop(copy);
        }
        assert_eq!(warnings_or_worse(&queue), Vec::<String>::new(), "letting go");
        let (heap_a, off_a, placed_a) = place_shared(ALIGN).expect("mirrored A");
        let (buf_a, ptr_a) = host.shared_buffer_from(&heap_a, off_a, ALIGN).expect("mapped A");
        assert!(crate::poolheap::hold(&buf_a, &heap_a));
        let slice_a = unsafe { std::slice::from_raw_parts_mut(ptr_a, ALIGN as usize) };
        assert!(slice_a.iter().all(|&b| b == 0), "mirrored A must start zeroed");
        slice_a.fill(0xA5);

        let (heap_b, off_b, placed_b) = place_shared(ALIGN).expect("mirrored B");
        let (buf_b, ptr_b) = host.shared_buffer_from(&heap_b, off_b, ALIGN).expect("mapped B");
        assert!(crate::poolheap::hold(&buf_b, &heap_b));
        if heap_a.as_raw() == heap_b.as_raw() {
            assert_ne!(off_a, off_b, "concurrent mirrored buffers must not share an offset");
        }
        let slice_b = unsafe { std::slice::from_raw_parts_mut(ptr_b, ALIGN as usize) };
        assert!(slice_b.iter().all(|&b| b == 0), "mirrored B must start zeroed");
        slice_b.fill(0x5A);
        assert!(slice_a.iter().all(|&b| b == 0xA5), "writing B must not affect A");

        drop((buf_a, placed_a, heap_a));
        assert!(slice_b.iter().all(|&b| b == 0x5A), "retiring A must not affect B");

        let (heap_c, off_c, placed_c) = place_shared(ALIGN).expect("mirrored C");
        let (buf_c, ptr_c) = host.shared_buffer_from(&heap_c, off_c, ALIGN).expect("mapped C");
        assert!(crate::poolheap::hold(&buf_c, &heap_c));
        if heap_b.as_raw() == heap_c.as_raw() {
            assert_ne!(off_b, off_c, "post-retire mirrored C must not share B's offset");
        }
        let slice_c = unsafe { std::slice::from_raw_parts_mut(ptr_c, ALIGN as usize) };
        assert!(slice_c.iter().all(|&b| b == 0), "mirrored C must start zeroed");
        slice_c.fill(0x3C);
        assert!(slice_b.iter().all(|&b| b == 0x5A), "writing C must not affect B");
        assert!(slice_c.iter().all(|&b| b == 0x3C));

        drop((buf_b, placed_b, heap_b));
        drop((buf_c, placed_c, heap_c));
        assert_eq!(warnings_or_worse(&queue), Vec::<String>::new(), "mirrored lifecycle");
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
        let (heap, offset, _placed) = place(ALIGN).expect("a default heap");
        assert!(host.uav_buffer_from(&heap, offset + 256, ALIGN).is_none());
        assert!(!warnings_or_worse(&queue).is_empty(), "the debug layer is not on: the test told nothing");
    }

    #[test]
    fn empty_full_now_heap_is_retired_before_may_grow_check() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
        });
        let next_id = AtomicU64::new(1);
        let make = || Some(next_id.fetch_add(1, Relaxed) as u32);

        let mut pinned = Vec::new();
        for _ in 0..3 {
            let keep = place_unlocked(&slabs, ALIGN, make).unwrap();
            pinned.push(keep);
            drop(place_unlocked(&slabs, LARGEST - ALIGN, make).unwrap());
            for _ in 0..((HEAP / LARGEST) - 1) {
                drop(place_unlocked(&slabs, LARGEST, make).unwrap());
            }
        }
        assert_eq!(c.kept.load(Relaxed), 3 * HEAP);
        assert_eq!(c.live.load(Relaxed), 3 * ALIGN);

        for _ in 0..(HEAP / LARGEST) {
            drop(place_unlocked(&slabs, LARGEST, make).unwrap());
        }
        assert_eq!(c.kept.load(Relaxed), 4 * HEAP);
        assert_eq!(c.live.load(Relaxed), 3 * ALIGN);

        let fifth = place_unlocked(&slabs, LARGEST, make).expect("empty full now heap should be retired before may_grow");
        assert_eq!(fifth.0, 5);
        assert_eq!(fifth.1, 0);
        assert_eq!(c.kept.load(Relaxed), 4 * HEAP);
        assert_eq!(c.live.load(Relaxed), 3 * ALIGN + LARGEST);
        drop(fifth);
        drop(pinned);
        drop(slabs);
        assert_eq!(c.kept.load(Relaxed), 0);
        assert_eq!(c.live.load(Relaxed), 0);
    }
}
