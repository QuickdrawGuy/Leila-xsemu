use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::atomic::Ordering::Relaxed;

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

unsafe extern "C" {
    fn leila_d3d12ma_create(
        device: *mut c_void,
        adapter: *mut c_void,
        block: u64,
        split: i32,
        want_tight: i32,
        heaps: *mut *mut c_void,
    ) -> HRESULT;
    fn leila_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        state: i32,
        grow: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
    ) -> HRESULT;
    fn leila_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn leila_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64, spare: *mut u64);
    fn leila_d3d12ma_tight_alignment(heaps: *mut c_void) -> i32;
    fn leila_d3d12ma_spares(heaps: *mut c_void, count: u64);
    fn leila_d3d12ma_release_aged(heaps: *mut c_void, min_age_ms: u64);
    fn leila_d3d12ma_heap_of(texture: *mut c_void) -> *mut c_void;
    fn leila_d3d12ma_emptiest(heaps: *mut c_void, floor: u64, used: *mut u64, size: *mut u64, elsewhere: *mut u64) -> *mut c_void;
    fn leila_d3d12ma_drain(heaps: *mut c_void, heap: *mut c_void) -> i32;
    fn leila_d3d12ma_used(heaps: *mut c_void, heap: *mut c_void) -> u64;
    #[cfg(test)]
    fn leila_d3d12ma_destroy(heaps: *mut c_void);
}

fn tight_alignment_asked(value: Option<&str>) -> bool {
    let said = value.unwrap_or("").trim().to_ascii_lowercase();
    matches!(said.as_str(), "1" | "on" | "true" | "yes")
}

pub(crate) const BLOCK: u64 = 64 << 20;
const BLOCK_LOW_VRAM: u64 = 32 << 20;
const LOW_VRAM_BUDGET: u64 = 8 << 30;
const SMALL_DEDICATED: u64 = 10 << 30;

static BLOCK_BYTES: AtomicU64 = AtomicU64::new(BLOCK);

const fn block_size_for(physical: u64, low_vram_alloc: bool) -> u64 {
    if low_vram_alloc && physical > 0 && physical < (7 << 30) {
        16 << 20
    } else if low_vram_alloc && physical > 0 && physical < (10 << 30) {
        32 << 20
    } else {
        BLOCK
    }
}

fn select_block_size(override_mb: Option<&str>, budget: Option<u64>, physical: u64, low_vram: bool) -> u64 {
    let Some(raw) = override_mb.map(str::trim) else {
        return block_size_for(physical, low_vram);
    };
    if let Ok(mb) = raw.parse::<u64>()
        && (8..=256).contains(&mb)
    {
        return mb << 20;
    }
    if raw.eq_ignore_ascii_case("auto") || raw.eq_ignore_ascii_case("small") {
        let low = budget.is_some_and(|b| b <= LOW_VRAM_BUDGET) || (physical > 0 && physical <= SMALL_DEDICATED);
        return if low { BLOCK_LOW_VRAM } else { BLOCK };
    }
    block_size_for(physical, low_vram)
}

fn select_split(pools: Option<&str>) -> bool {
    pools.is_some_and(|v| v.trim().eq_ignore_ascii_case("split"))
}

fn pool_blocks(block: u64, split: bool) -> [u64; 5] {
    if !split {
        return [block, block, block, 0, 0];
    }
    let (tiny, med) = if block >= 16 << 20 { (block / 4, block / 2) } else { (block, block) };
    [med, block, tiny, med, block]
}

#[inline]
pub(crate) fn block_size() -> u64 {
    BLOCK_BYTES.load(Relaxed)
}

struct Allocator {
    raw: *mut c_void,
    tight: bool,
}
unsafe impl Send for Allocator {}
unsafe impl Sync for Allocator {}

const RETRY_AFTER_MS: u64 = 1000;
const MAX_RETRY_AFTER_MS: u64 = 60_000;

fn retry_delay_ms(failures: u32) -> u64 {
    let shift = failures.saturating_sub(1).min(6);
    RETRY_AFTER_MS.saturating_mul(1u64 << shift).min(MAX_RETRY_AFTER_MS)
}

fn retry_due(last_fail_ms: u64, failures: u32, now_ms: u64) -> bool {
    last_fail_ms == 0 || now_ms.saturating_sub(last_fail_ms) >= retry_delay_ms(failures)
}

struct MakingGuard<'a>(&'a std::sync::Mutex<bool>);

impl Drop for MakingGuard<'_> {
    fn drop(&mut self) {
        let mut making = self.0.lock().unwrap_or_else(|error| error.into_inner());
        *making = false;
    }
}

struct AllocatorCell {
    allocator: OnceLock<Allocator>,
    making: std::sync::Mutex<bool>,
    last_fail_ms: AtomicU64,
    failures: AtomicU32,
}

impl AllocatorCell {
    const fn new() -> Self {
        Self {
            allocator: OnceLock::new(),
            making: std::sync::Mutex::new(false),
            last_fail_ms: AtomicU64::new(0),
            failures: AtomicU32::new(0),
        }
    }

    fn get(&self) -> Option<&Allocator> {
        self.allocator.get()
    }

