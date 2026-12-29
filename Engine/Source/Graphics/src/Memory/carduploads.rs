use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{ID3D12Heap, ID3D12Resource};

const IN_WINDOW: [u64; 3] = [16 << 20, 12 << 20, 8 << 20];
const IN_HEAPS: [u64; 1] = [32 << 20];
const UNIT: u64 = 4 << 10;
const LEAST: u64 = 16 << 10;
const MOST: u64 = 4 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Off,
    Bar,
    Window,
}

fn asked_of(value: Option<&str>, on: impl FnOnce() -> bool) -> Asked {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("window") => Asked::Window,
        Some("bar") => Asked::Bar,
        _ if on() => Asked::Bar,
        _ => Asked::Off,
    }
}

fn asked() -> Asked {
    static ASKED: OnceLock<Asked> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let asked = asked_of(std::env::var("LEILA_CARD_UPLOADS").ok().as_deref(), || leila_core::switch::on("LEILA_CARD_UPLOADS"));
        tracing::info!(?asked, "textures' and taken buffers' bytes are written into card memory (LEILA_CARD_UPLOADS)");
        asked
    })
}

fn room() -> bool {
    asked() == Asked::Window || crate::host::whole_card_written()
}

pub(crate) fn configured() -> bool {
    asked() != Asked::Off && room()
}

pub(crate) fn wanted() -> bool {
    (asked() != Asked::Off || crate::flip::switches_more(crate::flip::CARD_UPLOADS)) && room()
}

pub(crate) fn in_window() -> bool {
    wanted() && !crate::host::host_if_initialized().is_some_and(|h| h.upload_heaps_supported())
}

fn on() -> bool {
    configured() != crate::flip::on_more(crate::flip::CARD_UPLOADS)
}

struct Pool {
    buffer: ID3D12Resource,
    _heap: ID3D12Heap,
    data: usize,
}

static POOL: OnceLock<Option<Pool>> = OnceLock::new();
static FREE: Mutex<BTreeMap<u32, u32>> = Mutex::new(BTreeMap::new());
static USED: AtomicBool = AtomicBool::new(false);

static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

#[derive(Debug)]
pub(crate) struct Lease {
    first: u32,
    units: u32,
}

impl Drop for Lease {
    fn drop(&mut self) {
        give(&mut FREE.lock().unwrap_or_else(|e| e.into_inner()), self.first, self.units);
    }
}

pub(crate) struct Place {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) data: *mut u8,
    pub(crate) lease: Lease,
}

fn take(free: &mut BTreeMap<u32, u32>, units: u32) -> Option<u32> {
    let (&first, &len) = free.iter().find(|&(_, &len)| len >= units)?;
    free.remove(&first);
    if len > units {
        free.insert(first + units, len - units);
    }
    Some(first)
}

fn give(free: &mut BTreeMap<u32, u32>, mut first: u32, mut units: u32) {
    if let Some((&a, &len)) = free.range(..first).next_back()
        && a + len == first
    {
        free.remove(&a);
        (first, units) = (a, units + len);
    }
    if let Some(len) = free.remove(&(first + units)) {
        units += len;
    }
    free.insert(first, units);
}

