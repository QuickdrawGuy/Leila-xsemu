use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{ID3D12Heap, ID3D12Resource};

use crate::hostmem::Pool;

pub(crate) const SLAB: u64 = 256 << 10;
pub(crate) const MOST: u64 = SLAB - STEP;
const STEP: u64 = 64 << 10;

#[derive(Debug, Default)]
struct Cutter {
    used: u64,
}

impl Cutter {
    fn cut(&mut self, size: u64) -> Option<u64> {
        if size > MOST {
            return None;
        }
        let size = size.max(1).next_multiple_of(STEP);
        let at = self.used;
        if at + size > SLAB {
            return None;
        }
        self.used = at + size;
        Some(at)
    }
}

fn packed(size: u64) -> bool {
    size <= MOST
}
const _: () = assert!(MOST % STEP == 0);

struct Filling {
    heap: ID3D12Heap,
    cutter: Cutter,
}

static FILLING: Mutex<Option<Filling>> = Mutex::new(None);

static FILLING_MAPPED: Mutex<Option<Filling>> = Mutex::new(None);

static PLACED: AtomicU64 = AtomicU64::new(0);
static HEAPS: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

static MAPPED_PLACED: AtomicU64 = AtomicU64::new(0);
static MAPPED_HEAPS: AtomicU64 = AtomicU64::new(0);
static MAPPED_REFUSED: AtomicU64 = AtomicU64::new(0);

fn place(size: u64) -> Option<(ID3D12Heap, u64)> {
    let mut filling = FILLING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = filling.as_mut()
        && let Some(offset) = f.cutter.cut(size)
    {
        return Some((f.heap.clone(), offset));
    }
    let heap = crate::host::host()?.buffer_heap(Pool::Copies, SLAB)?;
    crate::host::name(&heap, || "small host copies, a heap of them".to_owned());
    if HEAPS.fetch_add(1, Relaxed) == 0 {
        tracing::info!(
            slab = SLAB,
            most = MOST,
            "host copies: copies of up to {} KiB packed into heaps of {} KiB of the card's memory they share \
             (an AMD card with a budget under 10 GB on Windows, every AMD card with LEILA_PACK_COPIES_ALL_AMD=1, \
             or LEILA_PACK_COPIES=1)",
            MOST >> 10,
            SLAB >> 10
        );
    }
    let mut cutter = Cutter::default();
    let offset = cutter.cut(size)?;
    *filling = Some(Filling { heap: heap.clone(), cutter });
    Some((heap, offset))
}

pub(crate) fn buffer(size: u64, make: impl FnOnce(&ID3D12Heap, u64) -> Option<ID3D12Resource>) -> Option<ID3D12Resource> {
    if !packed(size) || !crate::cardmem::pack_copies() {
        return None;
    }
    let placed = place(size).and_then(|(heap, offset)| make(&heap, offset).filter(|buffer| hold(buffer, &heap)));
    match placed {
        Some(_) => PLACED.fetch_add(1, Relaxed),
        None => REFUSED.fetch_add(1, Relaxed),
    };
    placed
}

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn counts() -> [u64; 3] {
    [PLACED.load(Relaxed), HEAPS.load(Relaxed), REFUSED.load(Relaxed)]
}

fn place_mapped(size: u64) -> Option<(ID3D12Heap, u64)> {
    let mut filling = FILLING_MAPPED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = filling.as_mut()
        && let Some(offset) = f.cutter.cut(size)
    {
        return Some((f.heap.clone(), offset));
    }
    let heap = crate::host::host()?.mapped_buffer_heap(Pool::Copies, SLAB)?;
    crate::host::name(&heap, || "small host copies the CPU writes, a heap of them in card memory it maps".to_owned());
    MAPPED_HEAPS.fetch_add(1, Relaxed);
    let mut cutter = Cutter::default();
    let offset = cutter.cut(size)?;
    *filling = Some(Filling { heap: heap.clone(), cutter });
    Some((heap, offset))
}

pub(crate) fn mapped_buffer(
    size: u64,
    make: impl FnOnce(&ID3D12Heap, u64) -> Option<(ID3D12Resource, *mut u8)>,
) -> Option<(ID3D12Resource, *mut u8)> {
    if !packed(size) {
        return None;
    }
    let placed = place_mapped(size).and_then(|(heap, offset)| make(&heap, offset).filter(|(buffer, _)| hold(buffer, &heap)));
    match placed {
        Some(placed) => {
            MAPPED_PLACED.fetch_add(1, Relaxed);
            Some(placed)
        }
        None => {
            MAPPED_REFUSED.fetch_add(1, Relaxed);
            None
        }
    }
}

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn mapped_counts() -> [u64; 3] {
    [MAPPED_PLACED.load(Relaxed), MAPPED_HEAPS.load(Relaxed), MAPPED_REFUSED.load(Relaxed)]
}

fn hold(buffer: &ID3D12Resource, heap: &ID3D12Heap) -> bool {
    const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x3c7b1e52_9a40_4f0d_8b6e_2d5a91c0f7a3);
    match unsafe { buffer.SetPrivateDataInterface(&KEY, heap) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(error = %e, "host copies: a copy placed in a shared heap could not be made to hold it: made committed (said once)")
            });
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cutter, MOST, SLAB, packed};

    const K64: u64 = 64 << 10;

    #[test]
    fn four_copies_of_64_kib_fill_a_heap_and_a_fifth_needs_another() {
        let mut c = Cutter::default();
        assert_eq!(c.cut(K64), Some(0));
        assert_eq!(c.cut(K64), Some(K64));
        assert_eq!(c.cut(K64), Some(2 * K64));
        assert_eq!(c.cut(K64), Some(3 * K64));
        assert_eq!(c.cut(K64), None);
    }

    #[test]
    fn copies_are_placed_on_64_kib_and_never_past_the_heap() {
        let mut c = Cutter::default();
        assert_eq!(c.cut(1), Some(0));
        assert_eq!(c.cut(K64 + 1), Some(K64));
        assert_eq!(c.cut(K64), Some(3 * K64));
        assert_eq!(c.cut(1), None);

        let mut c = Cutter::default();
        assert_eq!(c.cut(3 * K64), Some(0));
        assert_eq!(c.cut(2 * K64), None, "no room left: a new heap");
        assert_eq!(c.cut(K64), Some(3 * K64), "what fits still goes in");
        assert_eq!(c.cut(K64), None);
    }

    #[test]
    fn only_copies_smaller_than_a_heap_are_packed() {
        assert!(packed(0));
        assert!(packed(K64));
        assert!(packed(MOST));
        assert!(!packed(MOST + 1));
        assert!(!packed(SLAB));
        assert!(!packed(16 << 20));
        assert_eq!(Cutter::default().cut(SLAB), None);
    }

    #[test]
    fn sizes_near_the_largest_u64_are_refused_without_overflow() {
        for size in [u64::MAX, u64::MAX - K64 + 2, u64::MAX - K64 + 1] {
            assert!(!packed(size), "{size:#x}");
            assert_eq!(Cutter::default().cut(size), None, "{size:#x}");
            let mut c = Cutter::default();
            assert_eq!(c.cut(K64), Some(0));
            assert_eq!(c.cut(size), None, "{size:#x}");
            assert_eq!(c.cut(K64), Some(K64), "a refused size leaves the heap as it was");
        }
    }
}