    fn get_or_make(&self, now: impl Fn() -> u64, make: impl FnOnce() -> Option<Allocator>) -> Option<&Allocator> {
        if let Some(a) = self.get() {
            return Some(a);
        }
        if !retry_due(self.last_fail_ms.load(Ordering::Acquire), self.failures.load(Ordering::Relaxed), now()) {
            return None;
        }
        let mut making = match self.making.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => return None,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
        };
        if *making {
            return None;
        }
        *making = true;
        drop(making);
        let _making = MakingGuard(&self.making);
        if let Some(a) = self.get() {
            return Some(a);
        }
        if !retry_due(self.last_fail_ms.load(Ordering::Acquire), self.failures.load(Ordering::Relaxed), now()) {
            return None;
        }
        match make() {
            Some(a) => {
                self.failures.store(0, Ordering::Relaxed);
                self.last_fail_ms.store(0, Ordering::Release);
                let _ = self.allocator.set(a);
                self.get()
            }
            None => {
                let _ = self.failures.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |failures| {
                    Some(failures.saturating_add(1))
                });
                self.last_fail_ms.store(now().max(1), Ordering::Release);
                None
            }
        }
    }
}

static ALLOCATOR: AllocatorCell = AllocatorCell::new();

static SPARES: AtomicU64 = AtomicU64::new(0);

fn allocator(host: &crate::host::Host) -> Option<&'static Allocator> {
    ALLOCATOR.get_or_make(crate::host::now_ms, || make_allocator(host))
}

fn make_allocator(host: &crate::host::Host) -> Option<Allocator> {
    let block = select_block_size(
        std::env::var("LEILA_TEX_BLOCK_MB").ok().as_deref(),
        host.video_memory().map(|[b, ..]| b),
        host.adapter_memory(),
        crate::perf_flags::low_vram_alloc(),
    );
    let block = if crate::cardpack::buffers() { block.min(BLOCK_LOW_VRAM) } else { block };
    BLOCK_BYTES.store(block, Relaxed);
    let split = select_split(std::env::var("LEILA_TEX_POOLS").ok().as_deref());
    let asked = tight_alignment_asked(std::env::var("LEILA_TIGHT_ALIGNMENT").ok().as_deref());
    let made = unsafe {
        (|| -> windows::core::Result<Allocator> {
            let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
            let mut allocator = std::ptr::null_mut();
            leila_d3d12ma_create(
                host.device.as_raw(),
                adapter.as_raw(),
                block,
                split.into(),
                asked.into(),
                &mut allocator,
            )
            .ok()?;
            let spares = SPARES.load(Ordering::Relaxed);
            if spares > 0 {
                leila_d3d12ma_spares(allocator, spares);
            }
            let tight = leila_d3d12ma_tight_alignment(allocator) != 0;
            Ok(Allocator { raw: allocator, tight })
        })()
    };
    match made {
        Ok(allocator) => {
            ALLOCATOR_FAILURE_SAID.store(false, Ordering::Relaxed);
            let [med, top, tiny, ..] = pool_blocks(block, split);
            let tight = if allocator.tight { "on" } else { "off" };
            if split {
                tracing::info!(
                    "placed textures: host textures cut from D3D12 Memory Allocator's size-segregated pools \
                     (top block {} MB, med {} MB, tiny {} MB), a heap made while the card's budget allows \
                     (D3D12 Tight Alignment: {})",
                    top >> 20,
                    med >> 20,
                    tiny >> 20,
                    tight
                );
            } else {
                tracing::info!(
                    "placed textures: host textures cut from D3D12 Memory Allocator's heaps of {} MB, a heap \
                     made while the card's budget allows (D3D12 Tight Alignment: {})",
                    top >> 20,
                    tight
                );
            }
            Some(allocator)
        }
        Err(e) => {
            if !ALLOCATOR_FAILURE_SAID.swap(true, Ordering::Relaxed) {
                tracing::error!(
                    error = %e,
                    "placed textures: no allocator for their host textures (will retry): none is made meanwhile"
                );
            } else {
                tracing::debug!(error = %e, "placed textures: no allocator for their host textures yet (retrying)");
            }
            None
        }
    }
}

static ALLOCATOR_FAILURE_SAID: AtomicBool = AtomicBool::new(false);

#[track_caller]
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let allocator = allocator(host)?;
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
    let never = NO_HEAP.get();
    let grow = if never { -1 } else { i32::from(crate::cardmem::may_grow(block_size())) };
    let made = unsafe {
        leila_d3d12ma_texture(
            allocator.raw,
            host.device.as_raw(),
            desc,
            state.0,
            grow,
            &mut texture,
            &mut bytes,
            &mut how,
            &mut saved,
        )
    };
    if never && (made.is_err() || texture.is_null()) {
        return None;
    }
    if made.is_err() || texture.is_null() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once)"
            );
        });
        return None;
    }
    if how & 1 != 0 {
        crate::cardmem::add(crate::cardmem::PAST_TARGET, 1);
    }
    if how & 2 != 0 {
        crate::cardmem::add(crate::cardmem::OWN_HEAP, 1);
    }
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    if how & 4 != 0 {
        crate::cardmem::add(crate::cardmem::PLACED_SMALL, 1);
        crate::cardmem::add(crate::cardmem::PLACED_SMALL_SAVED, saved);
    }
    crate::made::at("texture placed in a heap", bytes);
    Some(unsafe { ID3D12Resource::from_raw(texture) })
}