pub(crate) fn first_that_fits<T>(sizes: &[u64], mut ask: impl FnMut(u64) -> Result<T, Refused>) -> Option<(u64, T)> {
    for &bytes in sizes {
        match ask(bytes) {
            Ok(had) => return Some((bytes, had)),
            Err(Refused::Full) => {}
            Err(Refused::Never) => break,
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    Full,
    Never,
}

pub(crate) fn behind(buffer: ID3D12Resource, heap: ID3D12Heap, data: *mut u8, from: u64, to: u64) {
    if from < to {
        FREE.lock().unwrap_or_else(|e| e.into_inner()).insert((from / UNIT) as u32, ((to - from) / UNIT) as u32);
    }
    let _ = POOL.set(Some(Pool { buffer, _heap: heap, data: data as usize }));
}

pub(crate) fn none_left() {
    let _ = POOL.set(None);
}

pub(crate) fn open(host: &crate::host::Host) {
    if !wanted() {
        return;
    }
    POOL.get_or_init(|| {
        let sizes: &[u64] = match host.upload_heaps_supported() {
            true => &IN_HEAPS,
            false => &IN_WINDOW,
        };
        let (bytes, (buffer, heap, data)) = first_that_fits(sizes, |bytes| host.uploads_on_card(bytes))?;
        FREE.lock().unwrap_or_else(|e| e.into_inner()).insert(0, (bytes / UNIT) as u32);
        tracing::info!("card uploads (LEILA_CARD_UPLOADS): {} MiB of card memory the processor writes", bytes >> 20);
        Some(Pool { buffer, _heap: heap, data: data as usize })
    });
}

pub(crate) fn cut(len: u64) -> Option<Place> {
    if !(LEAST..=MOST).contains(&len) || !on() || crate::cardwindow::crowded() {
        return None;
    }
    let pool = POOL.get()?.as_ref()?;
    let units = len.div_ceil(UNIT) as u32;
    let first = take(&mut FREE.lock().unwrap_or_else(|e| e.into_inner()), units);
    let at = if first.is_some() { 0 } else { 2 };
    COUNTS[at].fetch_add(1, Relaxed);
    COUNTS[at + 1].fetch_add(len, Relaxed);
    let first = first?;
    USED.store(true, Relaxed);
    let offset = u64::from(first) * UNIT;
    let data = unsafe { (pool.data as *mut u8).add(offset as usize) };
    Some(Place { buffer: pool.buffer.clone(), offset, data, lease: Lease { first, units } })
}

pub(crate) fn flip_idle(more: u64) -> Option<&'static str> {
    (more & crate::flip::CARD_UPLOADS != 0 && !USED.load(Relaxed))
        .then_some("nothing was written into card memory (no such memory, or nothing to upload)")
}

pub(crate) fn line(frames: f64) {
    if !matches!(POOL.get(), Some(Some(_))) {
        return;
    }
    let per = |i: usize| COUNTS[i].swap(0, Relaxed) as f64 / frames.max(1.0);
    let [n, bytes, no, no_bytes] = std::array::from_fn(per);
    tracing::info!(
        "traffic, card uploads (LEILA_CARD_UPLOADS), a frame: {n:.1} of {:.2} MB written into the card's memory, {no:.1} of \
         {:.2} MB with no room there",
        bytes / 1e6,
        no_bytes / 1e6,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_are_apart_and_join_again_in_any_order() {
        let mut free = BTreeMap::from([(0, 100)]);
        let [a, b, c] = [30, 50, 20].map(|n| take(&mut free, n).unwrap());
        assert_eq!([a, b, c], [0, 30, 80]);
        assert!(free.is_empty() && take(&mut free, 1).is_none());
        give(&mut free, a, 30);
        give(&mut free, c, 20);
        assert_eq!(free, BTreeMap::from([(0, 30), (80, 20)]));
        assert_eq!(take(&mut free, 31), None);
        give(&mut free, b, 50);
        assert_eq!(free, BTreeMap::from([(0, 100)]));
    }

    #[test]
    fn only_a_word_of_its_own_forces_a_small_window() {
        let words = [None, Some("0"), Some("1"), Some(" BAR "), Some("Window")];
        assert_eq!(words.map(|v| asked_of(v, || v == Some("1"))), [Asked::Off, Asked::Off, Asked::Bar, Asked::Bar, Asked::Window]);
    }

    #[test]
    fn a_small_window_is_left_alone() {
        crate::host::alone_in_process::alone(module_path!(), "a_small_window_is_left_alone", &[("LEILA_CARD_UPLOADS", "1")], || {
            assert!(!configured() && !wanted() && !in_window());
        });
    }

    #[test]
    fn a_smaller_pool_is_tried_where_a_larger_does_not_fit() {
        let mut asked = Vec::new();
        let mut ask = |most: u64, why| {
            asked.clear();
            let had = first_that_fits(&IN_WINDOW, |b| {
                asked.push(b >> 20);
                (b <= most).then_some(()).ok_or(why)
            });
            (had.map(|h| h.0 >> 20), asked.clone())
        };
        assert_eq!(ask(16 << 20, Refused::Full), (Some(16), vec![16]));
        assert_eq!(ask(9 << 20, Refused::Full), (Some(8), vec![16, 12, 8]));
        assert_eq!(ask(0, Refused::Full), (None, vec![16, 12, 8]));
        assert_eq!(ask(0, Refused::Never), (None, vec![16]));
    }

    #[test]
    #[ignore = "needs an NVIDIA card without a large BAR"]
    fn the_pool_fits_beside_the_titles_heaps() {
        let on = [("LEILA_CARD_UPLOADS", "window"), ("LEILA_HEAP_COALESCE", "1")];
        crate::host::alone_in_process::alone(module_path!(), "the_pool_fits_beside_the_titles_heaps", &on, on_the_card);
    }

    fn on_the_card() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::core::Interface;
        const GRAPHICS_HEAP: u64 = 0xae0_0000;
        let host = crate::host::host().expect("a D3D12 device");
        let views = crate::descriptor::host::HostHeap::new(false, 1_245_184).expect("the view heap");
        let fed = crate::shadow::Shadow::test_fed(1 << 40, GRAPHICS_HEAP).expect("the graphics heap");
        assert!(fed.fed_in_window(), "the graphics heap is not in the window");
        let whole = FREE.lock().unwrap().clone();
        let bytes = whole.values().map(|&n| u64::from(n) * UNIT).sum::<u64>();
        println!("a pool of {} MiB beside the tables", bytes >> 20);
        assert!(bytes > 0, "no pool");
        assert_eq!(whole.keys().next(), Some(&((8 << 20) / UNIT as u32)), "the tables are not below the pool");
        const TABLE: u64 = leila_shader::emit::SLOT_STRIDES_COUNT as u64 * 4;
        let back = host.read_back_buffer(crate::hostmem::Pool::Upload, bytes.max(TABLE)).expect("a buffer to read");
        unsafe {
            let kind = D3D12_COMMAND_LIST_TYPE_COPY;
            let queue: ID3D12CommandQueue =
                host.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() }).unwrap();
            let alloc: ID3D12CommandAllocator = host.device.CreateCommandAllocator(kind).unwrap();
            let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, kind, &alloc, None).unwrap();
            list.Close().unwrap();
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            for (turn, value) in [(41u64, 0x1234u32), (42, 0x77)] {
                for (which, table) in [views.strides_buffer(), views.shifts_buffer()].into_iter().enumerate() {
                    let last = views.test_store(which, value);
                    alloc.Reset().unwrap();
                    list.Reset(&alloc, None).unwrap();
                    list.CopyBufferRegion(&back, 0, table.expect("a table"), 0, TABLE);
                    list.Close().unwrap();
                    queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                    let at = turn * 2 + which as u64 - 81;
                    queue.Signal(&fence, at).unwrap();
                    while fence.GetCompletedValue() < at {
                        std::thread::yield_now();
                    }
                    let mut data = std::ptr::null_mut();
                    back.Map(0, None, Some(&mut data)).unwrap();
                    let read = std::slice::from_raw_parts(data as *const u32, (TABLE / 4) as usize);
                    for (slot, &had) in read.iter().enumerate() {
                        let want = if [0, 777, last as usize].contains(&slot) { value + which as u32 } else { 0 };
                        assert_eq!(had, want, "table {which}, slot {slot}");
                    }
                    back.Unmap(0, None);
                }
                while let Some(place) = cut(LEAST) {
                    std::ptr::write_bytes(place.data, 0xff, LEAST as usize);
                    std::mem::forget(place.lease);
                }
                *FREE.lock().unwrap() = whole.clone();
            }
            for turn in 5..=44u64 {
                alloc.Reset().unwrap();
                list.Reset(&alloc, None).unwrap();
                let (mut at, mut held) = (0, Vec::new());
                while let Some(place) = cut(LEAST + (turn * 7 + held.len() as u64 * 13) % 40 * 40_000) {
                    let len = u64::from(place.lease.units) * UNIT;
                    let value = (turn as u8).wrapping_mul(31) ^ held.len() as u8;
                    std::ptr::write_bytes(place.data, value, len as usize);
                    list.CopyBufferRegion(&back, at, &place.buffer, place.offset, len);
                    held.push((at, len, value, place.lease));
                    at += len;
                }
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                queue.Signal(&fence, turn).unwrap();
                while fence.GetCompletedValue() < turn {
                    std::thread::yield_now();
                }
                assert!(at > bytes / 2, "turn {turn}: {at} bytes of {bytes}");
                let mut data = std::ptr::null_mut();
                back.Map(0, None, Some(&mut data)).unwrap();
                let read = std::slice::from_raw_parts(data as *const u8, bytes as usize);
                for (at, len, value, _) in &held {
                    assert!(read[*at as usize..(at + len) as usize].iter().all(|b| b == value), "turn {turn} at {at}");
                }
                back.Unmap(0, None);
            }
        }
        assert_eq!(*FREE.lock().unwrap(), whole);
    }

    #[test]
    fn nothing_is_taken_without_a_pool() {
        assert!(!wanted());
        assert!(cut(1 << 20).is_none());
        assert!(flip_idle(crate::flip::CARD_UPLOADS).is_some() && flip_idle(0).is_none());
    }
}