pub(crate) fn bytes() -> Option<[u64; 2]> {
    let allocator = ALLOCATOR.get()?;
    let (mut heaps, mut taken) = (0u64, 0u64);
    unsafe { leila_d3d12ma_bytes(allocator.raw, &mut heaps, &mut taken) };
    Some([heaps, taken])
}

pub(crate) fn blocks() -> Option<[u64; 4]> {
    let allocator = ALLOCATOR.get()?;
    let (mut count, mut pooled, mut spare, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64, 0u64);
    unsafe {
        leila_d3d12ma_blocks(allocator.raw, &mut count, &mut pooled, &mut spare);
        leila_d3d12ma_bytes(allocator.raw, &mut all, &mut taken);
    }
    Some([count, pooled, all, spare])
}

pub(crate) fn keep_spares(count: usize) {
    if SPARES.swap(count as u64, Ordering::Relaxed) == count as u64 {
        return;
    }
    let Some(allocator) = ALLOCATOR.get() else { return };
    unsafe { leila_d3d12ma_spares(allocator.raw, count as u64) };
}

const SPARE_GRACE_MS: u64 = 10_000;

pub(crate) fn release_aged_spares() {
    if SPARES.load(Ordering::Relaxed) == 0 {
        return;
    }
    let Some(allocator) = ALLOCATOR.get() else { return };
    unsafe { leila_d3d12ma_release_aged(allocator.raw, SPARE_GRACE_MS) };
}

pub(crate) mod small {
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::sync::{Mutex, OnceLock};

    use windows::Win32::Graphics::Direct3D::ID3DDestructionNotifier;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
    use windows::core::Interface;

    pub(crate) const MOST: u64 = 1 << 20;
    const SLOT: u64 = 64 << 10;
    const HEAP: u64 = 64 * SLOT;

    fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = leila_core::switch::on("LEILA_SMALL_TEX_PLACED");
            if on {
                tracing::info!("host texture: small plain textures are placed in heaps they share (LEILA_SMALL_TEX_PLACED)");
            }
            on
        })
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Piece {
        heap: u64,
        at: u32,
        n: u32,
    }

    impl Piece {
        fn bits(self) -> u64 {
            (u64::MAX >> (64 - self.n)) << self.at
        }
    }

    struct Places<H> {
        heaps: Vec<(u64, H, u64)>,
        next: u64,
        waiting: VecDeque<(u64, Piece)>,
    }

    impl<H: Clone> Places<H> {
        const fn new() -> Places<H> {
            Places { heaps: Vec::new(), next: 0, waiting: VecDeque::new() }
        }

        fn settle(&mut self, finished: u64) {
            let heaps = &mut self.heaps;
            self.waiting.retain(|&(after, piece)| {
                let waits = finished < after;
                if !waits && let Some(heap) = heaps.iter_mut().find(|h| h.0 == piece.heap) {
                    heap.2 &= !piece.bits();
                }
                waits
            });
            let mut spare = false;
            self.heaps.retain(|h| h.2 != 0 || !std::mem::replace(&mut spare, true));
        }

        fn take(&mut self, n: u32) -> Option<(Piece, H)> {
            debug_assert!(n > 0 && n <= 64);
            self.heaps.iter_mut().find_map(|(number, heap, taken)| {
                let piece = (0..=64 - n).map(|at| Piece { heap: *number, at, n }).find(|p| *taken & p.bits() == 0)?;
                *taken |= piece.bits();
                Some((piece, heap.clone()))
            })
        }

        fn add(&mut self, heap: H) {
            self.next += 1;
            self.heaps.push((self.next, heap, 0));
        }

        fn let_go(&mut self, piece: Piece, after: u64) {
            self.waiting.push_back((after, piece));
        }
    }

    static PLACES: Mutex<Places<ID3D12Heap>> = Mutex::new(Places::new());

    fn places() -> std::sync::MutexGuard<'static, Places<ID3D12Heap>> {
        PLACES.lock().unwrap_or_else(|e| e.into_inner())
    }

    unsafe extern "system" fn gone(data: *mut c_void) {
        let piece = unsafe { *Box::from_raw(data.cast::<Piece>()) };
        places().let_go(piece, crate::host::started());
    }

    fn watch(texture: &ID3D12Resource, piece: Piece) -> bool {
        let Ok(notifier) = texture.cast::<ID3DDestructionNotifier>() else { return false };
        let data = Box::into_raw(Box::new(piece));
        let watched = unsafe { notifier.RegisterDestructionCallback(Some(gone), data.cast()) };
        if watched.is_err() {
            drop(unsafe { Box::from_raw(data) });
        }
        watched.is_ok()
    }

    fn plain(desc: &D3D12_RESOURCE_DESC) -> bool {
        let written = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER && desc.SampleDesc.Count == 1 && (desc.Flags & written).0 == 0
    }

    pub(crate) fn texture(
        host: &crate::host::Host,
        device: &ID3D12Device10,
        plain_desc: &D3D12_RESOURCE_DESC,
        desc: &D3D12_RESOURCE_DESC1,
        layout: u32,
        casts: &[u32],
    ) -> Option<ID3D12Resource> {
        if !on() || !plain(plain_desc) {
            return None;
        }
        let (bytes, alignment) = crate::poolheap::castable_info(host, plain_desc, casts).or_else(|| {
            let info = unsafe { host.device.GetResourceAllocationInfo(0, &[*plain_desc]) };
            (info.SizeInBytes != u64::MAX).then_some((info.SizeInBytes, info.Alignment))
        })?;
        if bytes == 0 || bytes > MOST || alignment > SLOT {
            return None;
        }
        let n = bytes.div_ceil(SLOT) as u32;
        let took = {
            let mut places = places();
            places.settle(crate::host::finished());
            places.take(n)
        };
        let (piece, heap) = match took {
            Some(took) => took,
            None => {
                let heap = make_heap(host)?;
                let mut places = places();
                places.add(heap);
                places.take(n)?
            }
        };
        let formats: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
        let mut made: Option<ID3D12Resource> = None;
        let result = unsafe {
            device.CreatePlacedResource2(
                &heap,
                u64::from(piece.at) * SLOT,
                desc,
                D3D12_BARRIER_LAYOUT(layout as i32),
                None,
                (!formats.is_empty()).then_some(formats.as_slice()),
                &mut made,
            )
        };
        let texture = made.filter(|_| result.is_ok());
        let Some(texture) = texture.filter(|t| crate::poolheap::hold(t, &heap) && watch(t, piece)) else {
            places().let_go(piece, 0);
            return None;
        };
        Some(texture)
    }

    fn make_heap(host: &crate::host::Host) -> Option<ID3D12Heap> {
        if !crate::cardmem::may_grow(HEAP) {
            return None;
        }
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: HEAP,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
        };
        let mut heap: Option<ID3D12Heap> = None;
        unsafe { host.device.CreateHeap(&desc, &mut heap) }.ok()?;
        let heap = heap?;
        crate::hostmem::heap(crate::hostmem::Pool::Textures, &heap);
        crate::host::name(&heap, || "small textures, a heap of them".to_owned());
        Some(heap)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_place_is_taken_again_only_after_the_mark() {
            let mut places = Places::new();
            places.add(());
            let (first, ()) = places.take(40).expect("room");
            let (second, ()) = places.take(24).expect("room");
            assert_eq!(first.bits() & second.bits(), 0);
            assert!(places.take(1).is_none(), "full");
            places.let_go(first, 7);
            places.settle(6);
            assert!(places.take(1).is_none(), "the card may still read it");
            places.settle(7);
            assert_eq!(places.take(40), Some((first, ())));
            assert!(places.take(1).is_none());
        }

        #[test]
        fn one_empty_heap_stays_and_a_number_is_never_given_twice() {
            let mut places = Places::new();
            (0..3).for_each(|_| places.add(()));
            let kept: Vec<Piece> = (0..3).map(|_| places.take(64).expect("room").0).collect();
            kept.iter().for_each(|&p| places.let_go(p, 1));
            places.settle(1);
            assert_eq!(places.heaps.len(), 1);
            places.add(());
            assert_eq!(places.heaps.last().map(|h| h.0), Some(4));
            places.take(64);
            places.take(64);
            places.let_go(kept[2], 1);
            places.settle(1);
            assert!(places.take(1).is_none());
        }

        #[test]
        fn two_threads_never_share_a_place() {
            let places = Mutex::new(Places::new());
            let owners = Mutex::new(std::collections::HashMap::<(u64, u32), usize>::new());
            std::thread::scope(|s| {
                for thread in 0..2usize {
                    let (places, owners) = (&places, &owners);
                    s.spawn(move || {
                        let mut mine: VecDeque<Piece> = VecDeque::new();
                        for turn in 0..4000u64 {
                            let n = (turn % 16 + 1) as u32;
                            let piece = {
                                let mut places = places.lock().unwrap();
                                places.settle(turn);
                                places.take(n).unwrap_or_else(|| {
                                    places.add(());
                                    places.take(n).expect("a new heap")
                                })
                            }
                            .0;
                            for slot in piece.at..piece.at + piece.n {
                                assert_eq!(owners.lock().unwrap().insert((piece.heap, slot), thread), None, "taken by another");
                            }
                            mine.push_back(piece);
                            if mine.len() > 12 {
                                let gone = mine.pop_front().unwrap();
                                for slot in gone.at..gone.at + gone.n {
                                    owners.lock().unwrap().remove(&(gone.heap, slot));
                                }
                                places.lock().unwrap().let_go(gone, turn);
                            }
                        }
                    });
                }
            });
        }

        #[test]
        #[ignore = "requires a hardware D3D12 adapter"]
        fn the_host_says_when_a_texture_is_gone() {
            let host = crate::host::host().expect("D3D12 host");
            let heap = make_heap(&host).expect("a heap");
            places().add(heap.clone());
            let (piece, _) = places().take(1).expect("room");
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 64,
                Height: 64,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            unsafe { host.device.CreatePlacedResource(&heap, 0, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made) }.expect("placed");
            let texture = made.expect("placed");
            assert!(watch(&texture, piece), "this host does not say it: such textures are made alone");
            assert!(places().waiting.is_empty());
            drop(texture);
            assert_eq!(places().waiting.back().map(|w| w.1), Some(piece));
        }
    }
}

thread_local! {
    static NO_HEAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn with_no_new_heap<R>(make: impl FnOnce() -> R) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            NO_HEAP.set(false);
        }
    }
    NO_HEAP.set(true);
    let _reset = Reset;
    make()
}

pub(crate) fn heap_of(texture: &ID3D12Resource) -> usize {
    unsafe { leila_d3d12ma_heap_of(texture.as_raw()) as usize }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Emptiest {
    pub(crate) heap: usize,
    pub(crate) size: u64,
}

pub(crate) fn emptiest(floor: u64) -> Option<Emptiest> {
    let allocator = ALLOCATOR.get()?;
    let (mut used, mut size, mut elsewhere) = (0, 0, 0);
    let heap = unsafe { leila_d3d12ma_emptiest(allocator.raw, floor, &mut used, &mut size, &mut elsewhere) } as usize;
    (heap != 0).then_some(Emptiest { heap, size })
}

pub(crate) fn drain(heap: usize) -> bool {
    ALLOCATOR.get().is_some_and(|a| unsafe { leila_d3d12ma_drain(a.raw, heap as *mut c_void) } != 0)
}

pub(crate) fn used_in(heap: usize) -> u64 {
    ALLOCATOR.get().map_or(0, |a| unsafe { leila_d3d12ma_used(a.raw, heap as *mut c_void) })
}

#[cfg(test)]
mod tests {
    use super::{
        Allocator, AllocatorCell, BLOCK, BLOCK_LOW_VRAM, LOW_VRAM_BUDGET, block_size_for, leila_d3d12ma_blocks,
        leila_d3d12ma_create, leila_d3d12ma_destroy, leila_d3d12ma_texture, pool_blocks, retry_delay_ms, retry_due,
        select_block_size, select_split,
    };

    #[test]
    fn block_size_scales_down_on_low_vram_cards_only_when_switched_on() {
        assert_eq!(block_size_for(0, true), BLOCK);
        assert_eq!(block_size_for(12 << 30, true), 64 << 20);
        assert_eq!(block_size_for(10 << 30, true), 64 << 20);
        assert_eq!(block_size_for(8 << 30, true), 32 << 20);
        assert_eq!(block_size_for(6 << 30, true), 16 << 20);
        for gb in [0u64, 6, 8, 10, 12] {
            assert_eq!(block_size_for(gb << 30, false), BLOCK);
        }
    }

    use std::ffi::c_void;

    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FEATURE_DATA_MULTISAMPLE_QUALITY_LEVELS, D3D12_FEATURE_MULTISAMPLE_QUALITY_LEVELS, D3D12_RESOURCE_DESC,
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_UNKNOWN, D3D12CreateDevice, ID3D12Device, ID3D12Resource,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
    use windows::core::Interface;

    unsafe extern "C" {
        fn leila_d3d12ma_pool_stats(heaps: *mut c_void, index: u32, count: *mut u64, bytes: *mut u64, pieces: *mut u64);
    }

    const KIB: u64 = 1 << 10;
    const MIB: u64 = 1 << 20;

    #[test]
    fn the_default_block_size_does_not_depend_on_the_budget() {
        for budget in [Some(4 << 30), Some(6 << 30), Some(LOW_VRAM_BUDGET), Some(12 << 30), None] {
            assert_eq!(select_block_size(None, budget, 0, false), BLOCK, "{budget:?}");
        }
    }

    #[test]
    fn auto_block_size_transitions_at_8gib_dxgi_budget() {
        let auto = Some("auto");
        assert_eq!(select_block_size(auto, Some(6 << 30), 0, false), BLOCK_LOW_VRAM);
        assert_eq!(select_block_size(Some(" AUTO "), Some(LOW_VRAM_BUDGET), 0, false), BLOCK_LOW_VRAM);
        assert_eq!(select_block_size(auto, Some(LOW_VRAM_BUDGET + 1), 0, false), BLOCK);
        assert_eq!(select_block_size(auto, Some(12 << 30), 0, false), BLOCK);
        assert_eq!(select_block_size(auto, None, 0, false), BLOCK);
    }

    #[test]
    fn auto_and_small_size_by_dedicated_memory_to_10gib() {
        let small = Some("small");
        assert_eq!(select_block_size(small, Some(6 << 30), 0, false), BLOCK_LOW_VRAM);
        assert_eq!(select_block_size(Some("SMALL"), None, 8 << 30, false), BLOCK_LOW_VRAM);
        assert_eq!(select_block_size(Some("auto"), None, 10 << 30, false), BLOCK_LOW_VRAM);
        assert_eq!(select_block_size(Some("auto"), None, (10 << 30) + 1, false), BLOCK);
        assert_eq!(select_block_size(small, None, 16 << 30, false), BLOCK);
        assert_eq!(select_block_size(small, None, 0, false), BLOCK);
    }

    #[test]
    fn pool_blocks_match_the_shim_below_16_mib() {
        assert_eq!(pool_blocks(BLOCK, false), [BLOCK, BLOCK, BLOCK, 0, 0]);
        for mb in [8, 15] {
            assert_eq!(pool_blocks(mb * MIB, true), [mb * MIB; 5], "{mb} MiB");
        }
        assert_eq!(pool_blocks(16 * MIB, true), [8 * MIB, 16 * MIB, 4 * MIB, 8 * MIB, 16 * MIB]);
        assert_eq!(pool_blocks(BLOCK, true), [32 * MIB, 64 * MIB, 16 * MIB, 32 * MIB, 64 * MIB]);
    }

    #[test]
    fn block_size_override_validates_8_to_256_mib() {
        assert_eq!(select_block_size(Some("8"), Some(16 << 30), 0, false), 8 << 20);
        assert_eq!(select_block_size(Some("256"), Some(6 << 30), 0, false), 256 << 20);
        assert_eq!(select_block_size(Some("7"), Some(6 << 30), 0, false), BLOCK);
        assert_eq!(select_block_size(Some("257"), Some(16 << 30), 0, false), BLOCK);
        assert_eq!(select_block_size(Some("bad"), Some(6 << 30), 0, false), BLOCK);
        assert_eq!(select_block_size(None, None, 6 << 30, true), 16 << 20);
        assert_eq!(select_block_size(None, None, 8 << 30, true), 32 << 20);
        assert_eq!(select_block_size(Some("32"), None, 6 << 30, true), 32 << 20);
    }

    #[test]
    fn the_size_split_is_opt_in() {
        assert!(!select_split(None));
        assert!(!select_split(Some("")));
        assert!(!select_split(Some("1")));
        assert!(select_split(Some("split")));
        assert!(select_split(Some(" Split ")));
    }

    struct Shim {
        device: ID3D12Device,
        heaps: *mut c_void,
        kept: Vec<ID3D12Resource>,
    }

    impl Drop for Shim {
        fn drop(&mut self) {
            self.kept.clear();
            unsafe { leila_d3d12ma_destroy(self.heaps) };
        }
    }

    #[derive(Debug, PartialEq)]
    struct Placed {
        pool: Option<u32>,
        bytes: u64,
        how: u32,
    }

    impl Shim {
        fn new(block: u64, split: bool) -> Self {
            unsafe {
                let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("a DXGI factory");
                let adapter: IDXGIAdapter = factory.EnumWarpAdapter().expect("the WARP adapter");
                let mut device: Option<ID3D12Device> = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).expect("a WARP device");
                let device = device.expect("a WARP device");
                let mut heaps = std::ptr::null_mut();
                leila_d3d12ma_create(device.as_raw(), adapter.as_raw(), block, split.into(), 0, &mut heaps)
                    .ok()
                    .expect("the allocator and its pools");
                Self { device, heaps, kept: Vec::new() }
            }
        }

        fn pool(&self, index: u32) -> [u64; 3] {
            let mut stats = [0u64; 3];
            let [count, bytes, pieces] = &mut stats;
            unsafe { leila_d3d12ma_pool_stats(self.heaps, index, count, bytes, pieces) };
            stats
        }

        fn samples_supported(&self, count: u32) -> bool {
            let mut levels = D3D12_FEATURE_DATA_MULTISAMPLE_QUALITY_LEVELS {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleCount: count,
                ..Default::default()
            };
            let asked = unsafe {
                self.device.CheckFeatureSupport(
                    D3D12_FEATURE_MULTISAMPLE_QUALITY_LEVELS,
                    (&raw mut levels).cast(),
                    size_of_val(&levels) as u32,
                )
            };
            asked.is_ok() && levels.NumQualityLevels > 0
        }

        fn size(&self, desc: &D3D12_RESOURCE_DESC) -> u64 {
            unsafe { self.device.GetResourceAllocationInfo(0, &[*desc]) }.SizeInBytes
        }

        fn place(&mut self, desc: &D3D12_RESOURCE_DESC, grow: bool) -> Result<Placed, windows::core::HRESULT> {
            let before: Vec<u64> = (0..5).map(|i| self.pool(i)[2]).collect();
            let mut texture = std::ptr::null_mut();
            let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
            let made = unsafe {
                leila_d3d12ma_texture(
                    self.heaps,
                    self.device.as_raw(),
                    desc,
                    D3D12_RESOURCE_STATE_COMMON.0,
                    grow.into(),
                    &mut texture,
                    &mut bytes,
                    &mut how,
                    &mut saved,
                )
            };
            if made.is_err() {
                return Err(made);
            }
            assert!(!texture.is_null());
            self.kept.push(unsafe { ID3D12Resource::from_raw(texture) });
            let grew: Vec<u32> = (0..5).filter(|&i| self.pool(i)[2] > before[i as usize]).collect();
            assert!(grew.len() <= 1, "pieces taken in pools {grew:?}");
            if how & 4 != 0 {
                assert_eq!(saved + bytes, 64 * KIB, "a texture on 4 KiB saves what 64 KiB would have taken");
            }
            Ok(Placed { pool: grew.first().copied(), bytes, how })
        }
    }

    fn texture(width: u64, height: u32, samples: u32, target: bool) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: width,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: if target { D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET } else { D3D12_RESOURCE_FLAG_NONE },
        }
    }

    #[test]
    fn shim_routes_textures_to_their_pools_on_warp() {
        for block in [8 * MIB, 15 * MIB, BLOCK_LOW_VRAM, BLOCK] {
            let mut shim = Shim::new(block, true);
            let non_target_most = block.min(16 * MIB);
            let cases: [(u64, u32, u64); 7] = [
                (128, 256, 128 * KIB),
                (512, 512, MIB),
                (512, 640, MIB + 256 * KIB),
                (1024, 1024, 4 * MIB),
                (1024, 1152, 4 * MIB + 512 * KIB),
                (2048, 2048, 16 * MIB),
                (2048, 2176, 17 * MIB),
            ];
            for (width, height, bytes) in cases {
                let desc = texture(width, height, 1, false);
                assert_eq!(shim.size(&desc), bytes, "{width}x{height}");
                let pool = if bytes > non_target_most {
                    None
                } else if bytes <= MIB {
                    Some(0)
                } else if bytes <= 4 * MIB {
                    Some(3)
                } else {
                    Some(4)
                };
                let how = if pool.is_none() { 2 } else { 0 };
                let placed = shim.place(&desc, true).unwrap_or_else(|e| panic!("{width}x{height} at {block}: {e}"));
                assert_eq!(placed, Placed { pool, bytes, how }, "{width}x{height}, block {} MiB", block / MIB);
            }

            let small = shim.place(&texture(64, 64, 1, false), true).expect("a small texture");
            assert_eq!((small.pool, small.how), (Some(2), 4), "block {} MiB", block / MIB);
            assert!(small.bytes < 64 * KIB);

            let rows = u32::try_from(block / (2048 * 4)).unwrap();
            let at_block = shim.place(&texture(2048, rows, 1, true), true).expect("a target of a block");
            assert_eq!(at_block, Placed { pool: Some(1), bytes: block, how: 0 });
            let over = shim.place(&texture(2048, rows + 128, 1, true), true).expect("a target over a block");
            assert_eq!((over.pool, over.how), (None, 2));
            assert!(shim.samples_supported(4), "4 samples of R8G8B8A8 are required of every device");
            for samples in [1, 2, 4, 8] {
                if !shim.samples_supported(samples) {
                    continue;
                }
                let placed = shim
                    .place(&texture(256, 256, samples, true), true)
                    .unwrap_or_else(|e| panic!("a target of {samples} samples, block {} MiB: {e}", block / MIB));
                assert_eq!((placed.pool, placed.how), (Some(1), 0), "{samples} samples");
            }

            let sizes: Vec<u64> = (0..5).map(|i| shim.pool(i)).map(|[count, bytes, _]| bytes / count.max(1)).collect();
            assert_eq!(sizes, pool_blocks(block, true), "block {} MiB", block / MIB);
            let (mut count, mut bytes, mut spare) = (0, 0, 0);
            unsafe { leila_d3d12ma_blocks(shim.heaps, &mut count, &mut bytes, &mut spare) };
            assert_eq!(bytes, (0..5).map(|i| shim.pool(i)[1]).sum::<u64>());
        }
    }

    #[test]
    fn shim_without_split_keeps_three_pools_of_a_block() {
        for block in [8 * MIB, BLOCK] {
            let mut shim = Shim::new(block, false);
            let at = |b: u64| (b / MIB) as u32;
            for (width, height) in [(512, 512), (1024, 1024), (2048, 2048), (2048, 2176)] {
                let desc = texture(width, height, 1, false);
                let bytes = shim.size(&desc);
                let pool = (bytes <= block).then_some(0);
                let how = if pool.is_none() { 2 } else { 0 };
                assert_eq!(
                    shim.place(&desc, true),
                    Ok(Placed { pool, bytes, how }),
                    "{width}x{height} ({} MiB), block {} MiB",
                    at(bytes),
                    at(block)
                );
            }
            let small = shim.place(&texture(64, 64, 1, false), true).expect("a small texture");
            assert_eq!((small.pool, small.how), (Some(2), 4));
            let target = shim.place(&texture(256, 256, 4, true), true).expect("a target of 4 samples");
            assert_eq!((target.pool, target.how), (Some(1), 0));
            let sizes: Vec<u64> = (0..5).map(|i| shim.pool(i)).map(|[count, bytes, _]| bytes / count.max(1)).collect();
            assert_eq!(sizes, pool_blocks(block, false), "block {} MiB", at(block));
        }
    }

    #[test]
    fn shim_without_grow_makes_a_heap_only_when_none_has_room() {
        let mut shim = Shim::new(BLOCK_LOW_VRAM, true);
        let desc = texture(512, 512, 1, false);
        assert_eq!(shim.place(&desc, false).map(|p| (p.pool, p.how)), Ok((Some(0), 1)));
        assert_eq!(shim.place(&desc, false).map(|p| (p.pool, p.how)), Ok((Some(0), 0)));
        assert_eq!(shim.pool(0)[0], 1);
    }

    #[test]
    fn shim_without_grow_places_large_textures_in_heaps_there_are() {
        let mut shim = Shim::new(BLOCK, true);
        let large = texture(2048, 2176, 1, false);
        assert_eq!(shim.size(&large), 17 * MIB);
        assert_eq!(shim.place(&large, false), Ok(Placed { pool: None, bytes: 17 * MIB, how: 3 }));
        assert_eq!(shim.place(&large, true), Ok(Placed { pool: None, bytes: 17 * MIB, how: 2 }));
        let xlarge = shim.place(&texture(2048, 2048, 1, false), true).expect("a 16 MiB texture");
        assert_eq!((xlarge.pool, xlarge.how), (Some(4), 0));
        assert_eq!(shim.place(&large, false), Ok(Placed { pool: Some(4), bytes: 17 * MIB, how: 0 }));
        assert_eq!(shim.pool(4)[0], 1, "no heap made for it");
        let over = texture(2048, 8320, 1, false);
        assert!(shim.size(&over) > BLOCK);
        assert_eq!(shim.place(&over, false).map(|p| (p.pool, p.how)), Ok((None, 3)));
        let target = texture(2048, 8320, 1, true);
        assert_eq!(shim.place(&target, false).map(|p| (p.pool, p.how)), Ok((None, 3)));
    }

    #[test]
    fn a_failed_allocator_make_is_retried_with_backoff() {
        assert_eq!(retry_delay_ms(1), 1_000);
        assert_eq!(retry_delay_ms(2), 2_000);
        assert_eq!(retry_delay_ms(3), 4_000);
        assert_eq!(retry_delay_ms(6), 32_000);
        assert_eq!(retry_delay_ms(7), 60_000);
        assert_eq!(retry_delay_ms(100), 60_000);
        assert!(retry_due(0, 0, 0));
        assert!(!retry_due(500, 1, 1_499));
        assert!(retry_due(500, 1, 1_500));
        assert!(!retry_due(500, 2, 2_499));
        assert!(retry_due(500, 2, 2_500));

        let cell = AllocatorCell::new();
        assert!(cell.get_or_make(|| 10, || None).is_none());
        assert!(cell.get_or_make(|| 1_009, || panic!("asked inside the 1 s cooldown")).is_none());
        let made = cell.get_or_make(|| 1_010, || Some(Allocator { raw: std::ptr::null_mut(), tight: false }));
        assert!(made.is_some());
        assert!(cell.get_or_make(|| 1_010, || panic!("asked after the allocator was made")).is_some());
    }
}

#[cfg(all(test, target_os = "windows"))]
mod search_tests {
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    unsafe extern "C" {
        fn leila_d3d12ma_test_heap(pieces: u32, piece: u64) -> *mut c_void;
        fn leila_d3d12ma_test_ask(heap: *mut c_void, bytes: u64, align: u64, rounds: u32) -> u32;
        fn leila_d3d12ma_test_heap_of(sizes: *const u64, count: u32, holes: u32) -> *mut c_void;
        fn leila_d3d12ma_test_place(heap: *mut c_void, bytes: u64, align: u64, flags: u32) -> u64;
        fn leila_d3d12ma_test_heap_free(heap: *mut c_void);
    }

    const MIN_MEMORY: u32 = 0x0001_0000;
    const MIN_TIME: u32 = 0x0002_0000;

    const PIECE: u64 = 64 << 10;

    struct Fragmented(*mut c_void);

    impl Fragmented {
        fn new(pieces: u32) -> Self {
            let heap = unsafe { leila_d3d12ma_test_heap(pieces, PIECE) };
            assert!(!heap.is_null());
            Self(heap)
        }

        fn refused(&self, bytes: u64, rounds: u32) -> u32 {
            unsafe { leila_d3d12ma_test_ask(self.0, bytes, PIECE, rounds) }
        }

        fn refusal(&self, rounds: u32) -> Duration {
            let run = || {
                let from = Instant::now();
                assert_eq!(self.refused(2 * PIECE, rounds), rounds);
                from.elapsed() / rounds
            };
            (0..7).map(|_| run()).min().unwrap()
        }
    }

    impl Drop for Fragmented {
        fn drop(&mut self) {
            unsafe { leila_d3d12ma_test_heap_free(self.0) }
        }
    }

    #[test]
    fn a_fragmented_heap_places_what_fits_and_refuses_what_does_not() {
        let heap = Fragmented::new(1024);
        assert_eq!(heap.refused(PIECE / 4, 64), 0);
        assert_eq!(heap.refused(PIECE, 64), 0);
        assert_eq!(heap.refused(PIECE + 1, 64), 64);
        assert_eq!(heap.refused(2 * PIECE, 64), 64);
        assert_eq!(heap.refused(PIECE, 64), 0, "a refusal leaves the heap as it was");
    }

    #[test]
    fn a_piece_in_a_later_list_is_found_when_the_first_fails_alignment() {
        const K: u64 = 1 << 10;
        let sizes = [64 * K, 96 * K, 96 * K, 128 * K, 128 * K];
        let heap = Fragmented(unsafe { leila_d3d12ma_test_heap_of(sizes.as_ptr(), 5, 0b01010) });
        assert!(!heap.0.is_null());
        let place = |bytes, align, flags| unsafe { leila_d3d12ma_test_place(heap.0, bytes, align, flags) };
        assert_eq!(place(96 * K, 1, MIN_MEMORY), 64 * K, "the first hole is where the test means it to be");
        assert_eq!(place(128 * K, 1, MIN_MEMORY), 256 * K, "and the second");
        for (flags, name) in [(0, "default"), (MIN_TIME, "MIN_TIME"), (MIN_MEMORY, "MIN_MEMORY")] {
            assert_eq!(place(64 * K, 256 * K, flags), 256 * K, "{name}");
        }
        assert_eq!(place(64 * K, 512 * K, 0), u64::MAX, "no hole starts on 512 KiB");
    }

    #[test]
    fn a_refusal_does_not_walk_the_free_pieces() {
        let (few, many) = (Fragmented::new(16), Fragmented::new(64 << 10));
        let (few, many) = (few.refusal(20_000), many.refusal(200));
        println!("a refusal by a heap of 8 free pieces {few:?}, of 32,768 free pieces {many:?}");
        assert!(many < few * 32, "8 free pieces {few:?}, 32,768 free pieces {many:?}");
    }

    #[test]
    fn tight_alignment_switch_words() {
        use super::tight_alignment_asked;
        for off in [None, Some(""), Some("0"), Some(" off "), Some("false"), Some("no")] {
            assert!(!tight_alignment_asked(off), "{off:?}");
        }
        for on in [Some("1"), Some("on"), Some("TRUE"), Some(" yes ")] {
            assert!(tight_alignment_asked(on), "{on:?}");
        }
    }
}
