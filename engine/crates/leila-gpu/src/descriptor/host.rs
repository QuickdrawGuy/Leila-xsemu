use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::slots::DynamicSlots;
use super::noneutral;
use super::{VIEW_TAG, View, view_at};
use crate::host::host;

pub(super) mod viewstart;

pub(crate) const VIEW_ADDRESSES_OFFSET: u64 = leila_shader::emit::SLOT_STRIDES_COUNT as u64 * 4;
pub(crate) const VIEW_SIZES_OFFSET: u64 = leila_shader::emit::VIEW_SIZES_WORD as u64 * 4;

fn strides_wb(scratch_wb: impl FnOnce() -> bool) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| strides_wb_of(std::env::var("LEILA_STRIDES_WB").ok().as_deref(), scratch_wb))
}

fn strides_wb_of(set: Option<&str>, scratch_wb: impl FnOnce() -> bool) -> bool {
    set == Some("1") && scratch_wb()
}

#[cfg(test)]
mod strides_wb_tests {
    use super::strides_wb_of;

    #[test]
    fn the_strides_table_is_in_upload_memory_unless_asked_for() {
        for set in [None, Some("0"), Some("")] {
            assert!(!strides_wb_of(set, || true));
            assert!(!strides_wb_of(set, || false));
        }
        assert!(strides_wb_of(Some("1"), || true));
        assert!(!strides_wb_of(Some("1"), || false));
    }
}

fn raw_view_clamp() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_RAW_VIEW_CLAMP").is_none_or(|v| v != "0"))
}

struct Slots(Vec<std::sync::atomic::AtomicU64>);

impl Slots {
    fn new(count: usize) -> Self {
        let mut bits = Vec::new();
        bits.resize_with(count.div_ceil(64), Default::default);
        Slots(bits)
    }

    fn put(&self, slot: u32) {
        if let Some(bits) = self.0.get(slot as usize / 64) {
            let bit = 1u64 << (slot % 64);
            if bits.load(std::sync::atomic::Ordering::Acquire) & bit == 0 {
                bits.fetch_or(bit, std::sync::atomic::Ordering::AcqRel);
            }
        }
    }

    fn contains(&self, slot: u32) -> bool {
        self.0.get(slot as usize / 64).is_some_and(|bits| {
            bits.load(Ordering::Acquire) & (1 << (slot % 64)) != 0
        })
    }

    fn remove(&self, slot: u32) -> bool {
        use std::sync::atomic::Ordering::{AcqRel, Acquire};
        let bit = 1 << (slot % 64);
        self.0.get(slot as usize / 64).is_some_and(|bits| {
            bits.load(Acquire) & bit != 0 && bits.fetch_and(!bit, AcqRel) & bit != 0
        })
    }

    fn of(n: usize, mut bits: u64, out: &mut Vec<u32>, which: &impl Fn(u32) -> bool) {
        while bits != 0 {
            let slot = n as u32 * 64 + bits.trailing_zeros();
            bits &= bits - 1;
            if which(slot) {
                out.push(slot);
            }
        }
    }

    fn selected(&self, mask: u64, which: impl Fn(u32) -> bool) -> Vec<u32> {
        let mut out = Vec::new();
        for (n, bits) in self.0.iter().enumerate() {
            Self::of(n, bits.load(std::sync::atomic::Ordering::Acquire) & mask, &mut out, &which);
        }
        out
    }

    fn partition(&self, part: u32, parts: u32) -> Vec<u32> {
        if parts.is_power_of_two() && parts <= 64 && part < parts {
            let mask = (part..64).step_by(parts as usize).fold(0, |bits, i| bits | (1u64 << i));
            return self.selected(mask, |_| true);
        }
        self.selected(u64::MAX, |slot| slot % parts == part)
    }

    fn all(&self, which: impl Fn(u32) -> bool) -> Vec<u32> {
        self.selected(u64::MAX, which)
    }

    fn take(&self) -> Vec<u32> {
        use std::sync::atomic::Ordering::{AcqRel, Acquire};
        let mut out = Vec::new();
        for (n, bits) in self.0.iter().enumerate() {
            if bits.load(Acquire) != 0 {
                Self::of(n, bits.swap(0, AcqRel), &mut out, &|_| true);
            }
        }
        out
    }
}

struct Made {
    keys: Vec<std::sync::atomic::AtomicU64>,
    locks: [Mutex<()>; Self::LOCKS],
}

impl Made {
    const LOCKS: usize = 512;

    fn new(count: usize) -> Self {
        let mut keys = Vec::new();
        keys.resize_with(count, Default::default);
        Made { keys, locks: [const { Mutex::new(()) }; Self::LOCKS] }
    }

    fn lock(&self, index: u32) -> std::sync::MutexGuard<'_, ()> {
        self.locks[index as usize % Self::LOCKS].lock().unwrap_or_else(|e| e.into_inner())
    }

    fn try_lock(&self, index: u32) -> Option<std::sync::MutexGuard<'_, ()>> {
        match self.locks[index as usize % Self::LOCKS].try_lock() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    fn get(&self, index: u32) -> Option<u64> {
        Some(self.keys.get(index as usize)?.load(std::sync::atomic::Ordering::Acquire))
    }

    fn set(&self, index: u32, key: u64) {
        if let Some(k) = self.keys.get(index as usize) {
            k.store(key, std::sync::atomic::Ordering::Release);
        }
    }
}

static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(crate) struct HostHeap {
    id: u64,
    pub(crate) buffer_sweep: Mutex<crate::draw::BufferSweep>,
    pub(crate) buffer_frame: std::sync::atomic::AtomicU64,
    hurry: Hurry,
    pub(crate) heap: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    count: u32,
    dynamic: u32,
    sampler: bool,
    raw: u32,
    twins: Vec<std::sync::atomic::AtomicBool>,
    #[cfg(feature = "diagnostics")]
    written: Vec<std::sync::atomic::AtomicU32>,
    made: Made,
    quick: Vec<std::sync::atomic::AtomicU64>,
    stand: Vec<std::sync::atomic::AtomicU64>,
    stand_word: Vec<std::sync::atomic::AtomicU64>,
    copied: Mutex<Vec<u8>>,
    waiting: Mutex<std::collections::VecDeque<(u64, Vec<u32>)>>,
    away: Mutex<std::collections::HashMap<u32, (u64, u64)>>,
    gone_slots: Mutex<std::collections::HashSet<u32>>,
    kept: Box<[Mutex<Option<ID3D12Resource>>]>,
    next: Mutex<DynamicSlots>,
    free: std::sync::atomic::AtomicU32,
    strides: Option<(ID3D12Resource, u64, usize)>,
    published_strides: Slots,
    strides_wb: bool,
    addressed: Slots,
    buffers: Slots,
    changed: Slots,
    textures: Mutex<TextureQueue>,
    checking: Mutex<std::collections::HashSet<u32>>,
    marks: std::sync::Arc<QueueMarks>,
    slot_state: Box<[std::sync::atomic::AtomicU32]>,
    due_hints: [std::sync::atomic::AtomicUsize; 3],
    tabled: Vec<std::sync::atomic::AtomicU32>,
    table_read: Box<[std::sync::atomic::AtomicU32]>,
    placed: std::sync::Arc<Mutex<Spans>>,
    spanned: Slots,
    remap_cursor: Mutex<u64>,
    has_tlas_slots: std::sync::atomic::AtomicBool,
    tlas_slots: Mutex<std::collections::HashMap<u32, u64>>,
}

pub(crate) static SPANS_QUICK: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn spans_quick() -> bool {
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(on) = crate::ab::pick("LEILA_SPANS_QUICK") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SPANS_QUICK").is_none_or(|v| v != "0"))
}

static PLACED_SPANS: Mutex<Vec<std::sync::Weak<Mutex<Spans>>>> = Mutex::new(Vec::new());

pub(crate) fn next_start(start: u64, end: u64) -> Option<u64> {
    let heaps = PLACED_SPANS.lock().unwrap_or_else(|e| e.into_inner());
    heaps
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .filter_map(|spans| spans.lock().unwrap_or_else(|e| e.into_inner()).next_start(start, end))
        .min()
}

pub(crate) fn first_viewed(start: u64) -> Option<u32> {
    let heaps = PLACED_SPANS.lock().unwrap_or_else(|e| e.into_inner());
    heaps
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .filter_map(|spans| spans.lock().unwrap_or_else(|e| e.into_inner()).first_viewed(start))
        .min()
}

static RESHOWN: Mutex<Vec<u64>> = Mutex::new(Vec::new());

pub(crate) fn levels_changed(start: u64) {
    RESHOWN.lock().unwrap_or_else(|e| e.into_inner()).push(start);
}

pub(crate) fn levels_changed_after(start: u64) {
    let after = crate::host::submissions().0;
    RESHOWN_AFTER.lock().unwrap_or_else(|e| e.into_inner()).push((after, start));
}

static RESHOWN_AFTER: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

struct Flip {
    after: u64,
    heap: usize,
    index: u32,
    handle: u64,
    key: u64,
    late: Option<u64>,
    force: bool,
}

pub(crate) fn show_after() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SHOW_AFTER").is_some_and(|v| v != "0"))
}

pub(crate) fn show_new_later() -> bool {
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(on) = crate::ab::pick("LEILA_SHOW_NEW_LATER") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SHOW_NEW_LATER").is_some_and(|v| v == "1"))
}

static NEW_PENDING: std::sync::LazyLock<Mutex<std::collections::HashSet<(usize, u32, u64)>>> =
    std::sync::LazyLock::new(Default::default);

pub(crate) static NEW_LATER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn begun_before(view: &View) -> Option<u64> {
    let _describing = crate::descriptor::Describing::enter();
    let shader = match view {
        View::Placed(false, resource, _) if resource[0] != 1 => placed_texture(view)?,
        View::Shader(..) => view.clone(),
        _ => return None,
    };
    let View::Shader(resource, _) = shader else {
        return None;
    };
    let texture = crate::resource::host_resource(resource as crate::object::This)?;
    crate::pool::begun_before(texture)
}

static LATE: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

fn flip_requeue() -> bool {
    crate::toggled!("LEILA_FLIP_REQUEUE")
}

#[cfg(feature = "diagnostics")]
static BEFORE: Mutex<std::collections::BTreeMap<u32, (u64, u64, (u64, u64), &'static str)>> =
    Mutex::new(std::collections::BTreeMap::new());

#[cfg(feature = "diagnostics")]
fn note_before(index: u32, was: u64, by: &'static str) {
    if crate::book::on() {
        let entry = (was, crate::host::now_ms(), crate::host::submissions(), by);
        BEFORE.lock().unwrap_or_else(|e| e.into_inner()).insert(index, entry);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Neutral {
    Flat,
    Line,
    Volume,
    Cube,
}

pub(crate) fn neutral_all_kinds() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_NEUTRAL_ALL_KINDS").is_none_or(|v| v != "0"))
}

fn neutral_of(kind: Neutral) -> Option<&'static ID3D12Resource> {
    NEUTRALS[kind as usize].get_or_init(|| make_neutral(kind)).as_ref()
}

static NEUTRALS: [std::sync::OnceLock<Option<ID3D12Resource>>; 4] = [const { std::sync::OnceLock::new() }; 4];

fn is_neutral(raw: usize) -> bool {
    NEUTRALS
        .iter()
        .any(|n| n.get().and_then(Option::as_ref).is_some_and(|t| windows::core::Interface::as_raw(t) as usize == raw))
}

fn make_neutral(kind: Neutral) -> Option<ID3D12Resource> {
    let (dimension, depth_or_array) = match kind {
        Neutral::Flat => (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 1u16),
        Neutral::Line => (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 1),
        Neutral::Volume => (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 1),
        Neutral::Cube => (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 6),
    };
    let host = host()?;
    let device = &host.device;
    let (from, data) = host.upload_buffer(256)?;
    unsafe {
        std::ptr::write_bytes(data, 0x80, 256);
        let mut made: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: dimension,
                    Width: 1,
                    Height: 1,
                    DepthOrArraySize: depth_or_array,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut made,
            )
            .ok()?;
        let made = made?;
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() })
            .ok()?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).ok()?;
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None).ok()?;
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Width: 1,
                Height: 1,
                Depth: 1,
                RowPitch: 256,
            },
        };
        let source = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&from),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        let subresources = if dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(depth_or_array) };
        for sub in 0..subresources {
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&made),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
            };
            { let _m = crate::marks::copy(&*list, "ours: neutral texture"); list.CopyTextureRegion(&to, 0, 0, 0, &source, None); }
        }
        list.Close().ok()?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
        crate::host::before_send(&queue);
        queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&list).ok()?)]);
        queue.Signal(&fence, 1).ok()?;
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).ok()?;
        if kind != Neutral::Flat {
            tracing::info!("textures: gray stand-in made for {kind:?} views (LEILA_NEUTRAL_ALL_KINDS=0: a null view)");
        }
        Some(made)
    }
}

fn neutral_for(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<ID3D12Resource> {
    const TEXTURE1D: u32 = 2;
    const TEXTURE1D_ARRAY: u32 = 3;
    const TEXTURE2D: u32 = 4;
    const TEXTURE2D_ARRAY: u32 = 5;
    const TEXTURE3D: u32 = 8;
    const TEXTURECUBE: u32 = 9;
    const TEXTURECUBE_ARRAY: u32 = 10;
    let dimension = match view {
        View::Shader(_, Some(desc)) => desc[1],
        View::Placed(false, resource, desc) if resource[0] != 1 => desc[1],
        _ => 0,
    };
    let all = neutral_all_kinds();
    let srv = |dimension, anonymous| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: dimension,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: anonymous,
    };
    let (kind, desc) = match dimension {
        TEXTURE2D => (
            Neutral::Flat,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE2D,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
            ),
        ),
        TEXTURE2D_ARRAY => (
            Neutral::Flat,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_SRV { MipLevels: 1, ArraySize: 1, ..Default::default() },
                },
            ),
        ),
        TEXTURE1D if all => (
            Neutral::Line,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE1D,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture1D: D3D12_TEX1D_SRV { MipLevels: 1, ..Default::default() } },
            ),
        ),
        TEXTURE1D_ARRAY if all => (
            Neutral::Line,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE1DARRAY,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture1DArray: D3D12_TEX1D_ARRAY_SRV { MipLevels: 1, ArraySize: 1, ..Default::default() },
                },
            ),
        ),
        TEXTURE3D if all => (
            Neutral::Volume,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE3D,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture3D: D3D12_TEX3D_SRV { MipLevels: 1, ..Default::default() } },
            ),
        ),
        TEXTURECUBE if all => (
            Neutral::Cube,
            srv(
                D3D12_SRV_DIMENSION_TEXTURECUBE,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { TextureCube: D3D12_TEXCUBE_SRV { MipLevels: 1, ..Default::default() } },
            ),
        ),
        TEXTURECUBE_ARRAY if all => (
            Neutral::Cube,
            srv(
                D3D12_SRV_DIMENSION_TEXTURECUBEARRAY,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    TextureCubeArray: D3D12_TEXCUBE_ARRAY_SRV { MipLevels: 1, NumCubes: 1, ..Default::default() },
                },
            ),
        ),
        _ => {
            null_for(view, at);
            return None;
        }
    };
    let (Some(texture), Some(host)) = (neutral_of(kind), host()) else {
        null_for(view, at);
        return None;
    };
    unsafe { host.device.CreateShaderResourceView(texture, Some(&desc), at) };
    NEUTRAL_KINDS[kind as usize].fetch_add(1, Ordering::Relaxed);
    Some(texture.clone())
}

pub(crate) static NEUTRAL_KINDS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

static FLIPS: Mutex<Vec<Flip>> = Mutex::new(Vec::new());

pub(crate) struct PendingListFlip {
    id: u64,
    pub(crate) origin: (usize, u64),
    flip: Flip,
}

impl PendingListFlip {
    pub(crate) fn index(&self) -> u32 {
        self.flip.index
    }

    pub(crate) fn handle(&self) -> u64 {
        self.flip.handle
    }

    pub(crate) fn key(&self) -> u64 {
        self.flip.key
    }
}

static NEXT_PENDING_FLIP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static PENDING_LIST_FLIPS: Mutex<Vec<PendingListFlip>> = Mutex::new(Vec::new());
static PENDING_LIST_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn take_pending_list_flip(id: u64) -> Option<Flip> {
    if PENDING_LIST_COUNT.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return None;
    }
    let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
    let pos = pending.iter().position(|p| p.id == id)?;
    let entry = pending.swap_remove(pos);
    PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
    Some(entry.flip)
}

fn remove_pending_list_flip(id: u64) {
    let _ = take_pending_list_flip(id);
}

pub(crate) fn flip_now() {
    let _ = super::with_view_heap(HostHeap::texture_slots_flip);
}

pub(crate) static FLIPPED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn record_key(handle: u64) -> u64 {
    let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
    if tag == VIEW_TAG { u64::from(generation) << 32 | u64::from(i) } else { 0 }
}

static WAITING: Mutex<std::collections::BTreeMap<u64, u64>> = Mutex::new(std::collections::BTreeMap::new());

pub(crate) fn levels_waiting(start: u64) {
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).insert(start, crate::host::moment());
}

static SHORT: Mutex<(std::collections::BTreeSet<u64>, std::collections::BTreeMap<u64, u32>)> =
    Mutex::new((std::collections::BTreeSet::new(), std::collections::BTreeMap::new()));

const SHORT_IN_A_ROW: u32 = 8;

pub(crate) fn read_short(start: u64) {
    let mut short = SHORT.lock().unwrap_or_else(|e| e.into_inner());
    let times = short.1.entry(start).or_insert(0);
    *times += 1;
    if *times <= SHORT_IN_A_ROW {
        short.0.insert(start);
    }
}

pub(crate) fn read_all(start: u64) {
    let mut short = SHORT.lock().unwrap_or_else(|e| e.into_inner());
    if !short.1.is_empty() {
        short.1.remove(&start);
    }
}

#[derive(Default)]
pub(crate) struct Spans {
    rule: Rule,
    by_start: std::collections::BTreeMap<u64, (u64, std::collections::BTreeSet<u32>)>,
    by_slot: std::collections::HashMap<u32, u64, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    first: std::collections::HashMap<u32, (u32, u64), std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    sizes: std::collections::HashMap<[u32; 14], Option<u64>, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Rule {
    #[default]
    Start,
    Overlap,
    Never,
}

const HEAD: u64 = 4096;

fn heads_meet(a: u64, a_end: u64, b: u64, b_end: u64) -> bool {
    let (low, low_end, high) = if a <= b { (a, a_end, b) } else { (b, b_end, a) };
    high < low.saturating_add(HEAD.min(low_end.saturating_sub(low)))
}

impl Spans {
    fn bytes(&mut self, desc: &[u32; 14]) -> Option<u64> {
        if let Some(&known) = self.sizes.get(desc) {
            return known;
        }
        let bytes = crate::resource::placed_bytes(desc);
        self.sizes.insert(*desc, bytes);
        bytes
    }

    fn overlapping(&self, start: u64, end: u64) -> Vec<u64> {
        let before = self
            .by_start
            .range(..start)
            .next_back()
            .filter(|(_, span)| span.0 > start)
            .map(|(at, _)| *at);
        before.into_iter().chain(self.by_start.range(start..end).map(|(at, _)| *at)).collect()
    }

    fn note(&mut self, index: u32, start: u64, end: u64, newer: bool) -> Vec<u32> {
        let same = |span: Option<&(u64, std::collections::BTreeSet<u32>)>| span.is_some_and(|s| s.0 == end);
        if self.by_slot.get(&index) == Some(&start) && same(self.by_start.get(&start)) {
            return Vec::new();
        }
        self.forget(index);
        if end <= start || start == 0 {
            return Vec::new();
        }
        let rule = self.rule;
        let clashing: Vec<u64> = match rule {
            Rule::Start => self
                .by_start
                .range(start.saturating_sub(HEAD - 1)..start.saturating_add(HEAD))
                .filter(|&(&at, span)| heads_meet(at, span.0, start, end))
                .map(|(at, _)| *at)
                .collect(),
            Rule::Overlap | Rule::Never => self.overlapping(start, end),
        };
        let mut stale = Vec::new();
        for at in clashing {
            if at == start && same(self.by_start.get(&at)) {
                continue;
            }
            if !newer || rule == Rule::Never {
                return stale;
            }
            if let Some((old_end, slots)) = self.by_start.remove(&at) {
                static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 48 {
                    tracing::info!(
                        slot = index,
                        start = format_args!("{start:#x}"),
                        end = format_args!("{end:#x}"),
                        stale_start = format_args!("{at:#x}"),
                        stale_end = format_args!("{old_end:#x}"),
                        stale_slots = slots.len(),
                        rule = ?rule,
                        "a placed texture view makes older views of other memory stale"
                    );
                }
                for slot in slots {
                    self.by_slot.remove(&slot);
                    stale.push(slot);
                }
            }
        }
        self.by_start.entry(start).or_insert_with(|| (end, Default::default())).1.insert(index);
        self.by_slot.insert(index, start);
        stale
    }

    fn shows(&mut self, index: u32, first: u32, end: u64) {
        self.first.insert(index, (first, end));
    }

    fn reaches(&self, index: u32, start: u64) -> bool {
        self.first.get(&index).is_none_or(|&(_, end)| end > start)
    }

    fn first_viewed(&self, start: u64) -> Option<u32> {
        self.by_start.get(&start)?.1.iter().filter_map(|slot| self.first.get(slot)).map(|&(first, _)| first).min()
    }

    fn next_start(&self, start: u64, end: u64) -> Option<u64> {
        self.by_start.range(start.saturating_add(HEAD)..end).next().map(|(at, _)| *at)
    }

    fn slots_at(&self, start: u64) -> Vec<u32> {
        self.by_start.get(&start).map(|span| span.1.iter().copied().collect()).unwrap_or_default()
    }

    fn forget(&mut self, index: u32) {
        self.first.remove(&index);
        let Some(start) = self.by_slot.remove(&index) else {
            return;
        };
        if let Some(span) = self.by_start.get_mut(&start) {
            span.1.remove(&index);
            if span.1.is_empty() {
                self.by_start.remove(&start);
            }
        }
    }

    fn slots_in(&self, start: u64, end: u64) -> Vec<u32> {
        self.overlapping(start, end)
            .iter()
            .filter_map(|at| self.by_start.get(at))
            .flat_map(|span| span.1.iter().copied())
            .filter(|&slot| self.reaches(slot, start))
            .collect()
    }

    fn slots_holding(&self, start: u64, end: u64) -> Vec<u32> {
        if end <= start {
            return Vec::new();
        }
        let before = if self.by_start.contains_key(&start) {
            None
        } else {
            self.by_start.range(..start).next_back().filter(|(_, span)| span.0 > start).map(|(_, span)| span)
        };
        before
            .into_iter()
            .chain(self.by_start.range(start..end).map(|(_, span)| span))
            .flat_map(|span| span.1.iter().copied())
            .filter(|&slot| self.reaches(slot, start))
            .collect()
    }
}

static PAGE_WRITTEN: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
static BAKE_PAGE_WRITTEN: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

pub(crate) static PAGE_WRITES: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

const PAGE_WRITE_AFTER: u64 = 2;

pub(crate) fn page_written(at: usize, len: usize) {
    crate::heap_hooks::changed(at, len);
    use std::sync::atomic::Ordering::Relaxed;
    const MOST: usize = 1 << 15;
    let (start, end) = (at as u64, at.saturating_add(len) as u64);
    if end <= SPANNED[0].load(Relaxed) || start >= SPANNED[1].load(Relaxed) {
        return;
    }
    let mut ranges = PAGE_WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    PAGE_WRITES[0].fetch_add(1, Relaxed);
    if let Some(last) = ranges.last_mut()
        && last.1 == start
    {
        last.1 = end;
        return;
    }
    if ranges.len() >= MOST {
        PAGE_WRITES[1].fetch_add(ranges.len() as u64, Relaxed);
        ranges.clear();
    }
    ranges.push((start, end));
}

static REMAPPED: Mutex<RemapQueue> = Mutex::new(RemapQueue::new());
const REMAP_LIMIT: usize = 1 << 15;

struct RemapQueue {
    ranges: VecDeque<(u64, (u64, u64))>,
    latest: u64,
    evicted: u64,
    published: u64,
    compact_after: u64,
    #[cfg(test)]
    compactions: usize,
}

impl RemapQueue {
    const fn new() -> Self {
        Self {
            ranges: VecDeque::new(),
            latest: 0,
            evicted: 0,
            published: 0,
            compact_after: 0,
            #[cfg(test)]
            compactions: 0,
        }
    }

    fn record(&mut self, start: u64, end: u64, limit: usize) -> bool {
        self.latest += 1;
        if limit == 0 {
            self.evicted = self.latest;
            return true;
        }
        if let Some((sequence, (last_start, last_end))) = self.ranges.back_mut()
            && *sequence > self.published
            && start <= *last_end
            && end >= *last_start
        {
            *sequence = self.latest;
            *last_start = (*last_start).min(start);
            *last_end = (*last_end).max(end);
            return false;
        }
        if self.ranges.len() == limit {
            if self.latest >= self.compact_after {
                let first_unpub = self.ranges.partition_point(|(seq, _)| *seq <= self.published);
                let unpub_len = self.ranges.len() - first_unpub;
                if unpub_len >= 2 {
                    #[cfg(test)]
                    {
                        self.compactions += 1;
                    }
                    let mut unpub: Vec<(u64, u64)> = Vec::with_capacity(unpub_len + 1);
                    for (_, range) in self.ranges.drain(first_unpub..) {
                        unpub.push(range);
                    }
                    unpub.push((start, end));
                    join(&mut unpub);
                    let needed = first_unpub + unpub.len();
                    let mut overflow = false;
                    if needed > limit {
                        let drop_n = needed - limit;
                        for _ in 0..drop_n.min(self.ranges.len()) {
                            self.evicted = self.evicted.max(self.ranges.pop_front().unwrap().0);
                            overflow = true;
                        }
                        let room = limit.saturating_sub(self.ranges.len());
                        if unpub.len() > room {
                            self.evicted = self.latest;
                            overflow = true;
                            let keep_from = unpub.len() - room;
                            unpub.drain(..keep_from);
                        }
                    }
                    if overflow || unpub.len() * 4 > unpub_len * 3 {
                        let cooldown = unpub.len().max(2) as u64;
                        self.compact_after = self.latest.saturating_add(cooldown);
                    } else {
                        self.compact_after = 0;
                    }
                    for range in unpub {
                        self.ranges.push_back((self.latest, range));
                    }
                    return overflow;
                }
            }
            self.evicted = self.evicted.max(self.ranges.pop_front().unwrap().0);
            self.ranges.push_back((self.latest, (start, end)));
            return true;
        }
        self.ranges.push_back((self.latest, (start, end)));
        false
    }

    fn snapshot(&mut self, cursor: u64) -> Option<Vec<(u64, u64)>> {
        self.published = self.latest;
        self.compact_after = 0;
        if cursor < self.evicted {
            return None;
        }
        let first = self.ranges.partition_point(|(sequence, _)| *sequence <= cursor);
        Some(self.ranges.iter().skip(first).map(|&(_, range)| range).collect())
    }
}

static SPANNED: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new(u64::MAX),
    std::sync::atomic::AtomicU64::new(0),
];

pub(crate) static STALE: [std::sync::atomic::AtomicU64; 5] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 5];

pub(crate) static GONE_NEUTRAL: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn gone_neutral_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_GONE_NEUTRAL").is_none_or(|v| v != "0"))
}

fn stale_rule() -> Rule {
    static RULE: std::sync::OnceLock<Rule> = std::sync::OnceLock::new();
    *RULE.get_or_init(|| match std::env::var("LEILA_STALE_TEXTURES").as_deref() {
        Ok("0") => Rule::Never,
        Ok("overlap") => Rule::Overlap,
        _ => Rule::Start,
    })
}

pub(crate) fn remapped(at: usize, len: usize) {
    let kept = GATHERED.with_borrow_mut(|kept| match kept {
        Some(kept) => {
            kept.push((at, len));
            true
        }
        None => false,
    });
    if kept {
        crate::heap_hooks::changed(at, len);
        return;
    }
    remapped_ranges([(at, len)]);
}

thread_local! {
    static GATHERED: std::cell::RefCell<Option<Vec<(usize, usize)>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn remapped_gathered<R>(f: impl FnOnce() -> R) -> R {
    struct Flush;
    impl Drop for Flush {
        fn drop(&mut self) {
            if let Some(kept) = GATHERED.with_borrow_mut(Option::take) {
                record_ranges(kept);
            }
        }
    }
    if GATHERED.with_borrow(Option::is_some) {
        return f();
    }
    GATHERED.with_borrow_mut(|kept| *kept = Some(Vec::new()));
    let _flush = Flush;
    f()
}

pub(crate) fn remapped_ranges(spans: impl IntoIterator<Item = (usize, usize)>) {
    let spans = spans.into_iter().inspect(|&(at, len)| {
        crate::heap_hooks::changed(at, len);
    });
    record_ranges(spans);
}

fn record_ranges(spans: impl IntoIterator<Item = (usize, usize)>) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut ranges = None;
    for (at, len) in spans {
        let (start, end) = (at as u64, at.saturating_add(len) as u64);
        if end <= SPANNED[0].load(Relaxed) || start >= SPANNED[1].load(Relaxed) {
            continue;
        }
        let ranges = ranges.get_or_insert_with(|| REMAPPED.lock().unwrap_or_else(|e| e.into_inner()));
        STALE[1].fetch_add(1, Relaxed);
        if ranges.record(start, end, REMAP_LIMIT) {
            STALE[2].fetch_add(1, Relaxed);
        }
    }
}

fn join(ranges: &mut Vec<(u64, u64)>) {
    ranges.sort_unstable();
    ranges.dedup_by(|next, last| {
        if next.0 > last.1 {
            return false;
        }
        last.1 = last.1.max(next.1);
        true
    });
}

const TABLED_FRAMES: u64 = 240;

const TABLED_GRACE: u64 = 8;

const COPIED_FRAMES: u32 = 8;

const COPIED_GRACE: u64 = 4;

const TABLED_READ: u32 = 1 << 31;

pub(crate) fn seen_since(stamp: u32, cutoff: u64, frame: u64) -> bool {
    let stamp = stamp & !TABLED_READ;
    if stamp == 0 {
        return false;
    }
    let mask = !TABLED_READ;
    let now = (frame as u32).wrapping_add(1) & mask;
    let cut = (cutoff as u32).wrapping_add(1) & mask;
    let age = now.wrapping_sub(stamp) & mask;
    let limit = now.wrapping_sub(cut) & mask;
    age < limit
}

pub(crate) static TABLED_WRITES: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn tabled_out() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_TABLED_TEXTURES").is_none_or(|v| v != "1"))
}

pub(crate) fn tabled_reread() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_TABLED_REREAD").is_some_and(|v| v == "1"))
}

type FastMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<crate::host::AddressHash>>;

const FLAG_CHECKED: u8 = 1 << 0;
const FLAG_MAPPED: u8 = 1 << 1;
const FLAG_SOON: u8 = 1 << 2;
const NO_CHECKED: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    due: u64,
    written: u64,
    write: u64,
    index: u32,
    looks: u8,
    flags: u8,
}

const _: () = assert!(std::mem::size_of::<Entry>() == 32);

static HELD_HEAPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(crate) fn any_held_textures() -> bool {
    HELD_HEAPS.load(std::sync::atomic::Ordering::Acquire) > 0
}

#[derive(Default)]
pub(crate) struct QueueMarks {
    slots: Box<[std::sync::atomic::AtomicU64]>,
    writes: std::sync::atomic::AtomicU64,
    has_held: std::sync::atomic::AtomicBool,
}

impl QueueMarks {
    fn new(count: usize) -> Self {
        QueueMarks {
            slots: (0..count).map(|_| std::sync::atomic::AtomicU64::new(0)).collect(),
            writes: std::sync::atomic::AtomicU64::new(0),
            has_held: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn set(&self, index: u32, write: u64) {
        if let Some(mark) = self.slots.get(index as usize) {
            mark.store(write, std::sync::atomic::Ordering::Release);
        }
    }

    fn get(&self, index: u32) -> Option<u64> {
        Some(self.slots.get(index as usize)?.load(std::sync::atomic::Ordering::Acquire))
    }

    fn note_write(&self, write: u64) {
        self.writes.store(write, std::sync::atomic::Ordering::Release);
    }

    fn writes(&self) -> u64 {
        self.writes.load(std::sync::atomic::Ordering::Acquire)
    }

    fn set_held(&self, held: bool) {
        toggle_held_counter(&self.has_held, &HELD_HEAPS, held);
    }

    fn has_held(&self) -> bool {
        self.has_held.load(std::sync::atomic::Ordering::Acquire)
    }
}

fn toggle_held_counter(
    flag: &std::sync::atomic::AtomicBool,
    counter: &std::sync::atomic::AtomicUsize,
    held: bool,
) {
    let prev = flag.swap(held, std::sync::atomic::Ordering::AcqRel);
    if prev != held {
        if held {
            counter.fetch_add(1, std::sync::atomic::Ordering::Release);
        } else {
            counter.fetch_sub(1, std::sync::atomic::Ordering::Release);
        }
    }
}

impl Drop for QueueMarks {
    fn drop(&mut self) {
        if *self.has_held.get_mut() {
            HELD_HEAPS.fetch_sub(1, std::sync::atomic::Ordering::Release);
        }
    }
}

fn queue_marks() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_QUEUE_MARKS").is_none_or(|v| v != "0"))
}

fn not_taken(site: usize) {
    use super::queue_site::COUNT;
    const BATCH: u32 = 64;
    thread_local! {
        static NOT_TAKEN: std::cell::Cell<[u32; COUNT]> = const { std::cell::Cell::new([0; COUNT]) };
    }
    NOT_TAKEN.with(|n| {
        let mut counts = n.get();
        counts[site] += 1;
        if counts[site] >= BATCH {
            super::QUEUE_LOCK[3][site].fetch_add(u64::from(counts[site]), std::sync::atomic::Ordering::Relaxed);
            counts[site] = 0;
        }
        n.set(counts);
    });
}

pub(crate) fn queue_host_textures() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_QUEUE_HOST_TEXTURES").is_none_or(|v| v != "0"))
}

pub(crate) static HOST_TEXTURES_LEFT_OUT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn host_texture_left_out() {
    const BATCH: u32 = 64;
    thread_local! {
        static N: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    N.with(|n| {
        let now = n.get() + 1;
        if now >= BATCH {
            HOST_TEXTURES_LEFT_OUT.fetch_add(u64::from(now), std::sync::atomic::Ordering::Relaxed);
            n.set(0);
        } else {
            n.set(now);
        }
    });
}

pub(crate) fn due_index() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_DUE_INDEX"))
}

#[inline]
fn entry_census_kind(e: &Entry) -> Option<usize> {
    if e.flags & FLAG_MAPPED != 0 {
        Some(1)
    } else if e.flags & FLAG_CHECKED != 0 {
        Some(2)
    } else if e.looks > 0 {
        Some(0)
    } else {
        None
    }
}

const CENSUS: usize = 9;

#[inline]
fn count_late(c: &mut [u64; CENSUS], e: &Entry) {
    if e.flags & (FLAG_CHECKED | FLAG_MAPPED) == 0 {
        c[if e.looks > 0 { 7 } else { 6 }] += 1;
    }
}

#[derive(Default)]
struct DueBuckets {
    by_due: std::collections::BTreeMap<u64, Vec<Entry>>,
    by_slot: FastMap<u32, (u64, u32)>,
    len: usize,
    counts: [u64; 3],
    spare: Option<Vec<Entry>>,
}

impl DueBuckets {
    const MAX_SPARE_CAP: usize = 8192;

    #[inline]
    fn add_count(&mut self, e: &Entry) {
        if let Some(k) = entry_census_kind(e) {
            self.counts[k] += 1;
        }
    }

    #[inline]
    fn sub_count(&mut self, e: &Entry) {
        if let Some(k) = entry_census_kind(e) {
            self.counts[k] -= 1;
        }
    }

    fn recycle_bucket(&mut self, mut bucket: Vec<Entry>) {
        if bucket.capacity() > 0 && bucket.capacity() <= Self::MAX_SPARE_CAP {
            bucket.clear();
            let replace = self.spare.as_ref().is_none_or(|cur| bucket.capacity() > cur.capacity());
            if replace {
                self.spare = Some(bucket);
            }
        }
    }

    fn push_into_due(&mut self, due: u64, entry: Entry) {
        let index = entry.index;
        let spare = &mut self.spare;
        let bucket = self
            .by_due
            .entry(due)
            .or_insert_with(|| spare.take().unwrap_or_default());
        let pos = bucket.len() as u32;
        bucket.push(entry);
        self.by_slot.insert(index, (due, pos));
    }

    fn remove_from_due(&mut self, due: u64, pos: u32) -> Entry {
        let bucket = self.by_due.get_mut(&due).expect("by_slot points to existing due bucket");
        let removed = bucket.swap_remove(pos as usize);
        if let Some(moved) = bucket.get(pos as usize) {
            self.by_slot.insert(moved.index, (due, pos));
        }
        if bucket.is_empty()
            && let Some(empty) = self.by_due.remove(&due)
        {
            self.recycle_bucket(empty);
        }
        removed
    }

    fn entry(&self, index: u32) -> Option<&Entry> {
        let &(due, pos) = self.by_slot.get(&index)?;
        Some(&self.by_due.get(&due)?[pos as usize])
    }

    fn contains(&self, index: u32) -> bool {
        self.by_slot.contains_key(&index)
    }

    fn has_same(&self, index: u32, write: u64) -> bool {
        self.entry(index).is_some_and(|e| e.write == write)
    }

    fn put(&mut self, index: u32, entry: Entry) -> u8 {
        debug_assert_eq!(entry.index, index);
        if let Some(&(old_due, old_pos)) = self.by_slot.get(&index) {
            if old_due == entry.due {
                let old = {
                    let bucket = self.by_due.get_mut(&old_due).expect("by_slot points to due bucket");
                    std::mem::replace(&mut bucket[old_pos as usize], entry)
                };
                self.sub_count(&old);
                self.add_count(&entry);
                old.flags
            } else {
                let old = self.remove_from_due(old_due, old_pos);
                self.sub_count(&old);
                self.push_into_due(entry.due, entry);
                self.add_count(&entry);
                old.flags
            }
        } else {
            self.push_into_due(entry.due, entry);
            self.len += 1;
            self.add_count(&entry);
            0
        }
    }

    fn take_out(&mut self, index: u32) -> Option<Entry> {
        let (due, pos) = self.by_slot.remove(&index)?;
        let removed = self.remove_from_due(due, pos);
        debug_assert_eq!(removed.index, index);
        self.len -= 1;
        self.sub_count(&removed);
        Some(removed)
    }

    fn update_same(&mut self, index: u32, write: u64, f: impl FnOnce(&mut Entry)) -> bool {
        let Some(&(old_due, pos)) = self.by_slot.get(&index) else {
            return false;
        };
        let (old_kind, new_kind, new_due) = {
            let bucket = self.by_due.get_mut(&old_due).expect("by_slot points to due bucket");
            let e = &mut bucket[pos as usize];
            if e.write != write {
                return false;
            }
            let old_kind = entry_census_kind(e);
            f(e);
            (old_kind, entry_census_kind(e), e.due)
        };
        if old_kind != new_kind {
            if let Some(k) = old_kind {
                self.counts[k] -= 1;
            }
            if let Some(k) = new_kind {
                self.counts[k] += 1;
            }
        }
        if new_due != old_due {
            let moved = self.remove_from_due(old_due, pos);
            self.push_into_due(new_due, moved);
        }
        true
    }

    fn collect_due_and_census(
        &self,
        frame: u64,
        checked_map: &FastMap<u32, Checked>,
        held: &FastMap<u32, u64>,
        due: &mut Due,
        bench: bool,
        mut sampled_wake: impl FnMut(u32) -> bool,
    ) -> [u64; CENSUS] {
        let mut c = [self.len as u64, 0, self.counts[0], self.counts[1], 0, self.counts[2], 0, 0, 0];
        let mut push_entry = |e: &Entry| {
            let mapped = e.flags & FLAG_MAPPED != 0;
            let again = e.flags & FLAG_CHECKED != 0;
            c[1] += 1;
            if !again {
                c[4] = c[4].max(frame.saturating_sub(e.written));
            }
            if bench {
                count_late(&mut c, e);
            }
            if e.looks > 0 || mapped || e.flags & FLAG_SOON != 0 {
                let checked_pos = if again {
                    if let Some(&checked) = checked_map.get(&e.index) {
                        let pos = due.checked.len() as u32;
                        due.checked.push(checked);
                        pos
                    } else {
                        NO_CHECKED
                    }
                } else {
                    NO_CHECKED
                };
                due.again.push((e.index, e.write, checked_pos));
            } else {
                due.fresh.push((e.index, e.write));
            }
        };
        for (_, bucket) in self.by_due.range(..=frame) {
            for e in bucket {
                push_entry(e);
            }
        }
        let mut held_now = 0;
        for (&index, &write) in held {
            if let Some(e) = self.entry(index)
                && e.write == write
                && e.due > frame
            {
                if sampled_wake(index) {
                    push_entry(e);
                } else {
                    held_now += 1;
                }
            }
        }
        if bench {
            c[8] = held_now;
        }
        c
    }

    fn census(&self, frame: u64, bench: bool) -> [u64; CENSUS] {
        let mut c = [self.len as u64, 0, self.counts[0], self.counts[1], 0, self.counts[2], 0, 0, 0];
        for (_, bucket) in self.by_due.range(..=frame) {
            c[1] += bucket.len() as u64;
            for e in bucket {
                if e.flags & FLAG_CHECKED == 0 {
                    c[4] = c[4].max(frame.saturating_sub(e.written));
                }
                if bench {
                    count_late(&mut c, e);
                }
            }
        }
        c
    }

    fn all_due(&self, frame: u64) -> Vec<(u32, bool)> {
        let mut out = Vec::new();
        for (_, bucket) in self.by_due.range(..=frame) {
            out.reserve(bucket.len());
            for e in bucket {
                out.push((e.index, e.flags & (FLAG_MAPPED | FLAG_CHECKED) != 0));
            }
        }
        out
    }
}

#[derive(Default)]
pub(crate) struct TextureQueue {
    entries: Vec<Entry>,
    by_slot: FastMap<u32, u32>,
    due_buckets: Option<DueBuckets>,
    checked: FastMap<u32, Checked>,
    mapped: FastMap<u32, u64>,
    held: FastMap<u32, u64>,
    writes: u64,
    marks: std::sync::Arc<QueueMarks>,
}

impl TextureQueue {
    #[cfg(test)]
    fn with_marks(marks: std::sync::Arc<QueueMarks>) -> Self {
        Self::with_marks_and_index(marks, false)
    }

    fn with_marks_and_index(marks: std::sync::Arc<QueueMarks>, indexed: bool) -> Self {
        TextureQueue {
            marks,
            due_buckets: indexed.then(DueBuckets::default),
            ..Default::default()
        }
    }

    fn entry(&self, index: u32) -> Option<&Entry> {
        if let Some(buckets) = &self.due_buckets {
            return buckets.entry(index);
        }
        let &pos = self.by_slot.get(&index)?;
        Some(&self.entries[pos as usize])
    }

    fn contains(&self, index: u32) -> bool {
        if let Some(buckets) = &self.due_buckets {
            buckets.contains(index)
        } else {
            self.by_slot.contains_key(&index)
        }
    }

    fn put(&mut self, index: u32, entry: Entry) {
        debug_assert_eq!(entry.index, index);
        debug_assert_eq!(entry.flags, 0);
        self.marks.set(index, entry.write);
        if let Some(buckets) = &mut self.due_buckets {
            let old_flags = buckets.put(index, entry);
            if old_flags & FLAG_CHECKED != 0 {
                self.checked.remove(&index);
            }
            if old_flags & FLAG_MAPPED != 0 {
                self.mapped.remove(&index);
            }
            return;
        }
        if let Some(&pos) = self.by_slot.get(&index) {
            let slot = &mut self.entries[pos as usize];
            let old_flags = slot.flags;
            *slot = entry;
            if old_flags & FLAG_CHECKED != 0 {
                self.checked.remove(&index);
            }
            if old_flags & FLAG_MAPPED != 0 {
                self.mapped.remove(&index);
            }
        } else {
            let pos = self.entries.len() as u32;
            self.entries.push(entry);
            self.by_slot.insert(index, pos);
        }
    }

    fn take_out(&mut self, index: u32) -> bool {
        let removed = if let Some(buckets) = &mut self.due_buckets {
            let Some(removed) = buckets.take_out(index) else {
                return false;
            };
            removed
        } else {
            let Some(pos) = self.by_slot.remove(&index) else {
                return false;
            };
            let removed = self.entries.swap_remove(pos as usize);
            debug_assert_eq!(removed.index, index);
            if let Some(moved) = self.entries.get(pos as usize) {
                self.by_slot.insert(moved.index, pos);
            }
            removed
        };
        if removed.flags & FLAG_CHECKED != 0 {
            self.checked.remove(&index);
        }
        if removed.flags & FLAG_MAPPED != 0 {
            self.mapped.remove(&index);
        }
        self.marks.set(index, 0);
        true
    }

    fn written(&mut self, index: u32, frame: u64, due: u64, seen: bool) {
        let _ = self.written_returning(index, frame, due, seen);
    }

    fn written_returning(&mut self, index: u32, frame: u64, due: u64, seen: bool) -> Option<u64> {
        if seen && self.contains(index) {
            return None;
        }
        self.writes += 1;
        let write = self.writes;
        self.marks.note_write(write);
        self.put(index, Entry { due, written: frame, write, index, looks: 0, flags: 0 });
        Some(write)
    }

    fn remove(&mut self, index: u32) {
        self.take_out(index);
    }

    #[cfg(test)]
    fn due(&self, frame: u64, max: usize) -> Vec<(u32, u64)> {
        let (due, _) = self.due_and_census(frame);
        due.order(max)
    }

    fn collect_due_and_census(&self, frame: u64, due: &mut Due, bench: bool) -> [u64; CENSUS] {
        self.collect_due_and_census_with(frame, due, bench, |index| {
            crate::sampled::sampled_lately(index, 30) == Some(true)
        })
    }

    fn collect_due_and_census_with(
        &self,
        frame: u64,
        due: &mut Due,
        bench: bool,
        mut sampled_wake: impl FnMut(u32) -> bool,
    ) -> [u64; CENSUS] {
        if let Some(buckets) = &self.due_buckets {
            return buckets.collect_due_and_census(frame, &self.checked, &self.held, due, bench, sampled_wake);
        }
        let mut c = [self.entries.len() as u64, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut woken = 0;
        for e in &self.entries {
            let mapped = e.flags & FLAG_MAPPED != 0;
            let again = e.flags & FLAG_CHECKED != 0;
            if mapped {
                c[3] += 1;
            } else if again {
                c[5] += 1;
            } else if e.looks > 0 {
                c[2] += 1;
            }
            let wake = e.due > frame
                && self.held.get(&e.index) == Some(&e.write)
                && sampled_wake(e.index);
            if e.due <= frame || wake {
                c[1] += 1;
                if !again {
                    c[4] = c[4].max(frame.saturating_sub(e.written));
                }
                if bench {
                    count_late(&mut c, e);
                    woken += u64::from(wake);
                }
                if e.looks > 0 || mapped || e.flags & FLAG_SOON != 0 {
                    let checked_pos = if again {
                        if let Some(&checked) = self.checked.get(&e.index) {
                            let pos = due.checked.len() as u32;
                            due.checked.push(checked);
                            pos
                        } else {
                            NO_CHECKED
                        }
                    } else {
                        NO_CHECKED
                    };
                    due.again.push((e.index, e.write, checked_pos));
                } else {
                    due.fresh.push((e.index, e.write));
                }
            }
        }
        if bench {
            c[8] = self.held_now(frame).saturating_sub(woken);
        }
        c
    }

    #[cfg(test)]
    fn due_and_census(&self, frame: u64) -> (Due, [u64; CENSUS]) {
        let mut due = Due::default();
        let c = self.collect_due_and_census(frame, &mut due, true);
        (due, c)
    }

    fn held_now(&self, frame: u64) -> u64 {
        let still = |(&index, &write): (&u32, &u64)| {
            self.entry(index).is_some_and(|e| e.write == write && e.due > frame)
        };
        self.held.iter().filter(|&h| still(h)).count() as u64
    }

    fn all_due(&self, frame: u64) -> Vec<(u32, bool)> {
        if let Some(buckets) = &self.due_buckets {
            return buckets.all_due(frame);
        }
        self.entries
            .iter()
            .filter(|e| e.due <= frame)
            .map(|e| (e.index, e.flags & (FLAG_MAPPED | FLAG_CHECKED) != 0))
            .collect()
    }

    fn was_uploaded(&self, index: u32) -> bool {
        self.entry(index).is_none_or(|e| e.flags & (FLAG_MAPPED | FLAG_CHECKED) != 0)
    }

    #[cfg(feature = "diagnostics")]
    fn slot_state(&self, index: u32, frame: u64) -> String {
        match self.entry(index) {
            None => "not queued".into(),
            Some(e) => format!(
                "queued due={} written@{} looks={} part_mapped={} recheck={}",
                if e.due <= frame { "now".to_string() } else { format!("@{}", e.due) },
                e.written,
                e.looks,
                self.mapped(index),
                e.flags & FLAG_CHECKED != 0
            ),
        }
    }
}

pub(crate) type Checked = (u64, u64, u64, u8, u64);

pub(crate) struct TextureRecheck<'a> {
    checking: &'a Mutex<std::collections::HashSet<u32>>,
    index: u32,
}

impl Drop for TextureRecheck<'_> {
    fn drop(&mut self) {
        self.checking.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.index);
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Told {
    Done(Option<(u64, u64)>),
    Recheck(u64, (u64, u64), u64, u8, u64),
    Later(u64, u64),
    Held(u64),
}

#[derive(Default)]
struct Due {
    again: Vec<(u32, u64, u32)>,
    fresh: Vec<(u32, u64)>,
    checked: Vec<Checked>,
}

const _: () = assert!(std::mem::size_of::<(u32, u64, u32)>() == 16);
const _: () = assert!(std::mem::size_of::<(u32, u64)>() == 16);

impl Due {
    fn with_capacity(again: usize, fresh: usize, checked: usize) -> Self {
        Due {
            again: Vec::with_capacity(again),
            fresh: Vec::with_capacity(fresh),
            checked: Vec::with_capacity(checked),
        }
    }

    #[cfg(test)]
    fn order(self, max: usize) -> Vec<(u32, u64)> {
        self.ordered(max).0
    }

    fn ordered(self, max: usize) -> (Vec<(u32, u64)>, Vec<Option<Checked>>) {
        let rechecks = if crate::resource::tex_residency_two() { recheck_share(max) } else { 0 };
        self.ordered_with(max, rechecks, |index| crate::sampled::sampled_lately(index, 60) == Some(true))
    }

    fn ordered_with(
        self,
        max: usize,
        rechecks: usize,
        mut hot_slot: impl FnMut(u32) -> bool,
    ) -> (Vec<(u32, u64)>, Vec<Option<Checked>>) {
        if max == 0 {
            return (Vec::new(), Vec::new());
        }
        let Due { mut again, mut fresh, checked } = self;
        let cap = (again.len() + fresh.len()).min(max);
        let mut order: Vec<(u32, u64)> = Vec::with_capacity(cap);
        let mut known: Vec<Option<Checked>> = Vec::with_capacity(cap);

        let rechecks = rechecks.min(max);
        if rechecks > 0 && again.iter().any(|e| e.2 != NO_CHECKED) {
            let (mut checks, rest): (Vec<_>, Vec<_>) = again.into_iter().partition(|e| e.2 != NO_CHECKED);
            again = rest;
            if checks.len() > rechecks {
                checks.select_nth_unstable_by_key(rechecks, |e| e.1);
                again.extend(checks.drain(rechecks..));
            }
            checks.sort_unstable_by_key(|e| e.1);
            for &(index, write, checked_pos) in &checks {
                order.push((index, write));
                known.push(Some(checked[checked_pos as usize]));
            }
        }

        let mut hot = Vec::new();
        fresh.retain(|&(index, write)| {
            if hot_slot(index) {
                hot.push((index, write));
                false
            } else {
                true
            }
        });
        again.retain(|&(index, write, checked_pos)| {
            if checked_pos == NO_CHECKED && hot_slot(index) {
                hot.push((index, write));
                false
            } else {
                true
            }
        });
        if !hot.is_empty() {
            let room = max - order.len();
            if hot.len() > room {
                hot.select_nth_unstable_by_key(room, |e| std::cmp::Reverse(e.1));
                hot.truncate(room);
            }
            hot.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
            order.extend(hot);
            known.resize(order.len(), None);
        }

        let need = max - order.len();
        if need > 0 && !again.is_empty() {
            if again.len() > need {
                again.select_nth_unstable_by_key(need, |e| std::cmp::Reverse(e.1));
                again.truncate(need);
            }
            again.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
            for &(index, write, checked_pos) in &again {
                order.push((index, write));
                known.push((checked_pos != NO_CHECKED).then(|| checked[checked_pos as usize]));
            }
        }

        let need = max - order.len();
        if need > 0 && !fresh.is_empty() {
            if fresh.len() > need {
                let top_n = need.div_ceil(2);
                let bot_n = need / 2;
                fresh.select_nth_unstable_by_key(top_n, |e| std::cmp::Reverse(e.1));
                let (top, rest) = fresh.split_at_mut(top_n);
                top.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
                if bot_n > 0 {
                    rest.select_nth_unstable_by_key(bot_n, |e| e.1);
                    let bot = &mut rest[..bot_n];
                    bot.sort_unstable_by_key(|e| e.1);
                    for i in 0..bot_n {
                        order.push(top[i]);
                        order.push(bot[i]);
                    }
                }
                if top_n > bot_n {
                    order.push(top[bot_n]);
                }
            } else {
                fresh.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
                let (mut new, mut old) = (0, fresh.len());
                while new < old && order.len() < max {
                    order.push(fresh[new]);
                    new += 1;
                    if new < old && order.len() < max {
                        old -= 1;
                        order.push(fresh[old]);
                    }
                }
            }
        }
        known.resize(order.len(), None);
        (order, known)
    }
}

impl TextureQueue {
    fn same_pos(&self, index: u32, write: u64) -> Option<usize> {
        let &pos = self.by_slot.get(&index)?;
        (self.entries[pos as usize].write == write).then_some(pos as usize)
    }

    fn update_same(&mut self, index: u32, write: u64, f: impl FnOnce(&mut Entry)) -> bool {
        if let Some(buckets) = &mut self.due_buckets {
            return buckets.update_same(index, write, f);
        }
        let Some(pos) = self.same_pos(index, write) else {
            return false;
        };
        f(&mut self.entries[pos]);
        true
    }

    fn done(&mut self, index: u32, write: u64) {
        let _ = self.done_if(index, write);
    }

    fn done_if(&mut self, index: u32, write: u64) -> bool {
        let matched = if let Some(buckets) = &self.due_buckets {
            buckets.has_same(index, write)
        } else {
            self.same_pos(index, write).is_some()
        };
        if matched {
            self.take_out(index);
            true
        } else {
            false
        }
    }

    fn later(&mut self, index: u32, write: u64, frame: u64, most: u64) {
        let mut clear_checked = false;
        self.update_same(index, write, |e| {
            if e.flags & FLAG_CHECKED != 0 {
                e.flags &= !FLAG_CHECKED;
                clear_checked = true;
            }
            e.due = frame + (1u64 << e.looks.min(16)).min(most.max(1));
            e.looks = e.looks.saturating_add(1);
        });
        if clear_checked {
            self.checked.remove(&index);
        }
    }

    fn hold(&mut self, index: u32, write: u64, due: u64) {
        if self.update_same(index, write, |e| e.due = e.due.max(due)) {
            self.held.insert(index, write);
            self.marks.set_held(true);
        }
    }

    fn room(&mut self, frame: u64) -> usize {
        if self.held.is_empty() {
            return 0;
        }
        let held = std::mem::take(&mut self.held);
        self.marks.set_held(false);
        let mut back = 0;
        for (index, write) in held {
            if self.update_same(index, write, |e| e.due = e.due.min(frame)) {
                back += 1;
            }
        }
        back
    }

    fn partly(&mut self, index: u32, write: u64, due: u64, mapped: u64) {
        let mut clear_checked = false;
        if self.update_same(index, write, |e| {
            if e.flags & FLAG_CHECKED != 0 {
                e.flags &= !FLAG_CHECKED;
                clear_checked = true;
            }
            e.due = due;
            e.looks = 0;
            e.flags |= FLAG_MAPPED;
        }) {
            self.mapped.insert(index, mapped.max(1));
        }
        if clear_checked {
            self.checked.remove(&index);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn recheck(&mut self, index: u32, write: u64, due: u64, at: (u64, u64), print: u64, looks: u8, uploaded: u64) {
        let mut clear_mapped = false;
        let mut clear_checked = false;
        if self.update_same(index, write, |e| {
            e.due = due;
            e.looks = 1;
            if e.flags & FLAG_MAPPED != 0 {
                e.flags &= !FLAG_MAPPED;
                clear_mapped = true;
            }
            if print != 0 {
                e.flags |= FLAG_CHECKED;
            } else if e.flags & FLAG_CHECKED != 0 {
                e.flags &= !FLAG_CHECKED;
                clear_checked = true;
            }
        }) {
            if clear_mapped {
                self.mapped.remove(&index);
            }
            if print != 0 {
                self.checked.insert(index, (at.0, at.1, print, looks, uploaded));
            } else if clear_checked {
                self.checked.remove(&index);
            }
        }
    }

    fn checked(&self, index: u32) -> Option<(u64, u64, u64, u8, u64)> {
        self.checked.get(&index).copied()
    }

    fn changed(&mut self, index: u32, frame: u64, due: u64) {
        self.writes += 1;
        let write = self.writes;
        self.marks.note_write(write);
        let due = self.entry(index).map_or(due, |e| e.due.min(due));
        self.put(index, Entry { due, written: frame, write, index, looks: 0, flags: 0 });
    }

    fn changed_soon(&mut self, index: u32, frame: u64, due: u64) {
        self.changed(index, frame, due);
        let write = self.writes;
        self.update_same(index, write, |e| e.flags |= FLAG_SOON);
    }

    fn mapped(&self, index: u32) -> u64 {
        self.mapped.get(&index).copied().unwrap_or(0)
    }

    fn census_for(&self, frame: u64, bench: bool) -> [u64; CENSUS] {
        if let Some(buckets) = &self.due_buckets {
            let mut c = buckets.census(frame, bench);
            if bench {
                c[8] = self.held_now(frame);
            }
            return c;
        }
        let mut c = [self.entries.len() as u64, 0, 0, 0, 0, 0, 0, 0, 0];
        if bench {
            c[8] = self.held_now(frame);
        }
        for e in &self.entries {
            let mapped = e.flags & FLAG_MAPPED != 0;
            let again = e.flags & FLAG_CHECKED != 0;
            if mapped {
                c[3] += 1;
            } else if again {
                c[5] += 1;
            } else if e.looks > 0 {
                c[2] += 1;
            }
            if e.due <= frame {
                c[1] += 1;
                if !again {
                    c[4] = c[4].max(frame.saturating_sub(e.written));
                }
                if bench {
                    count_late(&mut c, e);
                }
            }
        }
        c
    }

    #[cfg(test)]
    fn census(&self, frame: u64) -> [u64; CENSUS] {
        self.census_for(frame, true)
    }

    fn note_served(&self, index: u32, write: u64, frame: u64) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(e) = self.entry(index).filter(|e| e.write == write) else {
            return;
        };
        if e.flags & (FLAG_MAPPED | FLAG_CHECKED) != 0 {
            return;
        }
        let (which, frames) = if e.looks == 0 {
            (0, frame.saturating_sub(e.due.max(e.written)))
        } else {
            (3, frame.saturating_sub(e.written))
        };
        SERVED[which].fetch_add(1, Relaxed);
        SERVED[which + 1].fetch_add(frames, Relaxed);
        SERVED[which + 2].fetch_max(frames, Relaxed);
    }
}

#[derive(Clone, Copy, Debug)]
enum QueueOp {
    Write { index: u32, state: u32, frame: u64, due: u64, seen: bool },
    RemoveIf { index: u32, state: u32, write: u64, frame: u64 },
}

impl QueueOp {
    fn index(self) -> u32 {
        match self {
            QueueOp::Write { index, .. } | QueueOp::RemoveIf { index, .. } => index,
        }
    }
}

#[derive(Default)]
pub(crate) struct QueueBatch {
    ops: Vec<QueueOp>,
    seen_bits: u64,
}

fn queue_batch_max() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("LEILA_QUEUE_BATCH_MAX")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|n| (1..=4096).contains(n))
            .unwrap_or(64)
    })
}

impl QueueBatch {
    #[allow(dead_code)]
    const LIMIT: usize = 64;

    fn has_slot(&self, index: u32) -> bool {
        let bit = 1u64 << (index & 63);
        self.seen_bits & bit != 0 && self.ops.iter().any(|op| op.index() == index)
    }

    fn push(&mut self, host: &HostHeap, op: QueueOp) {
        self.seen_bits |= 1u64 << (op.index() & 63);
        self.ops.push(op);
        if self.ops.len() >= queue_batch_max() {
            self.flush(host);
        }
    }

    fn apply(&mut self, textures: &mut TextureQueue, slot_state: &[std::sync::atomic::AtomicU32]) {
        use std::sync::atomic::Ordering::{Acquire, SeqCst};
        #[derive(Clone, Copy)]
        enum Applied {
            Write { index: u32, state: u32, write: u64 },
            Remove { index: u32, state: u32, frame: u64 },
        }
        let verify = |applied: &mut [Option<Applied>; Self::LIMIT], count: &mut usize, textures: &mut TextureQueue| {
            if *count == 0 {
                return;
            }
            std::sync::atomic::fence(SeqCst);
            for item in applied[..*count].iter().flatten().copied() {
                match item {
                    Applied::Write { index, state, write } => {
                        if let Some(a) = slot_state.get(index as usize) {
                            let after = a.load(Acquire);
                            if after != state && after & 1 == 0 {
                                textures.done(index, write);
                            }
                        }
                    }
                    Applied::Remove { index, state, frame } => {
                        if let Some(a) = slot_state.get(index as usize) {
                            let after = a.load(Acquire);
                            if after != state && after & 1 != 0 {
                                textures.written(index, frame, 0, false);
                            }
                        }
                    }
                }
            }
            *count = 0;
        };
        self.seen_bits = 0;
        let mut applied = [None; Self::LIMIT];
        let mut count = 0usize;
        for op in self.ops.drain(..) {
            let atom = slot_state.get(op.index() as usize);
            match op {
                QueueOp::Write { index, state, frame, due, seen } => {
                    if atom.is_some_and(|a| a.load(Acquire) != state) {
                        continue;
                    }
                    if let Some(write) = textures.written_returning(index, frame, due, seen)
                        && atom.is_some()
                    {
                        applied[count] = Some(Applied::Write { index, state, write });
                        count += 1;
                    }
                }
                QueueOp::RemoveIf { index, state, write, frame } => {
                    if atom.is_some_and(|a| a.load(Acquire) != state) {
                        continue;
                    }
                    if textures.done_if(index, write) && atom.is_some() {
                        applied[count] = Some(Applied::Remove { index, state, frame });
                        count += 1;
                    }
                }
            }
            if count == Self::LIMIT {
                verify(&mut applied, &mut count, textures);
            }
        }
        verify(&mut applied, &mut count, textures);
    }

    pub(crate) fn flush(&mut self, host: &HostHeap) {
        if self.ops.is_empty() {
            return;
        }
        let mut textures = host.queue(super::queue_site::WRITE);
        self.apply(&mut textures, &host.slot_state);
    }
}

pub(crate) struct QueueFlusher<'a> {
    host: &'a HostHeap,
    batch: QueueBatch,
}

impl<'a> QueueFlusher<'a> {
    pub(crate) fn new(host: &'a HostHeap) -> Self {
        QueueFlusher { host, batch: QueueBatch::default() }
    }

    pub(crate) fn same_host(&self, host: &HostHeap) -> bool {
        std::ptr::eq(self.host, host)
    }

    pub(crate) fn mirror(&mut self, index: u32, handle: u64, for_draw: bool) -> Option<View> {
        self.host.mirror_batched(index, handle, for_draw, &mut self.batch)
    }

    pub(crate) fn mirror_tabled(&mut self, index: u32, handle: u64) -> Option<(View, bool)> {
        self.host.mirror_tabled_batched(index, handle, &mut self.batch)
    }

    pub(crate) fn mirror_for_pass(&mut self, index: u32, handle: u64) -> Option<View> {
        if !crate::asked_for!("LEILA_HEAP_LOOK_QUIET") {
            return self.mirror(index, handle, true);
        }
        FOR_PASS.set(true);
        let view = self.mirror(index, handle, true);
        FOR_PASS.set(false);
        view
    }
}

impl Drop for QueueFlusher<'_> {
    fn drop(&mut self) {
        self.batch.flush(self.host);
    }
}

pub(crate) static SERVED: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];
pub(crate) static SERVED_TAKEN: [std::sync::atomic::AtomicU64; 6] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 6];

pub(crate) fn is_texture_view(view: &View) -> bool {
    match view {
        View::Placed(false, resource, _) => resource[0] != 1,
        View::Shader(r, _) => crate::resource::buffer_bytes(*r as crate::object::This).is_none(),
        _ => false,
    }
}

#[derive(Clone, Copy)]
struct RawRange {
    first: u64,
    elements: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cut {
    Past,
    Length,
    Short,
    Unaligned,
}

fn raw_range(size: u64, offset: u64, len: u64) -> (Option<RawRange>, Option<Cut>) {
    let words = size / 4;
    if !offset.is_multiple_of(16) {
        return (None, Some(Cut::Unaligned));
    }
    let asked = offset / 4;
    if asked >= words {
        return (None, Some(Cut::Past));
    }
    let avail = words - asked;
    let want = (len / 4).max(1);
    let elements = want.min(avail).min(u64::from(u32::MAX));
    let cut = if elements < want {
        Some(Cut::Length)
    } else if len < 4 {
        Some(Cut::Short)
    } else {
        None
    };
    (
        Some(RawRange {
            first: asked,
            elements: elements as u32,
        }),
        cut,
    )
}

static RAW_SRV_CUTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static RAW_UAV_CUTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(crate) fn raw_view_counts() -> [[u64; 4]; 2] {
    [&RAW_SRV_CUTS, &RAW_UAV_CUTS].map(|cuts| cuts.each_ref().map(|n| n.load(Ordering::Relaxed)))
}

fn raw_view_range(
    buffer: &ID3D12Resource,
    offset: u64,
    len: u64,
    counts: &[AtomicU64; 4],
) -> Option<RawRange> {
    if !raw_view_clamp() {
        return Some(RawRange {
            first: offset / 4,
            elements: (len / 4).clamp(1, u64::from(u32::MAX)) as u32,
        });
    }
    let size = unsafe { buffer.GetDesc() }.Width;
    let (range, cut) = raw_range(size, offset, len);
    if let Some(cut) = cut {
        counts[cut as usize].fetch_add(1, Ordering::Relaxed);
    }
    range
}

pub(crate) static REFUSED_VIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn device_removed() -> Option<String> {
    let host = host()?;
    let reason = unsafe { host.device.GetDeviceRemovedReason() };
    reason.err().map(|e| e.to_string())
}

pub(crate) static PLACED_TEXTURE_SLOTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static OBJECT_TEXTURE_SLOTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn view_stride_and_kind(view: &View) -> (Option<u32>, u32) {
    use leila_shader::emit::{VIEW_INTEGER, VIEW_SIGNED};
    let Some((stride, raw, format)) = view_elements(view) else {
        return (None, 0);
    };
    let bytes = if stride > 0 {
        stride
    } else if raw {
        1
    } else {
        crate::resource::element(format).map_or(0, |(bytes, _)| bytes as u32)
    };
    let kind = if stride == 0 && !raw {
        match format {
            3 | 7 | 12 | 17 | 25 | 30 | 36 | 42 | 50 | 57 | 62 => VIEW_INTEGER,
            4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64 => VIEW_INTEGER | VIEW_SIGNED,
            _ => 0,
        }
    } else {
        0
    };
    (Some(bytes), kind)
}

fn view_stride_word(view: &View) -> u32 {
    let (stride, kind) = view_stride_and_kind(view);
    let stride = stride.unwrap_or(0);
    let stride = if leila_shader::emit::view_start_remainder() {
        stride & leila_shader::emit::VIEW_STRIDE_BITS
    } else {
        stride
    };
    stride | kind
}

#[cfg(test)]
fn view_stride(view: &View) -> Option<u32> {
    view_stride_and_kind(view).0
}

#[cfg(test)]
fn view_kind(view: &View) -> u32 {
    view_stride_and_kind(view).1
}

fn view_elements(view: &View) -> Option<(u32, bool, u32)> {
    const BUFFER: u32 = 1;
    let (words, unordered): (&[u32; 10], bool) = match view {
        View::Shader(_, Some(d)) if d[1] == BUFFER => (d, false),
        View::Unordered(_, _, Some(d)) if d[1] == BUFFER => (d, true),
        View::Placed(unordered, resource, d) if resource[0] == BUFFER => {
            (d[..10].try_into().ok()?, *unordered)
        }
        _ => return None,
    };
    Some(unsafe {
        if unordered {
            let d = uav_desc(words);
            let b = d.Anonymous.Buffer;
            (b.StructureByteStride, b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0, d.Format.0 as u32)
        } else {
            let d = srv_desc(words);
            let b = d.Anonymous.Buffer;
            (b.StructureByteStride, b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0, d.Format.0 as u32)
        }
    })
}

fn off_elements(offset: u64, stride: u32, raw: bool, element: u64) -> bool {
    if raw {
        !offset.is_multiple_of(16)
    } else if stride > 0 {
        !offset.is_multiple_of(16) && !offset.is_multiple_of(u64::from(stride))
    } else {
        element > 0 && !offset.is_multiple_of(element)
    }
}

fn twinned(view: &View) -> bool {
    matches!(view, View::Constant(..)) || view_elements(view).is_some()
}

fn view_bytes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_VIEW_BYTES").is_none_or(|v| v != "0"))
}

fn view_home(
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    start: u64,
    len: u64,
    (stride, raw, format): (u32, bool, u32),
    carries_bias: bool,
) -> std::sync::Arc<crate::shadow::Shadow> {
    let Some(offset) = shadow.offset_in(start).map(|_| shadow.offset(start)) else {
        return shadow;
    };
    if carries_bias && format == 0 && stride > 0 && leila_shader::emit::view_start_remainder()
        && viewstart::fits(offset, len, stride, shadow.width())
    {
        return shadow;
    }
    if !view_bytes() {
        return shadow;
    }
    let element = crate::resource::element(format).map_or(0, |(bytes, _)| bytes);
    if !off_elements(offset, stride, raw, element) {
        return shadow;
    }
    crate::shadow::exact(start, len).unwrap_or(shadow)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn describe_slots(words: &[u32]) -> Vec<(usize, u32, String)> {
    super::with_view_heap(|host| {
        crate::host::indirects::slots(words, host.count, 6)
            .into_iter()
            .take(24)
            .map(|(word, slot)| (word, slot, host.describe_slot(slot).unwrap_or_default()))
            .collect()
    })
    .unwrap_or_default()
}

#[cfg(feature = "diagnostics")]
pub(crate) fn shown_bytes(at: u32, n: u32) -> Option<(u32, Vec<u8>, u32)> {
    super::with_view_heap(|host| {
        let own = host.count + host.dynamic;
        let end = if host.raw == 0 { own } else { host.raw + own };
        let at = if at >= own && at < host.raw { host.raw } else { at };
        let stop = if at < own { own } else { end };
        let n = n.min(stop.saturating_sub(at));
        if n == 0 || host.step != 32 {
            return None;
        }
        let mut bytes = vec![0u8; n as usize * 32];
        crate::host::read_into(host.cpu(at).ptr as *const u8, &mut bytes).then_some((at, bytes, end))
    })?
}

#[cfg(feature = "diagnostics")]
pub(crate) fn slot_story(slot: u32) -> String {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::core::Interface;
    super::with_view_heap(|host| {
        let (index, twin) = if host.raw != 0 && slot >= host.raw { (slot - host.raw, true) } else { (slot, false) };
        let mut text = if index < host.count {
            format!("title slot {index}, made from {}", host.describe_slot(index).unwrap_or_default())
        } else {
            let taken = host.next.lock().unwrap_or_else(|e| e.into_inner()).is_taken(index - host.count);
            format!("dynamic slot {} (taken {taken:?})", index - host.count)
        };
        if twin {
            let made = host.twins.get(index as usize).map(|t| t.load(Relaxed));
            text.push_str(&format!(", its raw twin (made {made:?})"));
        }
        if let Some(at) = host.written.get(slot as usize) {
            text.push_str(&format!(", written last at {:.1} s", f64::from(at.load(Relaxed)) / 1e3));
        }
        let before = BEFORE.lock().unwrap_or_else(|e| e.into_inner()).get(&index).copied();
        if let Some((was, at, (started, finished), by)) = before {
            let what = match view_at(was as u32, (was >> 32) as u32) {
                _ if was == 0 => "nothing (or the neutral texture)".into(),
                None => "a view that is gone".into(),
                Some(view) => format!("{view:?}").chars().take(160).collect::<String>(),
            };
            text.push_str(&format!(
                ", changed ({by}) at {:.3} s with submissions {started} begun and {finished} finished, showed before: {what}",
                at as f64 / 1e3
            ));
        }
        let kept = host.kept_in(index);
        match kept {
            None => text.push_str(", holds nothing"),
            Some(resource) => {
                let d = unsafe { resource.GetDesc() };
                let gpu = if d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
                    unsafe { resource.GetGPUVirtualAddress() }
                } else {
                    0
                };
                text.push_str(&format!(
                    ", holds {:#x}: dimension {} {}x{}x{} levels {} f{} at {gpu:#x}, {} references",
                    resource.as_raw() as usize,
                    d.Dimension.0,
                    d.Width,
                    d.Height,
                    d.DepthOrArraySize,
                    d.MipLevels,
                    d.Format.0,
                    crate::host::references(&resource)
                ));
            }
        }
        text
    })
    .unwrap_or_default()
}

static GPU_RANGES: Mutex<Vec<(u64, u64, u64, bool)>> = Mutex::new(Vec::new());

pub(crate) fn near_heaps(va: u64) -> String {
    let ranges = GPU_RANGES.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = String::new();
    for &(start, bytes, step, sampler) in ranges.iter() {
        let kind = if sampler { "sampler" } else { "view" };
        let place = if va < start {
            format!("{:#x} below", start - va)
        } else if va < start + bytes {
            format!("inside, slot {}", (va - start) / step)
        } else {
            format!("{:#x} past its end (slot {})", va - start - bytes, (va - start) / step)
        };
        text.push_str(&format!("; {kind} heap {start:#x}+{bytes:#x}: {place}"));
    }
    text
}

const PORTABLE_VIEWS: u32 = 1_000_000;

const UNCAPPED_VIEWS: u32 = 1 << 21;

const RAW_TWINS: u32 = 1 << 21;

fn raw_twins() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_RAW_VIEWS").is_none_or(|v| v != "0"))
}

pub(crate) fn max_shader_visible_views(device: &ID3D12Device) -> Option<u32> {
    let mut o19 = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
    if unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS19,
            (&raw mut o19).cast(),
            size_of_val(&o19) as u32,
        )
    }
    .is_ok()
        && o19.MaxViewDescriptorHeapSize > 0
    {
        return Some(o19.MaxViewDescriptorHeapSize);
    }
    let mut o0 = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    if unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut o0).cast(),
            size_of_val(&o0) as u32,
        )
    }
    .is_ok()
        && o0.ResourceBindingTier.0 < D3D12_RESOURCE_BINDING_TIER_3.0
    {
        return Some(PORTABLE_VIEWS);
    }
    None
}

pub(crate) fn probe_view_limit() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Some(host) = host() else { return };
        let max_views = max_shader_visible_views(&host.device);
        let fits = |count: u32| {
            if max_views.is_some_and(|max| count > max) {
                return false;
            }
            let made: windows::core::Result<ID3D12DescriptorHeap> = unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: count,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
            };
            made.is_ok()
        };
        let twins = raw_twins() && fits(2 * RAW_TWINS);
        if twins {
            leila_shader::emit::set_raw_views(RAW_TWINS);
        }
        let views = if twins {
            RAW_TWINS
        } else if fits(UNCAPPED_VIEWS) {
            UNCAPPED_VIEWS
        } else {
            PORTABLE_VIEWS
        };
        tracing::info!(
            views,
            raw_twins = twins,
            "host view heaps hold {views} views; view indices are clamped to the null slot at the end from the first shader on"
        );
        leila_shader::emit::set_view_heap_limit(views - 1);
    });
}

pub(crate) const DYNAMIC: u32 = 1 << 18;

const PORTABLE_DYNAMIC_CAP: u32 = DYNAMIC << 1;

const PORTABLE_DYNAMIC_DEFAULT: u32 = DYNAMIC + (DYNAMIC >> 1);

fn dynamic_slots_override() -> Option<u32> {
    static OVERRIDE: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        std::env::var("LEILA_DYNAMIC_SLOTS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
    })
}

fn dynamic_slots_for(count: u32, null: u32, requested: Option<u32>) -> (u32, bool) {
    if null == 0 {
        let extra = requested.map_or(DYNAMIC, |req| req.clamp(DYNAMIC, DYNAMIC << 2));
        return (extra, false);
    }
    if null < PORTABLE_VIEWS {
        let ceiling = PORTABLE_DYNAMIC_CAP.min(null.saturating_sub(1));
        let floor = DYNAMIC.min(ceiling);
        return match requested {
            Some(req) => (req.clamp(floor, ceiling), req > ceiling),
            None => {
                let spare = (null.saturating_sub(count) & !1).min(ceiling);
                (spare.max(PORTABLE_DYNAMIC_DEFAULT.min(ceiling)).max(floor), false)
            }
        };
    }
    let most = requested.unwrap_or(DYNAMIC << 2);
    let ceiling = null.saturating_sub(1);
    let extra = null.saturating_sub(count).min(most).max(DYNAMIC).min(ceiling);
    (extra, false)
}

fn dynamic_slots(count: u32, null: u32, requested: Option<u32>) -> u32 {
    let (extra, clamped) = dynamic_slots_for(count, null, requested);
    if clamped {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            tracing::warn!(
                requested = requested.unwrap_or(0),
                capped = extra,
                null,
                "LEILA_DYNAMIC_SLOTS capped within PORTABLE_VIEWS to preserve title descriptor slots"
            );
        });
    }
    extra
}

impl HostHeap {
    pub(crate) fn new(sampler: bool, count: u32) -> Option<Self> {
        Self::new_with(sampler, count, None, dynamic_slots_override())
    }

    fn new_with(
        sampler: bool,
        count: u32,
        null_override: Option<u32>,
        requested_dynamic: Option<u32>,
    ) -> Option<Self> {
        let host = host()?;
        let kind = if sampler {
            D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER
        } else {
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV
        };
        let make = |count: u32| -> windows::core::Result<ID3D12DescriptorHeap> {
            let heap: ID3D12DescriptorHeap = unsafe {
                host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: count,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })?
            };
            crate::cardledger::descriptors(&heap);
            Ok(heap)
        };
        if !sampler && null_override.is_none() {
            probe_view_limit();
        }
        let null = if sampler {
            0
        } else {
            null_override.unwrap_or_else(leila_shader::emit::view_heap_limit)
        };
        let raw = if sampler || null_override.is_some() {
            0
        } else {
            leila_shader::emit::raw_views()
        };
        let extra = if sampler {
            0
        } else {
            dynamic_slots(count, null, requested_dynamic)
        };
        let (heap, count, size) = if null == 0 {
            match make(count + extra) {
                Ok(heap) => (heap, count, count + extra),
                Err(e) => {
                    tracing::warn!(error = %e, count, sampler, "no host descriptor heap");
                    return None;
                }
            }
        } else {
            let size = if raw == 0 { null + 1 } else { 2 * raw };
            let fitted = if count + extra <= null {
                count
            } else {
                let fitted = null - extra;
                tracing::warn!(
                    count,
                    fitted,
                    dynamic = extra,
                    "host view heap capped at {size} ({fitted} title + {extra} dynamic slots); views past {fitted} read a null slot"
                );
                fitted
            };
            match make(size) {
                Ok(heap) => (heap, fitted, size),
                Err(e) => {
                    tracing::warn!(error = %e, count, size, "no host view heap");
                    return None;
                }
            }
        };
        let (cpu, step) = unsafe {
            (
                heap.GetCPUDescriptorHandleForHeapStart().ptr,
                host.device.GetDescriptorHandleIncrementSize(kind),
            )
        };
        tracing::debug!(count, sampler, "host descriptor heap");
        let gpu = unsafe { heap.GetGPUDescriptorHandleForHeapStart().ptr };
        GPU_RANGES.lock().unwrap_or_else(|e| e.into_inner()).push((
            gpu,
            u64::from(size) * u64::from(step),
            u64::from(step),
            sampler,
        ));
        let (strides, strides_wb) = (!sampler)
            .then(|| {
                let bytes = if leila_shader::emit::size_from_table() {
                    VIEW_SIZES_OFFSET + u64::from(leila_shader::emit::SLOT_STRIDES_COUNT) * 4
                } else {
                    VIEW_ADDRESSES_OFFSET + (u64::from(count) + 2) * 8
                };
                let (buffer, data, wb) = host.upload_buffer_maybe_wb(bytes, strides_wb(|| crate::host::scratch_wb(host)))?;
                let gpu = unsafe {
                    std::ptr::write_bytes(data, 0, bytes as usize);
                    data.add(VIEW_ADDRESSES_OFFSET as usize).cast::<u64>().write(u64::from(count));
                    buffer.GetGPUVirtualAddress()
                };
                crate::host::name(&buffer, || "view strides and guest addresses by heap slot".to_owned());
                Some(((buffer, gpu, data as usize), wb))
            })
            .flatten()
            .map_or((None, false), |(s, wb)| (Some(s), wb));
        let marks = std::sync::Arc::new(QueueMarks::new(if sampler { 0 } else { count as usize }));
        let h = HostHeap {
            id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            buffer_sweep: Mutex::default(),
            buffer_frame: std::sync::atomic::AtomicU64::new(u64::MAX),
            hurry: Hurry::default(),
            heap,
            cpu,
            gpu,
            step,
            count,
            dynamic: extra,
            sampler,
            raw,
            twins: (0..if raw == 0 { 0 } else { count + extra }).map(|_| std::sync::atomic::AtomicBool::new(false)).collect(),
            #[cfg(feature = "diagnostics")]
            written: (0..if sampler || !crate::book::on() { 0 } else { size })
                .map(|_| std::sync::atomic::AtomicU32::new(0))
                .collect(),
            made: Made::new(count as usize),
            quick: (0..count).map(|_| std::sync::atomic::AtomicU64::new(0)).collect(),
            stand: (0..if sampler { 0 } else { count }).map(|_| std::sync::atomic::AtomicU64::new(0)).collect(),
            stand_word: (0..if sampler { 0 } else { count }).map(|_| std::sync::atomic::AtomicU64::new(0)).collect(),
            copied: Mutex::new(Vec::new()),
            waiting: Mutex::default(),
            away: Mutex::default(),
            gone_slots: Mutex::default(),
            kept: (0..count + extra).map(|_| Mutex::new(None)).collect(),
            next: Mutex::new(DynamicSlots::new(extra)),
            free: std::sync::atomic::AtomicU32::new(extra),
            strides,
            published_strides: Slots::new(if sampler || !leila_shader::emit::view_start_remainder() { 0 } else { count as usize }),
            strides_wb,
            addressed: Slots::new(if sampler { 0 } else { count as usize }),
            buffers: Slots::new(count as usize),
            changed: Slots::new(count as usize),
            textures: Mutex::new(TextureQueue::with_marks_and_index(marks.clone(), due_index())),
            checking: Mutex::new(std::collections::HashSet::new()),
            marks,
            slot_state: (0..if sampler { 0 } else { count as usize })
                .map(|_| std::sync::atomic::AtomicU32::new(0))
                .collect(),
            due_hints: [const { std::sync::atomic::AtomicUsize::new(0) }; 3],
            tabled: (0..if sampler { 0 } else { count })
                .map(|_| std::sync::atomic::AtomicU32::new(0))
                .collect(),
            table_read: (0..if sampler || !crate::resource::tex_residency_two() { 0 } else { count })
                .map(|_| std::sync::atomic::AtomicU32::new(0))
                .collect(),
            placed: {
                let spans = std::sync::Arc::<Mutex<Spans>>::default();
                if !sampler {
                    PLACED_SPANS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(std::sync::Arc::downgrade(&spans));
                }
                spans
            },
            spanned: Slots::new((count + extra) as usize),
            remap_cursor: Mutex::new(REMAPPED.lock().unwrap_or_else(|e| e.into_inner()).latest),
            has_tlas_slots: std::sync::atomic::AtomicBool::new(false),
            tlas_slots: Mutex::default(),
        };
        let started = std::time::Instant::now();
        if let Err(e) = h.fill_null(kind, size) {
            tracing::warn!(error = %e, "host descriptor heap not made null");
        }
        tracing::debug!(ms = started.elapsed().as_millis(), "host descriptor heap made null");
        Some(h)
    }

    fn fill_null(&self, kind: D3D12_DESCRIPTOR_HEAP_TYPE, total: u32) -> windows::core::Result<()> {
        const BLOCK: u32 = 1 << 16;
        let Some(host) = host() else { return Ok(()) };
        unsafe {
            let block: ID3D12DescriptorHeap =
                host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: BLOCK,
                    ..Default::default()
                })?;
            let start = block.GetCPUDescriptorHandleForHeapStart();
            let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: start.ptr + (i * self.step) as usize,
            };
            let ends = if self.raw == 0 { [total, total] } else { [self.raw.min(total), total] };
            let mut done = 0;
            for (twin, end) in ends.into_iter().enumerate() {
                if done == end {
                    continue;
                }
                if self.sampler {
                    null_sampler(start);
                } else if twin == 1 {
                    null_buffer_view(start);
                } else {
                    null_view(start);
                }
                let mut filled = 1;
                while filled < BLOCK {
                    let n = filled.min(BLOCK - filled);
                    host.device.CopyDescriptorsSimple(n, at(filled), start, kind);
                    filled += n;
                }
                while done < end {
                    let n = BLOCK.min(end - done);
                    host.device.CopyDescriptorsSimple(n, self.cpu(done), start, kind);
                    done += n;
                }
            }
        }
        Ok(())
    }

    fn null_sampler(&self, index: u32) {
        null_sampler(self.at(index));
        self.put(index);
    }
}

fn null_sampler(at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let desc = D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        ..Default::default()
    };
    unsafe { host.device.CreateSampler(&desc, at) };
}

struct QueueGuard<'a> {
    queue: std::sync::MutexGuard<'a, TextureQueue>,
    held: Option<(usize, std::time::Instant)>,
}

impl std::ops::Deref for QueueGuard<'_> {
    type Target = TextureQueue;
    fn deref(&self) -> &TextureQueue {
        &self.queue
    }
}

impl std::ops::DerefMut for QueueGuard<'_> {
    fn deref_mut(&mut self) -> &mut TextureQueue {
        &mut self.queue
    }
}

impl Drop for QueueGuard<'_> {
    fn drop(&mut self) {
        if let Some((site, since)) = self.held {
            super::QUEUE_LOCK[2][site].fetch_add(since.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl HostHeap {
    fn queue(&self, site: usize) -> QueueGuard<'_> {
        use super::queue_site::{DUE, MADE_DUE, STALE};
        use std::sync::atomic::Ordering::Relaxed;
        let queue = match self.textures.try_lock() {
            Ok(queue) => queue,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let started = std::time::Instant::now();
                let queue = self.textures.lock().unwrap_or_else(|e| e.into_inner());
                super::QUEUE_LOCK[1][site].fetch_add(super::waited(0, started), Relaxed);
                queue
            }
        };
        super::QUEUE_LOCK[0][site].fetch_add(1, Relaxed);
        let held = matches!(site, DUE | MADE_DUE | STALE).then(|| (site, std::time::Instant::now()));
        QueueGuard { queue, held }
    }

    fn queued(&self, index: u32) -> Option<bool> {
        if !queue_marks() {
            return None;
        }
        self.marks.get(index).map(|write| write != 0)
    }

    pub(crate) fn dynamic(&self, n: u32) -> Option<u32> {
        if self.sampler || n == 0 || n > self.dynamic {
            return None;
        }
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::DynamicAsked, 1);
        let mut slots = self.next.lock().unwrap_or_else(|e| e.into_inner());
        let Some(first) = slots.alloc(n) else {
            drop(slots);
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(n, "no free dynamic descriptor slots: a table is not made"));
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                add(C::DynamicRefused, 1);
                add(C::DynamicNs, started.elapsed().as_nanos() as u64);
            }
            return None;
        };
        self.free.store(slots.free(), std::sync::atomic::Ordering::Relaxed);
        drop(slots);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::DynamicNs, started.elapsed().as_nanos() as u64);
        Some(self.count + first)
    }

    pub(crate) fn count(&self) -> u32 {
        self.count
    }

    pub(crate) fn strides_gpu(&self) -> Option<u64> {
        self.strides.as_ref().map(|s| s.1)
    }

    pub(crate) fn strides_buffer(&self) -> Option<&ID3D12Resource> {
        self.strides.as_ref().map(|s| &s.0)
    }

    #[cfg(test)]
    pub(crate) fn texture_slots_due(&self, frame: u64, max: usize) -> (Vec<(u32, u64)>, [u64; CENSUS]) {
        let (order, _, census) = self.texture_slots_due_known(frame, max);
        (order, census)
    }

    pub(crate) fn texture_slots_due_known(&self, frame: u64, max: usize) -> (Vec<(u32, u64)>, Vec<Option<Checked>>, [u64; CENSUS]) {
        let bench = crate::bench::on();
        if max == 0 {
            let census = self.queue(super::queue_site::DUE).census_for(frame, bench);
            return (Vec::new(), Vec::new(), census);
        }
        let hints = self.due_hints.each_ref().map(|h| h.load(Ordering::Relaxed));
        let mut due = Due::with_capacity(hints[0], hints[1], hints[2]);
        let census = {
            let textures = self.queue(super::queue_site::DUE);
            textures.collect_due_and_census(frame, &mut due, bench)
        };
        let next_hint = |n: usize| if n == 0 { 0 } else { n.saturating_add((n >> 3).max(16)) };
        self.due_hints[0].store(next_hint(due.again.len()), Ordering::Relaxed);
        self.due_hints[1].store(next_hint(due.fresh.len()), Ordering::Relaxed);
        self.due_hints[2].store(next_hint(due.checked.len()), Ordering::Relaxed);
        let (order, known) = due.ordered(max);
        (order, known, census)
    }

    pub(crate) fn texture_slot_write(&self, index: u32) -> Option<u64> {
        if !queue_marks() {
            return None;
        }
        self.marks.get(index)
    }

    pub(crate) fn claim_texture_recheck(
        &self,
        index: u32,
        write: u64,
        frame: u64,
        expected: Checked,
    ) -> Option<TextureRecheck<'_>> {
        if !self.checking.lock().unwrap_or_else(|e| e.into_inner()).insert(index) {
            return None;
        }
        let claim = TextureRecheck { checking: &self.checking, index };
        let textures = self.queue(super::queue_site::DUE);
        let entry = textures.entry(index).filter(|e| e.write == write)?;
        let current = entry.due <= frame && textures.checked(index) == Some(expected);
        drop(textures);
        current.then_some(claim)
    }

    pub(crate) fn claim_texture_rechecks(
        &self,
        candidates: &[(u32, u64, Checked)],
        frame: u64,
    ) -> Vec<Option<TextureRecheck<'_>>> {
        struct ReleaseRejected<'a> {
            checking: &'a Mutex<std::collections::HashSet<u32>>,
            slots: Vec<u32>,
        }
        impl Drop for ReleaseRejected<'_> {
            fn drop(&mut self) {
                if !self.slots.is_empty() {
                    let mut checking = self.checking.lock().unwrap_or_else(|e| e.into_inner());
                    for index in self.slots.drain(..) {
                        checking.remove(&index);
                    }
                }
            }
        }

        let mut out: Vec<Option<TextureRecheck<'_>>> = (0..candidates.len()).map(|_| None).collect();
        if candidates.is_empty() {
            return out;
        }
        let mut inserted: Vec<(usize, u32, u64, Checked)> = Vec::with_capacity(candidates.len());
        {
            let mut checking = self.checking.lock().unwrap_or_else(|e| e.into_inner());
            for (pos, &(index, write, expected)) in candidates.iter().enumerate() {
                if checking.insert(index) {
                    inserted.push((pos, index, write, expected));
                }
            }
        }
        if inserted.is_empty() {
            return out;
        }
        let mut rejected = ReleaseRejected { checking: &self.checking, slots: Vec::new() };
        let mut pending: Vec<(usize, TextureRecheck<'_>, u64, Checked)> = inserted
            .into_iter()
            .map(|(pos, index, write, expected)| (pos, TextureRecheck { checking: &self.checking, index }, write, expected))
            .collect();
        {
            let textures = self.queue(super::queue_site::DUE);
            for (pos, claim, write, expected) in pending.drain(..) {
                let current = textures
                    .entry(claim.index)
                    .filter(|e| e.write == write)
                    .is_some_and(|e| e.due <= frame && textures.checked(claim.index) == Some(expected));
                if current {
                    out[pos] = Some(claim);
                } else {
                    rejected.slots.push(claim.index);
                    std::mem::forget(claim);
                }
            }
        }
        drop(rejected);
        out
    }

    pub(crate) fn texture_slots_told(&self, told: &mut Vec<(u32, u64, u64, Told)>) {
        if told.is_empty() {
            return;
        }
        let mut textures = self.queue(super::queue_site::TELL);
        for (index, write, frame, what) in told.drain(..) {
            match what {
                Told::Done(again) => {
                    textures.note_served(index, write, frame);
                    match again {
                        Some((due, mapped)) => textures.partly(index, write, due, mapped),
                        None => textures.done(index, write),
                    }
                }
                Told::Recheck(due, at, print, looks, uploaded) => {
                    textures.note_served(index, write, frame);
                    textures.recheck(index, write, due, at, print, looks, uploaded);
                }
                Told::Later(at, most) => textures.later(index, write, at, most),
                Told::Held(due) => textures.hold(index, write, due),
            }
        }
    }

    pub(crate) fn texture_news(&self) -> (u64, bool) {
        let writes = if queue_marks() {
            self.marks.writes()
        } else {
            self.queue(super::queue_site::OTHER).writes
        };
        let noted = |ranges: &Mutex<Vec<(u64, u64)>>| !ranges.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
        let cursor = *self.remap_cursor.lock().unwrap_or_else(|e| e.into_inner());
        let remapped = {
            let history = REMAPPED.lock().unwrap_or_else(|e| e.into_inner());
            history.latest != cursor
        };
        (writes, remapped || noted(&PAGE_WRITTEN) || noted(&BAKE_PAGE_WRITTEN))
    }

    pub(crate) fn texture_slots_all_due(&self, frame: u64) -> Vec<(u32, bool)> {
        let mut out = self.queue(super::queue_site::OTHER).all_due(frame);
        out.sort_unstable_by_key(|&(index, _)| index);
        out
    }

    pub(crate) fn texture_slot_done(&self, index: u32, write: u64, again: Option<(u64, u64)>) {
        let mut textures = self.queue(super::queue_site::TELL);
        textures.note_served(index, write, crate::frame::current());
        match again {
            Some((frame, mapped)) => textures.partly(index, write, frame, mapped),
            None => textures.done(index, write),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn texture_slot_recheck(
        &self,
        index: u32,
        write: u64,
        due: u64,
        at: (u64, u64),
        print: u64,
        looks: u8,
        uploaded: u64,
    ) {
        let mut textures = self.queue(super::queue_site::TELL);
        textures.note_served(index, write, crate::frame::current());
        textures.recheck(index, write, due, at, print, looks, uploaded);
    }

    pub(crate) fn texture_slot_checked(&self, index: u32) -> Option<(u64, u64, u64, u8, u64)> {
        self.queue(super::queue_site::TELL).checked(index)
    }

    pub(crate) fn texture_slot_later(&self, index: u32, write: u64, frame: u64, most: u64) {
        let mut textures = self.queue(super::queue_site::TELL);
        textures.later(index, write, frame, most);
    }

    pub(crate) fn texture_slot_held(&self, index: u32, write: u64, due: u64) {
        self.queue(super::queue_site::TELL).hold(index, write, due);
    }

    pub(crate) fn texture_slots_room(&self, frame: u64) -> usize {
        if queue_marks() && !self.marks.has_held() {
            return 0;
        }
        self.queue(super::queue_site::MADE_DUE).room(frame)
    }

    pub(crate) fn texture_slot_mapped(&self, index: u32) -> u64 {
        self.queue(super::queue_site::TELL).mapped(index)
    }

    pub(crate) fn texture_slots_remapped(&self, frame: u64) -> usize {
        self.texture_slots_page_written(frame);
        self.refresh_remapped(&REMAPPED, frame)
    }

    fn refresh_remapped(&self, history: &Mutex<RemapQueue>, frame: u64) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        let mut cursor = self.remap_cursor.lock().unwrap_or_else(|e| e.into_inner());
        let (latest, mut ranges) = {
            let mut remapped = history.lock().unwrap_or_else(|e| e.into_inner());
            if remapped.latest == *cursor {
                return 0;
            }
            (remapped.latest, remapped.snapshot(*cursor))
        };
        if let Some(ranges) = ranges.as_mut() {
            join(ranges);
        }
        let mut slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ranges) = ranges {
                ranges.into_iter().flat_map(|(start, end)| placed.slots_in(start, end)).collect()
            } else {
                placed.by_slot.keys().copied().collect()
            }
        };
        slots.sort_unstable();
        slots.dedup();
        slots.retain(|&slot| !self.tabled_lately(slot, frame));
        *cursor = latest;
        if slots.is_empty() {
            return 0;
        }
        let mut gone = self.gone_slots.lock().unwrap_or_else(|e| e.into_inner());
        let mut textures = self.queue(super::queue_site::MADE_DUE);
        for &slot in &slots {
            if !gone.is_empty() && gone.remove(&slot) {
                textures.changed_soon(slot, frame, frame + 1);
                GONE_NEUTRAL[1].fetch_add(1, Relaxed);
            } else {
                textures.changed(slot, frame, frame + 1);
            }
        }
        drop(gone);
        STALE[3].fetch_add(slots.len() as u64, Relaxed);
        slots.len()
    }

    pub(crate) fn texture_slots_short(&self, frame: u64) -> usize {
        if self.sampler {
            return 0;
        }
        let starts = std::mem::take(&mut SHORT.lock().unwrap_or_else(|e| e.into_inner()).0);
        if starts.is_empty() {
            return 0;
        }
        let mut slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            starts.iter().flat_map(|&start| placed.slots_at(start)).collect()
        };
        slots.sort_unstable();
        slots.dedup();
        slots.retain(|&slot| !self.tabled_lately(slot, frame));
        if slots.is_empty() {
            return 0;
        }
        let mut textures = self.queue(super::queue_site::MADE_DUE);
        for &slot in &slots {
            textures.changed(slot, frame, frame + 1);
        }
        slots.len()
    }

    fn texture_slots_page_written(&self, frame: u64) -> usize {
        let ranges = std::mem::take(&mut *PAGE_WRITTEN.lock().unwrap_or_else(|e| e.into_inner()));
        if ranges.is_empty() {
            return 0;
        }
        let due = crate::watch::page_writes() & 2 != 0;
        let made_due = self.slots_written_under(&ranges, frame, due)[2];
        if !due {
            let mut kept = BAKE_PAGE_WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
            kept.extend(ranges);
            if kept.len() > 256 {
                join(&mut kept);
                const MOST: usize = 1 << 14;
                if kept.len() > MOST {
                    let drop_n = kept.len() - MOST;
                    kept.drain(..drop_n);
                }
            }
        }
        made_due
    }

    pub(crate) fn texture_slots_bake_written(&self, frame: u64) -> usize {
        let mut ranges = std::mem::take(&mut *BAKE_PAGE_WRITTEN.lock().unwrap_or_else(|e| e.into_inner()));
        if ranges.is_empty() {
            return 0;
        }
        join(&mut ranges);
        let mut slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            ranges.iter().flat_map(|&(start, end)| placed.slots_holding(start, end)).collect()
        };
        if slots.is_empty() {
            return 0;
        }
        slots.sort_unstable();
        slots.dedup();
        slots.retain(|&slot| !self.tabled_lately(slot, frame));
        if slots.is_empty() {
            return 0;
        }
        let mut textures = self.queue(super::queue_site::MADE_DUE);
        slots.retain(|&slot| textures.was_uploaded(slot));
        for &slot in &slots {
            textures.changed(slot, frame, frame);
        }
        slots.len()
    }

    fn slots_written_under(&self, ranges: &[(u64, u64)], frame: u64, due: bool) -> [usize; 3] {
        use std::sync::atomic::Ordering::Relaxed;
        let mut slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            ranges.iter().flat_map(|&(start, end)| placed.slots_holding(start, end)).collect()
        };
        slots.sort_unstable();
        slots.dedup();
        slots.retain(|&slot| !self.tabled_lately(slot, frame));
        let held = slots.len();
        if held == 0 {
            return [0, 0, 0];
        }
        let mut textures = self.queue(super::queue_site::MADE_DUE);
        slots.retain(|&slot| textures.was_uploaded(slot));
        PAGE_WRITES[2].fetch_add(held as u64, Relaxed);
        PAGE_WRITES[3].fetch_add(slots.len() as u64, Relaxed);
        if !due {
            return [held, slots.len(), 0];
        }
        for &slot in &slots {
            textures.changed(slot, frame, frame + PAGE_WRITE_AFTER);
        }
        [held, slots.len(), slots.len()]
    }

    pub(crate) fn texture_slot_made_from(&self, index: u32, handle: u64) -> bool {
        if index >= self.count {
            return false;
        }
        let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
        let key = u64::from(generation) << 32 | u64::from(i);
        if tag != VIEW_TAG {
            return false;
        }
        if key == 0 || self.made.get(index) != Some(key) {
            return false;
        }
        let _made = self.made.lock(index);
        self.made.get(index) == Some(key) && self.kept_in(index).is_some()
    }

    pub(crate) fn texture_slots_waiting(&self, frame: u64) -> usize {
        if self.sampler {
            return 0;
        }
        let starts: Vec<u64> = {
            let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
            if waiting.is_empty() {
                return 0;
            }
            let starts: Vec<u64> = waiting
                .iter()
                .filter(|&(_, &since)| crate::host::long_ago(since, 1000, 2))
                .map(|(&start, _)| start)
                .take(Self::WAITING_A_PASS)
                .collect();
            for start in &starts {
                waiting.remove(start);
            }
            starts
        };
        if starts.is_empty() {
            return 0;
        }
        let mut slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            starts.iter().flat_map(|&start| placed.slots_at(start)).collect()
        };
        slots.sort_unstable();
        slots.dedup();
        slots.retain(|&slot| !self.tabled_lately(slot, frame));
        if slots.is_empty() {
            return 0;
        }
        let mut textures = self.queue(super::queue_site::MADE_DUE);
        for &slot in &slots {
            textures.changed(slot, frame, frame + 1);
        }
        crate::tiles::STATS[10].fetch_add(slots.len() as u64, std::sync::atomic::Ordering::Relaxed);
        slots.len()
    }

    const WAITING_A_PASS: usize = 128;

    pub(crate) fn texture_views_remade(&self) -> usize {
        if self.sampler {
            return 0;
        }
        {
            let mut after = RESHOWN_AFTER.lock().unwrap_or_else(|e| e.into_inner());
            if !after.is_empty() {
                let finished = crate::host::submissions().1;
                let mut now = RESHOWN.lock().unwrap_or_else(|e| e.into_inner());
                after.retain(|&(at, start)| {
                    if at <= finished {
                        now.push(start);
                    }
                    at > finished
                });
            }
        }
        let starts = std::mem::take(&mut *RESHOWN.lock().unwrap_or_else(|e| e.into_inner()));
        if starts.is_empty() {
            return 0;
        }
        let slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            starts.iter().flat_map(|&start| placed.slots_at(start)).collect()
        };
        let mut remade = 0;
        for slot in slots {
            let _made = self.made.lock(slot);
            let Some(key) = self.made.get(slot).filter(|&key| key != 0) else {
                continue;
            };
            let Some(view) = view_at(key as u32, (key >> 32) as u32) else {
                continue;
            };
            if let Some(kept) = make(&view, self.at(slot)) {
                self.put(slot);
                self.keep(slot, kept);
                remade += 1;
            }
        }
        remade
    }

    pub(crate) fn texture_slot_gone(&self, index: u32) -> bool {
        const AWAY_MS: u64 = 3000;
        static WAIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let wait = *WAIT.get_or_init(|| {
            std::env::var("LEILA_TEXTURE_AWAY_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(AWAY_MS)
        });
        let _made = self.made.lock(index);
        let Some(key) = self.made.get(index).filter(|&key| key != 0) else {
            return false;
        };
        let now = crate::host::now_ms();
        {
            let mut away = self.away.lock().unwrap_or_else(|e| e.into_inner());
            match away.get(&index) {
                Some(&(was, since)) if was == key && now.saturating_sub(since) < wait => return false,
                Some(&(was, _)) if was == key => {
                    away.remove(&index);
                }
                _ if wait == 0 => {}
                _ => {
                    away.insert(index, (key, now));
                    return false;
                }
            }
        }
        if gone_neutral_on() {
            self.unmake_neutral(index);
            self.gone_slots.lock().unwrap_or_else(|e| e.into_inner()).insert(index);
            GONE_NEUTRAL[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        } else {
            self.unmake(index);
        }
        STALE[4].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        true
    }

    pub(crate) fn texture_slot_shows_other(&self, index: u32, handle: u64) -> bool {
        let key = record_key(handle);
        let Some(shown) = self.made.get(index) else {
            return false;
        };
        if key == 0 || shown == 0 || shown == key {
            return false;
        }
        let view = |key: u64| view_at(key as u32, (key >> 32) as u32);
        matches!((view(shown), view(key)), (Some(a), Some(b)) if same_placed_texture(&a, &b))
    }

    pub(crate) fn texture_slot_flip(&self, list: &crate::host::HostList, index: u32, handle: u64, key: u64) {
        self.flip(list, index, handle, key, None, false);
    }

    pub(crate) fn texture_slot_flip_moved(&self, list: &crate::host::HostList, index: u32, handle: u64, key: u64) {
        self.flip(list, index, handle, key, None, true);
    }

    pub(crate) fn texture_slot_show_after(&self, list: &crate::host::HostList, index: u32, handle: u64, key: u64) {
        if self.show_later(index, handle, key) {
            self.flip(list, index, handle, key, Some(crate::frame::current()), false);
        }
    }

    fn show_later(&self, index: u32, handle: u64, key: u64) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let view = view_at(key as u32, (key >> 32) as u32);
        let (true, Some(view)) = (key != 0, view) else {
            return false;
        };
        let stale = {
            let _made = self.made.lock(index);
            let Some(shown) = self.made.get(index) else {
                return false;
            };
            if shown == key || record_key(handle) != key {
                return false;
            }
            let stale = self.note_buffer(index, Some(&view), true);
            let old = view_at(shown as u32, (shown >> 32) as u32);
            let kept = old.as_ref().is_some_and(|old| kept_meanwhile(old, &view));
            let before = before_of(shown, old.as_ref(), &view, kept);
            if shown == 0 || !kept || replaces_kept(before) {
                #[cfg(feature = "diagnostics")]
                note_before(index, shown, "neutral");
                let way = self.stand_in_title(noneutral::Site::ShowAfter, index, key, shown, &view, before);
                LATE[3].fetch_add(u64::from(way == noneutral::Way::Neutral), Relaxed);
            } else {
                noneutral::count(noneutral::Site::ShowAfter, noneutral::class(&view), noneutral::Way::Kept, None, false);
            }
            stale
        };
        self.unmake_stale(index, stale);
        true
    }

    fn stand_in_title(
        &self,
        site: noneutral::Site,
        index: u32,
        key: u64,
        shown: u64,
        view: &View,
        before: noneutral::Before,
    ) -> noneutral::Way {
        use noneutral::{Class, Way};
        let mode = noneutral::mode();
        let class = noneutral::class(view);
        if let Some(was) = self.stand_again(index, key) {
            if noneutral::again(was)
                && mode > 0
                && class == Class::Texture
                && let Ok(tiny) = noneutral::tiny_view(view, self.at(index))
            {
                noneutral::COUNTS.again_tiny.fetch_add(1, Ordering::Relaxed);
                self.put(index);
                self.clear_twin(index);
                self.write_stride(index, 0);
                self.keep(index, Some(tiny));
                self.note_stand(index, key, Way::Tiny);
                return Way::Tiny;
            }
            return was;
        }
        if site == noneutral::Site::AtOnce {
            noneutral::unmade(unmade_why(view));
        }
        let mut tiny = None;
        let mut zero = None;
        let way = if mode == 0 {
            Way::Neutral
        } else if class == Class::Target {
            zero = noneutral::zero_view(view, self.at(index));
            if zero.is_some() { Way::Zero } else { Way::Null }
        } else if class != Class::Texture {
            Way::Null
        } else {
            let why = std::cell::Cell::new(None);
            noneutral::decide(
                mode,
                noneutral::Facts { ready: false, upload: false, before },
                || match noneutral::tiny_view(view, self.at(index)) {
                    Ok(t) => {
                        tiny = Some(t);
                        true
                    }
                    Err(w) => {
                        why.set(Some(w));
                        false
                    }
                },
                || {
                    zero = noneutral::zero_view(view, self.at(index));
                    if let (Some(_), Some(why)) = (&zero, why.get()) {
                        noneutral::COUNTS.zero_why[why as usize].fetch_add(1, Ordering::Relaxed);
                    }
                    zero.is_some()
                },
            )
        };
        if way == Way::Kept {
            noneutral::count(site, class, way, Some(index), false);
            self.note_stand(index, key, way);
            return way;
        }
        self.quick_is(index, 0);
        self.made.set(index, 0);
        let (kept, way) = match way {
            Way::Tiny => (tiny, way),
            Way::Zero => (zero, way),
            Way::Null => {
                null_for(view, self.at(index));
                (None, way)
            }
            _ => {
                let neutral = neutral_for(view, self.at(index));
                let way = if neutral.is_some() { Way::Neutral } else { Way::Null };
                (neutral, way)
            }
        };
        noneutral::count(site, class, way, Some(index), false);
        if way == Way::Neutral {
            noneutral::showed(self.showed(index, shown, before));
        }
        self.put(index);
        self.clear_twin(index);
        self.write_stride(index, 0);
        self.keep(index, kept);
        self.note_stand(index, key, way);
        way
    }

    fn stand_again(&self, index: u32, key: u64) -> Option<noneutral::Way> {
        let stand = self.stand.get(index as usize)?;
        if key == 0 || stand.load(Ordering::Relaxed) != key {
            return None;
        }
        let word = self.stand_word.get(index as usize)?.load(Ordering::Relaxed);
        noneutral::stand_way(word, self.raw_in(index).unwrap_or(0))
    }

    fn note_stand(&self, index: u32, key: u64, way: noneutral::Way) {
        let (Some(stand), Some(word)) = (self.stand.get(index as usize), self.stand_word.get(index as usize)) else {
            return;
        };
        stand.store(key, Ordering::Relaxed);
        word.store(noneutral::stand_word(self.raw_in(index).unwrap_or(0), way), Ordering::Relaxed);
    }

    fn showed(&self, index: u32, shown: u64, before: noneutral::Before) -> noneutral::Showed {
        use noneutral::Showed;
        if shown != 0 {
            return match before {
                noneutral::Before::Nothing => Showed::OtherDimension,
                _ => Showed::OtherTexture,
            };
        }
        let Some(raw) = self.raw_in(index) else {
            return Showed::Nothing;
        };
        if is_neutral(raw) { Showed::Neutral } else { Showed::Unmade }
    }

    pub(crate) fn table_slot_unmade(&self, index: u32, view: &View, read: bool) {
        use noneutral::{Class, Site, Way};
        let class = noneutral::class(view);
        noneutral::unmade(unmade_why(view));
        let shows = |heap: &Self| if heap.raw_in(index).is_some_and(is_neutral) { Way::Neutral } else { Way::Null };
        if !noneutral::on() {
            noneutral::count(Site::Table, class, shows(self), None, read);
            return;
        }
        let kept = if read && matches!(class, Class::Texture | Class::Target) {
            let began = std::time::Instant::now();
            let kept = make_twinned(view, self.at(index), self.twin(index), None);
            noneutral::COUNTS.upload_ns.fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
            kept
        } else {
            None
        };
        if let Some(kept) = kept {
            self.put(index);
            self.twin_made(index, twinned(view));
            self.write_stride(index, view_stride_word(view));
            self.keep(index, kept);
            noneutral::count(Site::Table, class, Way::Upload, None, read);
            return;
        }
        let tiny = match class {
            Class::Texture => noneutral::tiny_view(view, self.at(index)).map_err(Some),
            _ => Err(None),
        };
        let (way, kept) = match tiny {
            Ok(tiny) => (Way::Tiny, Some(tiny)),
            Err(why) => match class {
                Class::Texture | Class::Target => match noneutral::zero_view(view, self.at(index)) {
                    Some(zero) => {
                        if let Some(why) = why {
                            noneutral::COUNTS.zero_why[why as usize].fetch_add(1, Ordering::Relaxed);
                        }
                        (Way::Zero, Some(zero))
                    }
                    None if class == Class::Target => {
                        null_for(view, self.at(index));
                        (Way::Null, None)
                    }
                    None => {
                        noneutral::count(Site::Table, class, shows(self), None, read);
                        return;
                    }
                },
                _ => {
                    null_for(view, self.at(index));
                    (Way::Null, None)
                }
            },
        };
        self.put(index);
        self.twin_made(index, false);
        self.keep(index, kept);
        noneutral::count(Site::Table, class, way, None, read);
    }

    pub(crate) fn texture_slot_show_ahead(&self, job: &crate::texture::ahead::Job, index: u32, handle: u64, key: u64) {
        if !self.show_later(index, handle, key) {
            return;
        }
        let heap = std::ptr::from_ref(self) as usize;
        let late = Some(crate::frame::current());
        job.then(move || {
            let flip = Flip { after: 0, heap, index, handle, key, late, force: false };
            FLIPS.lock().unwrap_or_else(|e| e.into_inner()).push(flip);
        });
    }

    pub(crate) fn mirror_after(&self, list: &crate::host::HostList, index: u32, handle: u64) {
        if show_after()
            && !crate::texture::BAKING.get()
            && index < self.count
            && !self.texture_slot_made_from(index, handle)
            && let Some((view, key)) = self.prepare_texture_slot(index, handle)
            && let Some(View::Shader(resource, _)) = placed_texture(&view).or(Some(view))
            && crate::resource::buffer_bytes(resource as crate::object::This).is_none()
            && crate::resource::host_resource(resource as crate::object::This).is_some_and(crate::pool::fresh)
            && !crate::texture::ahead::there(resource as crate::object::This)
        {
            return self.texture_slot_show_after(list, index, handle, key);
        }
        self.mirror(index, handle, true);
    }

    fn flip(&self, list: &crate::host::HostList, index: u32, handle: u64, key: u64, late: Option<u64>, force: bool) {
        use std::sync::atomic::Ordering::{Relaxed, Release};
        let heap = std::ptr::from_ref(self) as usize;
        let id = NEXT_PENDING_FLIP.fetch_add(1, Relaxed);
        let origin = (std::ptr::from_ref(list) as usize, list.epoch());
        {
            let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            pending.push(PendingListFlip {
                id,
                origin,
                flip: Flip { after: 0, heap, index, handle, key, late, force },
            });
            PENDING_LIST_COUNT.store(pending.len(), Release);
        }
        struct PendingGuard(u64);
        impl PendingGuard {
            fn id(&self) -> u64 {
                self.0
            }
        }
        impl Drop for PendingGuard {
            fn drop(&mut self) {
                remove_pending_list_flip(self.0);
            }
        }
        let guard = PendingGuard(id);
        list.defer_host(move || {
            let Some(mut flip) = take_pending_list_flip(guard.id()) else {
                return;
            };
            flip.after = crate::host::submissions().0;
            FLIPS.lock().unwrap_or_else(|e| e.into_inner()).push(flip);
        });
    }

    pub(crate) fn needs_gpu_settle_for_bake(&self) -> bool {
        let own = std::ptr::from_ref(self) as usize;
        let finished = crate::host::submissions().1;
        if PENDING_LIST_COUNT.load(std::sync::atomic::Ordering::Acquire) > 0 {
            let pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            if pending.iter().any(|p| p.flip.heap == own) {
                return true;
            }
        }
        {
            let flips = FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            if flips.iter().any(|f| f.heap == own && f.after > finished) {
                return true;
            }
        }
        let after = RESHOWN_AFTER.lock().unwrap_or_else(|e| e.into_inner());
        after.iter().any(|&(at, _)| at > finished)
    }

    pub(crate) fn take_pending_list_flips(&self) -> Vec<PendingListFlip> {
        if PENDING_LIST_COUNT.load(std::sync::atomic::Ordering::Acquire) == 0 {
            return Vec::new();
        }
        let own = std::ptr::from_ref(self) as usize;
        let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
        let (mine, rest): (Vec<PendingListFlip>, Vec<PendingListFlip>) =
            pending.drain(..).partition(|p| p.flip.heap == own);
        *pending = rest;
        PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
        mine
    }

    pub(crate) fn restore_pending_list_flip(&self, item: PendingListFlip) {
        let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
        pending.push(item);
        PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn slot_still_at(&self, handle: u64, key: u64) -> bool {
        key != 0 && record_key(handle) == key
    }

    pub(crate) fn prepare_texture_slot(&self, index: u32, handle: u64) -> Option<(View, u64)> {
        if index >= self.count {
            return None;
        }
        let key = record_key(handle);
        let view = (key != 0).then(|| view_at(key as u32, (key >> 32) as u32)).flatten()?;
        Some((view, key))
    }

    pub(crate) fn publish_uploaded_slot(&self, index: u32, handle: u64, key: u64) -> bool {
        if index >= self.count || key == 0 {
            return false;
        }
        let (published, stale) = {
            let _made = self.made.lock(index);
            if self.made.get(index) == Some(key) {
                return false;
            }
            if record_key(handle) != key {
                return false;
            }
            let Some(view) = view_at(key as u32, (key >> 32) as u32) else {
                return false;
            };
            let stale = self.note_buffer(index, Some(&view), true);
            if let Some(kept) = make(&view, self.at(index)) {
                self.put(index);
                self.quick_is(index, 0);
                self.clear_twin(index);
                if leila_shader::emit::view_start_remainder() {
                    self.write_stride(index, view_stride_word(&view));
                }
                self.made.set(index, key);
                self.keep(index, kept);
                (true, stale)
            } else {
                (false, stale)
            }
        };
        self.unmake_stale(index, stale);
        published
    }

    pub(crate) fn texture_slots_flip(&self) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        noneutral::tick();
        let finished = crate::host::submissions().1;
        let ready: Vec<Flip> = {
            let mut flips = FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            if flips.is_empty() {
                return 0;
            }
            let own = std::ptr::from_ref(self) as usize;
            let (ready, wait): (Vec<Flip>, Vec<Flip>) =
                flips.drain(..).partition(|f| f.after <= finished && f.heap == own);
            *flips = wait;
            ready
        };
        {
            let mut pending = NEW_PENDING.lock().unwrap_or_else(|e| e.into_inner());
            if !pending.is_empty() {
                for f in &ready {
                    pending.remove(&(f.heap, f.index, f.key));
                }
            }
        }
        let mut flipped = 0;
        let mut late_flipped = 0;
        for f in ready {
            let _made = self.made.lock(f.index);
            let Some(shown) = self.made.get(f.index) else {
                continue;
            };
            if shown == f.key && !f.force {
                continue;
            }
            if f.force {
                crate::resource::PARK_CHECK[crate::resource::CHECK_FLIPPED].fetch_add(1, Relaxed);
            }
            let view = view_at(f.key as u32, (f.key >> 32) as u32);
            let there = shown != 0 || f.late.is_some();
            let (true, true, Some(view)) = (f.key != 0 && record_key(f.handle) == f.key, there, view) else {
                FLIPPED[1].fetch_add(1, Relaxed);
                LATE[4].fetch_add(u64::from(f.late.is_some()), Relaxed);
                continue;
            };
            if f.late.is_some()
                && let View::Placed(_, resource, desc) = &view
            {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let len = crate::resource::placed_bytes(resource).unwrap_or(1);
                if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                    LATE[4].fetch_add(1, Relaxed);
                    if flip_requeue() {
                        drop(_made);
                        self.texture_slot_sampled_again(f.index);
                    }
                    continue;
                }
            }
            if let Some(kept) = make(&view, self.at(f.index)) {
                #[cfg(feature = "diagnostics")]
                note_before(f.index, shown, if f.late.is_some() { "shown after its upload" } else { "flip" });
                self.put(f.index);
                if leila_shader::emit::view_start_remainder() {
                    self.write_stride(f.index, view_stride_word(&view));
                }
                #[cfg(feature = "diagnostics")]
                let was = shown;
                self.quick_is(f.index, 0);
                self.made.set(f.index, f.key);
                self.keep(f.index, kept);
                if f.force
                    && let Some(View::Shader(resource, _)) = placed_texture(&view).or_else(|| Some(view.clone()))
                {
                    crate::resource::park_moved_shown(resource as crate::object::This);
                }
                #[cfg(feature = "diagnostics")]
                if f.late.is_some() && was != 0 {
                    same_bytes(was, f.key);
                }
                if let Some(since) = f.late {
                    late_flipped += 1;
                    let frames = crate::frame::current().saturating_sub(since);
                    let n = LATE[0].fetch_add(1, Relaxed) + 1;
                    let all = LATE[1].fetch_add(frames, Relaxed) + frames;
                    let most = LATE[2].fetch_max(frames, Relaxed).max(frames);
                    if n == 1 || n.is_multiple_of(5000) {
                        tracing::info!(
                            "slots shown after their texture's upload (LEILA_SHOW_AFTER=1), since the start: {n}, {:.2} frames after they were asked for, the longest {most}; the neutral texture meanwhile in {}; {} not shown any more by then",
                            all as f64 / n as f64,
                            LATE[3].load(Relaxed),
                            LATE[4].load(Relaxed)
                        );
                    }
                } else {
                    flipped += 1;
                }
            }
        }
        FLIPPED[0].fetch_add(flipped as u64, Relaxed);
        flipped + late_flipped
    }

    pub(crate) fn slots_showing(
        &self,
        raws: &std::collections::HashSet<usize>,
        frame: u64,
        cutoff: u64,
    ) -> Vec<(u32, usize, u64, bool, bool, bool)> {
        self.kept
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                let i = i as u32;
                let (raw, key) = {
                    let r = slot.lock().unwrap_or_else(|e| e.into_inner());
                    let raw = windows::core::Interface::as_raw(r.as_ref()?) as usize;
                    if !raws.contains(&raw) {
                        return None;
                    }
                    (raw, self.made.get(i).unwrap_or(0))
                };
                let title = i < self.count && !self.sampler;
                let ok = title && tabled_out() && self.tabled_stamp(i) != 0;
                Some((i, raw, key, ok, seen_since(self.tabled_stamp(i), cutoff, frame), title && !ok))
            })
            .collect()
    }

    pub(crate) fn slots_stamped(&self, raws: &std::collections::HashSet<usize>) -> Vec<(u32, usize, bool, u32, u32)> {
        self.kept
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                let i = i as u32;
                let raw = {
                    let r = slot.lock().unwrap_or_else(|e| e.into_inner());
                    windows::core::Interface::as_raw(r.as_ref()?) as usize
                };
                if !raws.contains(&raw) {
                    return None;
                }
                let title = i < self.count && !self.sampler;
                Some((i, raw, title, self.tabled_stamp(i) & !TABLED_READ, self.table_read_stamp(i)))
            })
            .collect()
    }

    pub(crate) fn slot_stamped(&self, index: u32) -> (Option<usize>, u32, u32) {
        (self.raw_in(index), self.tabled_stamp(index) & !TABLED_READ, self.table_read_stamp(index))
    }

    pub(crate) fn table_read_stamp(&self, index: u32) -> u32 {
        self.table_read
            .get(index as usize)
            .map_or(0, |s| s.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub(crate) fn hurry_residency(&self) {
        self.hurry.pending.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn slot_still_evictable(&self, slot: &super::EvictionSlot, raw: usize, frame: u64, cutoff: u64) -> bool {
        let index = slot.index;
        let title = index < self.count && !self.sampler;
        let stamp = self.tabled_stamp(index);
        let ok = title && tabled_out() && stamp != 0;
        self.id == slot.heap_id && self.made.get(index) == Some(slot.key) && self.raw_in(index) == Some(raw)
            && !seen_since(stamp, cutoff, frame) && if slot.indexed { title && !ok } else { ok }
    }

    pub(crate) fn texture_slot_sampled_again(&self, index: u32) {
        let frame = crate::frame::current();
        self.bump_slot_state(index, true);
        self.queue(super::queue_site::WRITE).written(index, frame, 0, false);
    }

    pub(crate) fn texture_slots_due_now(&self, slots: &[u32], frame: u64) -> Vec<(u32, u64)> {
        if self.sampler || slots.is_empty() {
            return Vec::new();
        }
        let mut textures = self.queue(super::queue_site::MADE_DUE);
        slots
            .iter()
            .filter(|&&index| index < self.count)
            .map(|&index| {
                textures.changed(index, frame, frame);
                (index, textures.writes)
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn lock_made_for_test(&self, index: u32) -> std::sync::MutexGuard<'_, ()> {
        self.made.lock(index)
    }

    pub(crate) fn texture_slot_evicted(&self, slot: &super::EvictionSlot, raw: usize) -> Option<bool> {
        if self.id != slot.heap_id {
            return None;
        }
        let index = slot.index;
        let _made = self.made.try_lock(index)?;
        let key = self.made.get(index).unwrap_or(0);
        if key == 0 {
            return (self.raw_in(index) != Some(raw)).then_some(false);
        }
        if key != slot.key || self.raw_in(index) != Some(raw) {
            return None;
        }
        self.texture_slot_here(index);
        self.unmake(index);
        Some(true)
    }

    pub(crate) fn texture_slot_evicted_raw(&self, index: u32, expected_raw: Option<usize>) -> Option<bool> {
        let _made = self.made.try_lock(index)?;
        if self.made.get(index).is_none_or(|key| key == 0) {
            return Some(false);
        }
        if let Some(expected) = expected_raw {
            let matches = self.kept.get(index as usize).is_some_and(|slot| {
                let r = slot.lock().unwrap_or_else(|e| e.into_inner());
                r.as_ref().map(|res| windows::core::Interface::as_raw(res) as usize) == Some(expected)
            });
            if !matches {
                return Some(false);
            }
        }
        self.texture_slot_here(index);
        self.unmake(index);
        Some(true)
    }

    pub(crate) fn texture_slot_here(&self, index: u32) {
        let mut away = self.away.lock().unwrap_or_else(|e| e.into_inner());
        if !away.is_empty() {
            away.remove(&index);
        }
    }

    fn unmake(&self, index: u32) {
        self.quick_is(index, 0);
        let Some(key) = self.made.get(index) else {
            return;
        };
        self.made.set(index, 0);
        if key == 0 {
            return;
        }
        let kept = match view_at(key as u32, (key >> 32) as u32) {
            Some(view) => neutral_for(&view, self.at(index)),
            None => {
                null_view(self.at(index));
                None
            }
        };
        noneutral::LET_GO.fetch_add(u64::from(kept.is_some()), Ordering::Relaxed);
        self.put(index);
        self.clear_twin(index);
        self.write_stride(index, 0);
        self.keep(index, kept);
    }

    fn unmake_neutral(&self, index: u32) {
        self.quick_is(index, 0);
        let Some(key) = self.made.get(index) else {
            return;
        };
        self.made.set(index, 0);
        if key == 0 {
            return;
        }
        let kept = match view_at(key as u32, (key >> 32) as u32) {
            Some(view) => neutral_for(&view, self.at(index)),
            None => {
                null_view(self.at(index));
                None
            }
        };
        noneutral::LET_GO.fetch_add(u64::from(kept.is_some()), Ordering::Relaxed);
        self.put(index);
        self.clear_twin(index);
        self.write_stride(index, 0);
        self.keep(index, kept);
    }

    fn unmake_stale(&self, index: u32, stale: Vec<(u32, u64)>) {
        for (slot, key) in stale {
            if slot == index || key == 0 {
                continue;
            }
            let _made = self.made.lock(slot);
            if self.made.get(slot) == Some(key) {
                self.unmake(slot);
            }
        }
    }

    pub(crate) fn texture_slot_tabled(&self, index: u32, read: bool) {
        self.tabled_in(index, read, crate::frame::current());
    }

    fn tabled_in(&self, index: u32, read: bool, frame: u64) {
        self.tabled_in_as(index, read, frame, tabled_reread());
    }

    fn tabled_in_as(&self, index: u32, read: bool, frame: u64, reread: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(stamp) = self.tabled.get(index as usize) else {
            return;
        };
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        let old = stamp.load(Relaxed);
        if !read {
            if old & !TABLED_READ != now {
                stamp.store(now, Relaxed);
            }
            return;
        }
        if let Some(read_at) = self.table_read.get(index as usize)
            && read_at.load(Relaxed) != now
        {
            read_at.store(now, Relaxed);
        }
        if old != now | TABLED_READ {
            stamp.store(now | TABLED_READ, Relaxed);
            if tabled_out() {
                if self.slot_state_keeps(index) {
                    self.bump_slot_state(index, false);
                }
                if self.queued(index) == Some(false) {
                    not_taken(super::queue_site::TABLE);
                    return;
                }
                let mut textures = self.queue(super::queue_site::TABLE);
                if textures.take_out(index) {
                    TABLED_WRITES[1].fetch_add(1, Relaxed);
                }
            }
        } else if tabled_out() && reread {
            if self.slot_state_keeps(index) {
                self.bump_slot_state(index, false);
            }
            if self.queued(index) == Some(true) {
                let mut textures = self.queue(super::queue_site::TABLE);
                if textures.take_out(index) {
                    TABLED_WRITES[1].fetch_add(1, Relaxed);
                    TABLED_WRITES[2].fetch_add(1, Relaxed);
                }
            }
        }
    }

    pub(crate) fn texture_slot_queued(&self, index: u32) -> bool {
        self.queued(index) == Some(true)
    }

    fn tabled_lately(&self, index: u32, frame: u64) -> bool {
        let stamp = self.tabled_stamp(index) & !TABLED_READ;
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        tabled_out() && stamp != 0 && u64::from(now.wrapping_sub(stamp)) <= TABLED_FRAMES
    }

    fn tabled_stamp(&self, index: u32) -> u32 {
        self.tabled
            .get(index as usize)
            .map_or(0, |s| s.load(std::sync::atomic::Ordering::Relaxed))
    }

    #[cfg(test)]
    fn queue_texture(&self, index: u32, texture: bool, seen: bool, frame: u64) {
        self.queue_texture_inner(index, texture, seen, frame, None);
    }

    fn slot_state_keeps(&self, index: u32) -> bool {
        self.slot_state
            .get(index as usize)
            .is_some_and(|a| a.load(std::sync::atomic::Ordering::Acquire) & 1 != 0)
    }

    fn bump_slot_state(&self, index: u32, keeps: bool) -> u32 {
        let Some(atom) = self.slot_state.get(index as usize) else {
            return u32::from(keeps);
        };
        let mut prev = atom.load(std::sync::atomic::Ordering::Relaxed);
        loop {
            let next = (prev.wrapping_add(2) & !1) | u32::from(keeps);
            match atom.compare_exchange_weak(
                prev,
                next,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::Relaxed,
            ) {
                Ok(_) => {
                    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
                    return next;
                }
                Err(cur) => prev = cur,
            }
        }
    }

    fn queue_texture_inner(
        &self,
        index: u32,
        texture: bool,
        seen: bool,
        frame: u64,
        mut batch: Option<&mut QueueBatch>,
    ) {
        if let Some(batch) = batch.as_deref_mut()
            && batch.has_slot(index)
        {
            batch.flush(self);
        }
        let stamp = if tabled_out() { self.tabled_stamp(index) } else { 0 };
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        let lately = stamp != 0 && u64::from(now.wrapping_sub(stamp & !TABLED_READ)) <= TABLED_FRAMES;
        let read_now = seen && stamp == now | TABLED_READ;
        let keeps = texture && !read_now;
        let unchanged_if_queued = match (keeps, seen) {
            (true, true) => Some(true),
            (true, false) => None,
            (false, _) => Some(false),
        };
        let slot_keeps_matches = self
            .slot_state
            .get(index as usize)
            .is_none_or(|a| (a.load(std::sync::atomic::Ordering::Acquire) & 1 != 0) == keeps);
        if slot_keeps_matches && unchanged_if_queued.is_some() && self.queued(index) == unchanged_if_queued {
            not_taken(super::queue_site::WRITE);
            return;
        }
        let state = self.bump_slot_state(index, keeps);
        if unchanged_if_queued.is_some() && self.queued(index) == unchanged_if_queued {
            not_taken(super::queue_site::WRITE);
            return;
        }
        if let Some(batch) = batch {
            if keeps {
                let due = if lately && !seen {
                    TABLED_WRITES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    frame + TABLED_GRACE
                } else {
                    0
                };
                batch.push(self, QueueOp::Write { index, state, frame, due, seen });
                return;
            }
            match self.texture_slot_write(index) {
                Some(0) => {
                    not_taken(super::queue_site::WRITE);
                    return;
                }
                Some(write) => {
                    batch.push(self, QueueOp::RemoveIf { index, state, write, frame });
                    return;
                }
                None => {}
            }
        }
        let mut textures = self.queue(super::queue_site::WRITE);
        if keeps {
            let due = if lately && !seen {
                TABLED_WRITES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                frame + TABLED_GRACE
            } else {
                0
            };
            textures.written(index, frame, due, seen);
        } else {
            textures.remove(index);
        }
    }

    pub(crate) fn slot_tabled(&self, index: u32) {
        self.tabled_in(index, false, crate::frame::current());
    }

    pub(crate) fn buffer_slots(&self) -> Vec<u32> {
        self.buffers.all(|_| true)
    }

    pub(crate) fn buffer_slots_of(&self, part: u32, parts: u32) -> Vec<u32> {
        if crate::asked_for!("LEILA_RYZEN_PREP") {
            self.buffers.partition(part, parts)
        } else {
            self.buffers.all(|slot| slot % parts == part)
        }
    }

    #[allow(dead_code)]
    pub(crate) fn mirror_for_pass(&self, index: u32, handle: u64) -> Option<View> {
        if !crate::asked_for!("LEILA_HEAP_LOOK_QUIET") {
            return self.mirror(index, handle, true);
        }
        FOR_PASS.set(true);
        let view = self.mirror(index, handle, true);
        FOR_PASS.set(false);
        view
    }

    pub(crate) fn buffer_changes(&self) -> Vec<u32> {
        self.changed.take()
    }

    fn note_buffer(&self, index: u32, view: Option<&View>, seen: bool) -> Vec<(u32, u64)> {
        self.note_buffer_inner(index, view, seen, None)
    }

    fn note_buffer_inner(
        &self,
        index: u32,
        view: Option<&View>,
        seen: bool,
        batch: Option<&mut QueueBatch>,
    ) -> Vec<(u32, u64)> {
        self.note_buffer_at(index, view, seen, crate::frame::current(), batch)
    }

    fn note_buffer_at(
        &self,
        index: u32,
        view: Option<&View>,
        seen: bool,
        frame: u64,
        mut batch: Option<&mut QueueBatch>,
    ) -> Vec<(u32, u64)> {
        if self.sampler {
            return Vec::new();
        }
        let texture = match view {
            Some(View::Placed(false, resource, _)) if resource[0] != 1 => {
                PLACED_TEXTURE_SLOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                true
            }
            Some(View::Shader(r, _)) if crate::resource::buffer_bytes(*r as crate::object::This).is_none() => {
                OBJECT_TEXTURE_SLOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                queue_host_textures() || crate::resource::title_fills(*r as crate::object::This) || {
                    host_texture_left_out();
                    false
                }
            }
            _ => false,
        };
        self.queue_texture_inner(index, texture, seen, frame, batch.as_deref_mut());
        let placed_view = match view {
            Some(View::Placed(false, resource, desc))
                if resource[0] != 1 && !self.tabled_lately(index, frame) =>
            {
                let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let held = crate::resource::placed_bytes_from(resource, crate::resource::first_mip(desc));
                Some((resource, at, desc[4], held.map_or(u64::MAX, |held| at.saturating_add(held))))
            }
            _ => None,
        };
        let in_spans = |index: u32| {
            let bit = 1u64 << (index % 64);
            self.spanned.0.get(index as usize / 64).is_none_or(|w| w.load(std::sync::atomic::Ordering::Acquire) & bit != 0)
        };
        let stale = if placed_view.is_none() && !in_spans(index) && spans_quick() {
            SPANS_QUICK[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Vec::new()
        } else {
            use std::sync::atomic::Ordering::Relaxed;
            SPANS_QUICK[1].fetch_add(1, Relaxed);
            let mut placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            let span = placed_view.and_then(|(resource, start, first, held)| {
                Some((start, start.saturating_add(placed.bytes(resource)?), first, held))
            });
            match span {
                Some((start, end, first, held)) => {
                    SPANNED[0].fetch_min(start, Relaxed);
                    SPANNED[1].fetch_max(end, Relaxed);
                    placed.rule = stale_rule();
                    self.spanned.put(index);
                    let stale = placed.note(index, start, end, !seen);
                    placed.shows(index, first, held);
                    stale.into_iter().map(|slot| (slot, self.made.get(slot).unwrap_or(0))).collect()
                }
                None => {
                    placed.forget(index);
                    self.spanned.remove(index);
                    Vec::new()
                }
            }
        };
        if !stale.is_empty() {
            if let Some(batch) = batch {
                batch.flush(self);
            }
            STALE[0].fetch_add(stale.len() as u64, std::sync::atomic::Ordering::Relaxed);
            for &(slot, _) in &stale {
                if self.slot_state_keeps(slot) {
                    self.bump_slot_state(slot, false);
                }
            }
            let queued: Vec<u32> = stale.iter().map(|&(slot, _)| slot).filter(|&slot| self.queued(slot) != Some(false)).collect();
            if queued.is_empty() {
                not_taken(super::queue_site::STALE);
            } else {
                let mut textures = self.queue(super::queue_site::STALE);
                for slot in queued {
                    textures.remove(slot);
                }
            }
        }
        let (stride, kind) = view.map_or((None, 0), view_stride_and_kind);
        if !leila_shader::emit::view_start_remainder() {
            self.write_stride(index, stride.unwrap_or(0) | kind);
        }
        let was = if stride.is_some() {
            self.buffers.put(index);
            true
        } else {
            self.buffers.remove(index)
        };
        if was && !FOR_PASS.get() {
            self.changed.put(index);
        }
        stale
    }

    #[inline]
    fn write_stride(&self, index: u32, word: u32) {
        if let Some((_, _, data)) = &self.strides
            && index < leila_shader::emit::SLOT_STRIDES_COUNT
        {
            unsafe {
                let entry = (*data as *mut u32).add(index as usize);
                if index < self.count && leila_shader::emit::view_start_remainder() {
                    if self.published_strides.contains(index) {
                        let old = entry.read_volatile();
                        if (old ^ word) & leila_shader::emit::VIEW_START_MASK != 0 {
                            viewstart::REWRITTEN.fetch_add(1, Ordering::Relaxed);
                        }
                    } else {
                        self.published_strides.put(index);
                    }
                }
                entry.write_volatile(word);
            }
        }
    }

    fn write_view_address(&self, index: u32, address: u64, size: u32) {
        let Some((_, _, data)) = &self.strides else { return };
        if index >= self.count {
            return;
        }
        if address != 0 {
            self.addressed.put(index);
        } else if !self.addressed.remove(index) {
            return;
        }
        if leila_shader::emit::size_from_table() && index < leila_shader::emit::SLOT_STRIDES_COUNT {
            unsafe {
                let sizes = (*data as *mut u8).add(VIEW_SIZES_OFFSET as usize).cast::<u32>();
                sizes.add(index as usize).write_volatile(if address == 0 { 0 } else { size });
            }
        }
        unsafe {
            if self.strides_wb {
                let table = (*data as *const u8).add(VIEW_ADDRESSES_OFFSET as usize).cast::<std::sync::atomic::AtomicU64>();
                (*table.add(index as usize + 1)).store(address, Ordering::Release);
            } else {
                let table = (*data as *mut u8).add(VIEW_ADDRESSES_OFFSET as usize).cast::<u64>();
                table.add(index as usize + 1).write_volatile(address);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn copied_view_address(&self, index: u32, handle: u64) {
        let _held = self.made.lock(index);
        let mut record = [[0; 4]; 3];
        let (key, address, size) = if crate::host::read_into(handle as *const u8, record.as_flattened_mut())
            && let [VIEW_TAG, i, generation] = record.map(u32::from_le_bytes)
        {
            let address = if self.strides.is_some() && index < self.count {
                super::view_address_at(i, generation)
            } else {
                0
            };
            (u64::from(generation) << 32 | u64::from(i), address, super::view_size_at(i, generation))
        } else {
            (0, 0, 0)
        };
        if let Some(quick) = self.quick.get(index as usize) {
            let cur = quick.load(Ordering::Acquire);
            if cur != 0 && cur != key {
                quick.store(0, Ordering::Release);
            }
        }
        self.write_view_address(index, address, size);
    }

    pub(super) fn copied_view_address_sync(&self, index: u32, handle: u64, seen: [u32; 3], in_place: bool) {
        let seen_key = u64::from(seen[2]) << 32 | u64::from(seen[1]);
        let has_table = self.strides.is_some() && index < self.count;
        let quick_stale = self.quick.get(index as usize).is_some_and(|q| {
            let cur = q.load(Ordering::Acquire);
            cur != 0 && cur != seen_key
        });
        let seen_addr = if has_table {
            super::view_address_at(seen[1], seen[2])
        } else {
            0
        };
        if !quick_stale {
            if seen_addr == 0 && !self.addressed.contains(index) {
                return;
            }
            if self.strides_wb
                && !leila_shader::emit::size_from_table()
                && let Some((_, _, data)) = &self.strides
                && index < self.count
            {
                let cur = unsafe {
                    let table = (*data as *const u8).add(VIEW_ADDRESSES_OFFSET as usize).cast::<std::sync::atomic::AtomicU64>();
                    (*table.add(index as usize + 1)).load(Ordering::Acquire)
                };
                if cur == seen_addr && (seen_addr == 0 || self.addressed.contains(index)) {
                    return;
                }
            }
        }
        let _held = self.made.lock(index);
        let mut record = [[0u8; 4]; 3];
        let read_ok = if in_place && crate::safecopy::on() {
            unsafe { crate::safecopy::copy(record.as_mut_ptr().cast::<u8>(), handle as *const u8, 12) }
        } else {
            crate::host::read_into(handle as *const u8, record.as_flattened_mut())
        };
        let (key, address, size) = if read_ok && let [VIEW_TAG, i, generation] = record.map(u32::from_le_bytes) {
            let address = if !has_table {
                0
            } else if [VIEW_TAG, i, generation] == seen && (generation >> super::KIND_SHIFT) != 0 {
                seen_addr
            } else {
                super::view_address_at(i, generation)
            };
            (u64::from(generation) << 32 | u64::from(i), address, super::view_size_at(i, generation))
        } else {
            (0, 0, 0)
        };
        if let Some(quick) = self.quick.get(index as usize) {
            let cur = quick.load(Ordering::Acquire);
            if cur != 0 && cur != key {
                quick.store(0, Ordering::Release);
            }
        }
        self.write_view_address(index, address, size);
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn release(&self, id: u64, first: u32, n: u32, retire_resources: bool) {
        if id != self.id {
            return;
        }
        let Some(at) = first.checked_sub(self.count) else {
            return;
        };
        let mut retired = Vec::new();
        {
            let mut slots = self.next.lock().unwrap_or_else(|e| e.into_inner());
            if retire_resources {
                self.take_kept(&slots, at, n, &mut retired);
            }
            slots.release(at, n);
            self.free.store(slots.free(), std::sync::atomic::Ordering::Relaxed);
        }
        for resource in retired {
            crate::host::retire_resource(resource);
        }
    }

    fn take_kept(&self, slots: &DynamicSlots, at: u32, n: u32, retired: &mut Vec<ID3D12Resource>) {
        for slot in at..at.saturating_add(n).min(self.dynamic) {
            if slots.is_taken(slot) == Some(true) {
                self.take_kept_of(slot, retired);
            }
        }
    }

    fn take_kept_of(&self, slot: u32, retired: &mut Vec<ID3D12Resource>) {
        if let Some(kept) = self.kept.get((self.count + slot) as usize)
            && let Some(resource) = kept.lock().unwrap_or_else(|e| e.into_inner()).take()
        {
            retired.push(resource);
        }
    }

    pub(crate) fn release_batch(&self, id: u64, ranges: impl IntoIterator<Item = (u32, u32)>, retire_resources: bool) {
        if id != self.id {
            return;
        }
        let base = self.count;
        let ranges = ranges.into_iter().filter_map(|(first, n)| Some((first.checked_sub(base)?, n)));
        let mut retired = Vec::new();
        if retire_resources && kept_apart() {
            let ranges: Vec<(u32, u32)> = ranges.collect();
            let mut taken: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
            {
                let slots = self.next.lock().unwrap_or_else(|e| e.into_inner());
                for &(at, n) in &ranges {
                    for slot in at..at.saturating_add(n).min(self.dynamic) {
                        if slots.is_taken(slot) == Some(true) {
                            match taken.last_mut() {
                                Some((first, count)) if *first + *count == slot => *count += 1,
                                _ => taken.push((slot, 1)),
                            }
                        }
                    }
                }
            }
            for (first, count) in taken {
                for slot in first..first + count {
                    self.take_kept_of(slot, &mut retired);
                }
            }
            let mut slots = self.next.lock().unwrap_or_else(|e| e.into_inner());
            slots.release_batch(ranges);
            self.free.store(slots.free(), std::sync::atomic::Ordering::Relaxed);
        } else {
            let mut slots = self.next.lock().unwrap_or_else(|e| e.into_inner());
            if retire_resources {
                let ranges: Vec<(u32, u32)> = ranges.collect();
                for &(at, n) in &ranges {
                    self.take_kept(&slots, at, n, &mut retired);
                }
                slots.release_batch(ranges);
            } else {
                slots.release_batch(ranges);
            }
            self.free.store(slots.free(), std::sync::atomic::Ordering::Relaxed);
        }
        for resource in retired {
            crate::host::retire_resource(resource);
        }
    }

    #[cfg(test)]
    pub(crate) fn free_dynamic(&self) -> u32 {
        self.free.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn make_at(&self, index: u32, view: &View) -> bool {
        let mut bias = 0;
        let kept = make_twinned(view, self.at(index), self.twin(index), Some(&mut bias));
        let made = kept.is_some();
        let stand_in = if kept.is_none() {
            neutral_for(view, self.at(index))
        } else {
            if is_texture_view(view) {
                noneutral::count(noneutral::Site::Table, noneutral::class(view), noneutral::Way::Ready, None, false);
            }
            None
        };
        self.put(index);
        self.twin_made(index, kept.is_some() && twinned(view));
        self.write_stride(index, if kept.is_some() { view_stride_word(view) | (bias << leila_shader::emit::VIEW_START_SHIFT) } else { 0 });
        self.keep(index, kept.flatten().or(stand_in));
        made
    }

    pub(crate) fn placed_copy_at(&self, index: u32, view: &View, ring: &ID3D12Resource, at: u64) -> bool {
        let View::Placed(false, _, desc) = view else {
            return false;
        };
        let mut desc = srv_desc(desc[..10].try_into().unwrap_or(&[0; 10]));
        let width = unsafe {
            desc.Anonymous.Buffer.FirstElement = 0;
            ring.GetDesc().Width
        };
        let Some(kept) = buffer_srv_on(ring, at, width, desc, self.at(index), self.twin(index), None) else {
            return false;
        };
        self.put(index);
        self.twin_made(index, twinned(view));
        self.write_stride(index, view_stride_word(view));
        self.keep(index, kept);
        true
    }
}

pub(crate) struct CopyBatch {
    dst: [D3D12_CPU_DESCRIPTOR_HANDLE; 64],
    src: [D3D12_CPU_DESCRIPTOR_HANDLE; 64],
    len: usize,
}

impl CopyBatch {
    pub(crate) const fn new() -> Self {
        const ZERO: D3D12_CPU_DESCRIPTOR_HANDLE = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0 };
        Self { dst: [ZERO; 64], src: [ZERO; 64], len: 0 }
    }

    #[inline]
    fn push(&mut self, dst: D3D12_CPU_DESCRIPTOR_HANDLE, src: D3D12_CPU_DESCRIPTOR_HANDLE) {
        if self.len == 64 {
            self.flush();
        }
        self.dst[self.len] = dst;
        self.src[self.len] = src;
        self.len += 1;
    }

    pub(crate) fn flush(&mut self) {
        let n = self.len;
        if n == 0 {
            return;
        }
        self.len = 0;
        let Some(host) = host() else { return };
        unsafe {
            if n == 1 {
                host.device.CopyDescriptorsSimple(
                    1,
                    self.dst[0],
                    self.src[0],
                    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                );
            } else {
                host.device.CopyDescriptors(
                    n as u32,
                    self.dst.as_ptr(),
                    None,
                    n as u32,
                    self.src.as_ptr(),
                    None,
                    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                );
            }
        }
    }
}

impl Drop for CopyBatch {
    fn drop(&mut self) {
        self.flush();
    }
}

fn list_views_frame() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_LIST_VIEWS_FRAME"))
}

fn direct_dynamic_cbv() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_DIRECT_DYNAMIC_CBV"))
}

pub(crate) fn fast_list_views() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_FAST_LIST_VIEWS"))
}

pub(crate) type CachedBufCopy = (std::sync::Arc<crate::shadow::Shadow>, u64, u64);

impl HostHeap {
    pub(crate) fn make_listed_batched(
        &self,
        recording: u64,
        list_epoch: u64,
        tested_depth: usize,
        words: [u32; 3],
        index: u32,
        batch: &mut CopyBatch,
    ) -> Option<(Listed, Option<CachedBufCopy>)> {
        self.make_listed_inner(recording, list_epoch, tested_depth, words, index, Some(batch))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn make_listed(&self, recording: u64, words: [u32; 3], index: u32) -> Option<Listed> {
        self.make_listed_inner(recording, 0, 0, words, index, None).map(|(l, _)| l)
    }

    fn make_listed_inner(
        &self,
        recording: u64,
        list_epoch: u64,
        tested_depth: usize,
        words: [u32; 3],
        index: u32,
        mut batch: Option<&mut CopyBatch>,
    ) -> Option<(Listed, Option<CachedBufCopy>)> {
        if self.sampler {
            return None;
        }
        let fast = fast_list_views();
        LIST_VIEWS.with(|views| {
            let mut views = views.borrow_mut();
            if views.is_none() {
                *views = Some(ListViews::new()?);
            }
            let views = views.as_mut()?;
            let shadow_gen = crate::shadow::changes();
            if list_views_frame() {
                let frame = crate::frame::current();
                let need_clear = if fast {
                    views.frame != frame || (2 * views.made.len() as u32) >= ListViews::SLOTS
                } else {
                    views.frame != frame
                        || views.shadow_gen != shadow_gen
                        || (2 * views.made.len() as u32) >= ListViews::SLOTS
                };
                if need_clear {
                    if let Some(b) = batch.as_deref_mut() {
                        b.flush();
                    }
                    views.frame = frame;
                    views.shadow_gen = shadow_gen;
                    views.made.clear();
                }
                views.recording = recording;
            } else if views.recording != recording {
                if let Some(b) = batch.as_deref_mut() {
                    b.flush();
                }
                views.recording = recording;
                views.made.clear();
            }
            let twins = self.twins.get(index as usize).is_some();
            let emit = |made: &ListView,
                        views: &ListViews,
                        batch: &mut Option<&mut CopyBatch>|
             -> (Listed, Option<CachedBufCopy>) {
                let src_main = views.slot(made.at);
                if let Some(b) = batch.as_deref_mut() {
                    #[cfg(feature = "diagnostics")]
                    if let Some(written) = self.written.get(index as usize) {
                        written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
                    }
                    let dst = if fast { self.cpu_unsettled(index) } else { self.cpu(index) };
                    b.push(dst, src_main);
                } else {
                    self.copy_from(index, src_main);
                }
                if made.twin && twins {
                    let src_twin = views.slot(made.at + 1);
                    if let Some(b) = batch.as_deref_mut() {
                        #[cfg(feature = "diagnostics")]
                        if let Some(written) = self.written.get((self.raw + index) as usize) {
                            written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
                        }
                        let dst = if fast { self.cpu_unsettled(self.raw + index) } else { self.cpu(self.raw + index) };
                        b.push(dst, src_twin);
                    } else {
                        self.copy_from(self.raw + index, src_twin);
                    }
                    self.twins[index as usize].store(true, std::sync::atomic::Ordering::Relaxed);
                } else {
                    self.clear_twin(index);
                }
                self.write_stride(index, made.stride_word);
                self.keep_ref(index, made.kept.as_ref());
                let mut listed = made.listed;
                if listed.ready_recording != recording {
                    listed.ready = (0, 0, false);
                    listed.tabled = None;
                    listed.ready_recording = recording;
                }
                let buf_copy = if fast
                    && !listed.texture
                    && (listed.ready.0 != list_epoch || listed.ready.1 != tested_depth)
                {
                    made.buf_copy.clone()
                } else {
                    None
                };
                (listed, buf_copy)
            };
            if fast {
                let views_start = views.start;
                let views_step = views.step;
                if let Some(made) = views.made.get_mut(&words) {
                    if !made.listed.texture && made.shadow_gen != shadow_gen {
                        use windows::core::Interface;
                        let new_buf = if matches!(made.view, View::Placed(..)) && placed_texture(&made.view).is_none() {
                            buffer_copy(&made.view)
                        } else {
                            None
                        };
                        let check_buf = if new_buf.is_some() {
                            new_buf.as_ref().map(|(s, _, _)| s.buffer.as_raw())
                        } else {
                            buffer_copy(&made.view).map(|(s, _, _)| s.buffer.as_raw())
                        };
                        let same_backing = match (&made.kept, check_buf) {
                            (Some(kept), Some(raw)) => kept.as_raw() == raw,
                            (None, None) => true,
                            _ => false,
                        };
                        if same_backing {
                            made.shadow_gen = shadow_gen;
                            made.buf_copy = new_buf;
                        } else {
                            if let Some(b) = batch.as_deref_mut() {
                                b.flush();
                            }
                            let at = made.at;
                            let slot_main = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: views_start + at as usize * views_step };
                            let slot_twin = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: views_start + (at + 1) as usize * views_step };
                            let mut bias = 0;
                            let Some(kept) = make_twinned(&made.view, slot_main, Some(slot_twin), Some(&mut bias)) else {
                                views.made.remove(&words);
                                return None;
                            };
                            made.stride_word = view_stride_word(&made.view) | (bias << leila_shader::emit::VIEW_START_SHIFT);
                            made.kept = kept;
                            made.buf_copy = new_buf;
                            made.shadow_gen = shadow_gen;
                        }
                    }
                    let made_ref = views.made.get(&words)?;
                    return Some(emit(made_ref, views, &mut batch));
                }
            } else if let Some(made) = views.made.get(&words) {
                return Some(emit(made, views, &mut batch));
            }
            let view = super::view_at(words[1], words[2])?;
            let at = 2 * views.made.len() as u32;
            if at >= ListViews::SLOTS
                || matches!(view, View::Constant(..))
                || tlas_view_va(&view).is_some()
            {
                return None;
            }
            let twin = twinned(&view);
            let mut bias = 0;
            let kept = make_twinned(&view, views.slot(at), Some(views.slot(at + 1)), Some(&mut bias))?;
            let stride_word = view_stride_word(&view) | (bias << leila_shader::emit::VIEW_START_SHIFT);
            let texture = is_texture_view(&view);
            let buf_copy = if fast && !texture && matches!(view, View::Placed(..)) && placed_texture(&view).is_none() {
                buffer_copy(&view)
            } else {
                None
            };
            let listed = Listed {
                kind: crate::draw::view_kind(&view),
                texture,
                ready: (0, 0, false),
                tabled: None,
                ready_recording: recording,
            };
            let entry = ListView { view, at, twin, stride_word, kept, listed, shadow_gen, buf_copy };
            let result = emit(&entry, views, &mut batch);
            views.made.insert(words, entry);
            Some(result)
        })
    }
}

impl HostHeap {

    fn copy_from(&self, to: u32, from: D3D12_CPU_DESCRIPTOR_HANDLE) {
        #[cfg(feature = "diagnostics")]
        if let Some(written) = self.written.get(to as usize) {
            written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
        }
        let Some(host) = host() else { return };
        unsafe { host.device.CopyDescriptorsSimple(1, self.cpu(to), from, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
    }

    pub(crate) fn make_null(&self, index: u32) {
        if self.sampler {
            self.null_sampler(index);
        } else {
            null_view(self.at(index));
            self.put(index);
            self.write_stride(index, 0);
        }
        self.clear_twin(index);
        self.keep(index, None);
    }

    fn twin(&self, index: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        (index < self.twins.len() as u32).then(|| staged(self.sampler, 1).unwrap_or_else(|| self.cpu(self.raw + index)))
    }

    fn twin_made(&self, index: u32, made: bool) {
        if !made {
            return self.clear_twin(index);
        }
        if let Some(shown) = self.twins.get(index as usize) {
            self.put_twin(index);
            shown.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn clear_twin(&self, index: u32) {
        if let Some(made) = self.twins.get(index as usize)
            && made.swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            null_buffer_view(self.at(self.raw + index));
            self.put(self.raw + index);
        }
    }

    fn keep(&self, index: u32, resource: Option<ID3D12Resource>) {
        let Some(slot) = self.kept.get(index as usize) else {
            return;
        };
        let old = {
            use windows::core::Interface;
            let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
            if slot.as_ref().map(Interface::as_raw) == resource.as_ref().map(Interface::as_raw) {
                return;
            }
            std::mem::replace(&mut *slot, resource)
        };
        if let Some(old) = old {
            if fast_list_views() && index >= self.count {
                drop(old);
            } else {
                crate::host::retire_resource(old);
            }
        }
    }

    fn keep_ref(&self, index: u32, resource: Option<&ID3D12Resource>) {
        let Some(slot) = self.kept.get(index as usize) else {
            return;
        };
        let old = {
            use windows::core::Interface;
            let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
            if slot.as_ref().map(Interface::as_raw) == resource.map(Interface::as_raw) {
                return;
            }
            std::mem::replace(&mut *slot, resource.cloned())
        };
        if let Some(old) = old {
            if fast_list_views() && index >= self.count {
                drop(old);
            } else {
                crate::host::retire_resource(old);
            }
        }
    }

    fn kept_in(&self, index: u32) -> Option<ID3D12Resource> {
        self.kept.get(index as usize)?.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn raw_at(&self, index: u32, buffer: &ID3D12Resource, offset: u64, len: u64) {
        let Some(host) = host() else { return };
        let Some(range) = raw_view_range(buffer, offset, len, &RAW_SRV_CUTS) else {
            self.null_raw_at(index);
            return;
        };
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: range.first,
                    NumElements: range.elements,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        unsafe {
            host.device
                .CreateShaderResourceView(buffer, Some(&desc), self.at(index))
        };
        self.put(index);
        self.clear_twin(index);
        self.write_stride(index, 1);
        self.keep_ref(index, Some(buffer));
    }

    pub(crate) fn null_raw_at(&self, index: u32) {
        null_buffer_view(self.at(index));
        self.put(index);
        self.clear_twin(index);
        self.write_stride(index, 0);
        self.keep(index, None);
    }

    pub(crate) fn raw_uav_at(&self, index: u32, buffer: &ID3D12Resource, offset: u64, len: u64) {
        let Some(host) = host() else { return };
        let Some(range) = raw_view_range(buffer, offset, len, &RAW_UAV_CUTS) else {
            self.null_raw_uav_at(index);
            return;
        };
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: range.first,
                    NumElements: range.elements,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        unsafe {
            host.device.CreateUnorderedAccessView(
                buffer,
                None::<&ID3D12Resource>,
                Some(&desc),
                self.at(index),
            )
        };
        self.put(index);
        self.clear_twin(index);
        self.write_stride(index, 1);
        self.keep_ref(index, Some(buffer));
    }

    pub(crate) fn null_raw_uav_at(&self, index: u32) {
        let Some(host) = host() else { return };
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    NumElements: 1,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    ..Default::default()
                },
            },
        };
        unsafe {
            host.device.CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None::<&ID3D12Resource>,
                Some(&desc),
                self.at(index),
            )
        };
        self.put(index);
        self.clear_twin(index);
        self.write_stride(index, 0);
        self.keep(index, None);
    }

    pub(crate) fn gpu_handle(&self, index: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: self.gpu + u64::from(index) * u64::from(self.step),
        }
    }

    pub(crate) fn constant_at(&self, index: u32, buffer: &ID3D12Resource, gpu: u64, size: u32) {
        let buffer_gpu = unsafe { buffer.GetGPUVirtualAddress() };
        self.constant_at_with_base(index, buffer, buffer_gpu, gpu, size);
    }

    pub(crate) fn constant_at_with_base(
        &self,
        index: u32,
        buffer: &ID3D12Resource,
        buffer_gpu: u64,
        gpu: u64,
        size: u32,
    ) {
        static HOLDS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let holds = *HOLDS.get_or_init(|| std::env::var_os("LEILA_SLOT_HOLDS").is_none_or(|v| v != "0"));
        let Some(host) = host() else { return };
        let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
            BufferLocation: gpu,
            SizeInBytes: constant_bytes(size),
        };
        let direct = direct_dynamic_cbv() && index >= self.count;
        let main_dst = if direct { self.cpu(index) } else { self.at(index) };
        unsafe {
            host.device
                .CreateConstantBufferView(Some(&desc), main_dst)
        };
        if direct {
            #[cfg(feature = "diagnostics")]
            if let Some(written) = self.written.get(index as usize) {
                written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
            }
        } else {
            self.put(index);
        }
        let has_twin = desc.SizeInBytes > 0 && (index as usize) < self.twins.len();
        if has_twin {
            let first = (gpu - buffer_gpu) / 4;
            let raw = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: first,
                        NumElements: desc.SizeInBytes / 4,
                        StructureByteStride: 0,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                    },
                },
            };
            let twin_dst = if direct {
                self.cpu(self.raw + index)
            } else {
                self.twin(index).expect("twin checked above")
            };
            unsafe { host.device.CreateShaderResourceView(buffer, Some(&raw), twin_dst) };
            if direct {
                #[cfg(feature = "diagnostics")]
                if let Some(written) = self.written.get((self.raw + index) as usize) {
                    written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
                }
                self.twins[index as usize].store(true, std::sync::atomic::Ordering::Relaxed);
            } else {
                self.twin_made(index, true);
            }
        } else {
            self.twin_made(index, false);
        }
        self.write_stride(index, 0);
        self.keep_ref(index, holds.then_some(buffer));
    }

    pub(crate) fn constant_raw_at(&self, index: u32, buffer: &ID3D12Resource, gpu: u64, size: u32) -> bool {
        let Some(host) = host() else { return false };
        let Some(twin) = self.twin(index) else { return false };
        let (base, width) = unsafe { (buffer.GetGPUVirtualAddress(), buffer.GetDesc().Width) };
        let Some((cbv, Some(raw))) = constant_descs(base, width, gpu, size) else {
            return false;
        };
        unsafe {
            host.device.CreateConstantBufferView(Some(&cbv), self.at(index));
            host.device.CreateShaderResourceView(buffer, Some(&raw), twin);
        }
        self.put(index);
        self.twin_made(index, true);
        self.write_stride(index, 0);
        self.keep(index, Some(buffer.clone()));
        true
    }

    fn at(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        staged(self.sampler, 0).unwrap_or_else(|| self.cpu(index))
    }

    fn put(&self, index: u32) {
        self.copy_to(index, 0);
    }

    fn put_twin(&self, index: u32) {
        if self.twin(index).is_some() {
            self.copy_to(self.raw + index, 1);
        }
    }

    fn copy_to(&self, to: u32, which: u32) {
        #[cfg(feature = "diagnostics")]
        if let Some(written) = self.written.get(to as usize) {
            written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
        }
        let (Some(from), Some(host)) = (staged(self.sampler, which), host()) else {
            return;
        };
        let kind = if self.sampler {
            D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER
        } else {
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV
        };
        unsafe { host.device.CopyDescriptorsSimple(1, self.cpu(to), from, kind) };
    }

    fn cpu(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        crate::host::settle();
        self.cpu_unsettled(index)
    }

    #[inline]
    fn cpu_unsettled(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu + index as usize * self.step as usize,
        }
    }

    pub(crate) fn copied_begin(&self, step: usize) -> Copied<'_> {
        let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        if copied.is_empty() {
            copied.resize(self.count as usize * step, 0);
        }
        let (at, len) = (copied.as_mut_ptr(), copied.len());
        Copied { at, len, step, _held: copied }
    }

    pub(crate) fn copied_waits(&self) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("LEILA_HEAP_SYNC").is_none_or(|v| v != "all"))
    }

    pub(crate) fn copied_tabled(&self, index: u32, frame: u64) -> bool {
        if !self.copied_waits() {
            return false;
        }
        let stamp = self.tabled_stamp(index) & !TABLED_READ;
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        stamp != 0 && now.wrapping_sub(stamp) & !TABLED_READ <= COPIED_FRAMES
    }

    pub(crate) fn copied_wait(&self, frame: u64, slots: Vec<u32>) {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner()).push_back((frame, slots));
    }

    pub(crate) fn copied_before(&self, frame: u64) -> Vec<u32> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        while waiting.front().is_some_and(|(written, _)| written + COPIED_GRACE <= frame) {
            out.extend(waiting.pop_front().into_iter().flat_map(|(_, slots)| slots));
        }
        drop(waiting);
        out.sort_unstable();
        out.dedup();
        out
    }

    pub(crate) fn mirror(&self, index: u32, handle: u64, for_draw: bool) -> Option<View> {
        self.mirror_inner(index, handle, for_draw, false, None).map(|(v, _)| v)
    }

    pub(crate) fn mirror_batched(
        &self,
        index: u32,
        handle: u64,
        for_draw: bool,
        batch: &mut QueueBatch,
    ) -> Option<View> {
        self.mirror_inner(index, handle, for_draw, false, Some(batch)).map(|(v, _)| v)
    }

    pub(crate) fn mirror_tabled_batched(
        &self,
        index: u32,
        handle: u64,
        batch: &mut QueueBatch,
    ) -> Option<(View, bool)> {
        self.mirror_inner(index, handle, true, true, Some(batch))
    }

    fn stamp_tabled_atomic(&self, index: u32, read: bool, frame: u64) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(stamp) = self.tabled.get(index as usize) else {
            return;
        };
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        if read {
            stamp.store(now | TABLED_READ, Relaxed);
        } else if stamp.load(Relaxed) & !TABLED_READ != now {
            stamp.store(now, Relaxed);
        }
    }

    fn mirror_inner(
        &self,
        index: u32,
        handle: u64,
        for_draw: bool,
        tabled_read: bool,
        batch: Option<&mut QueueBatch>,
    ) -> Option<(View, bool)> {
        if index >= self.count {
            static HIGHEST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if HIGHEST.fetch_max(index, std::sync::atomic::Ordering::Relaxed) < index {
                tracing::warn!(
                    index,
                    count = self.count,
                    for_draw,
                    "title slot past the host heap"
                );
            }
            return None;
        }
        if quick_mirror()
            && let Some([_, i, generation]) = super::record_at(handle)
            && self.quick.get(index as usize).is_some_and(|k| {
                k.load(Ordering::Acquire) == (u64::from(generation) << 32 | u64::from(i))
            })
            && let Some(view) = view_at(i, generation)
        {
            return Some((view, false));
        }
        let held = self.made.lock(index);
        let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
        let key = u64::from(generation) << 32 | u64::from(i);
        let shown = self.made.get(index).unwrap_or(0);
        let record = (tag == VIEW_TAG).then(|| super::with_view_at(i, generation, |v| {
            (v.clone(), view_address(v).unwrap_or(0))
        })).flatten();
        self.write_view_address(index, record.as_ref().map_or(0, |r| r.1), record.as_ref().map_or(0, |r| view_table_bytes(&r.0)));
        let Some((view, _)) = record else {
            if shown != 0 {
                self.quick_is(index, 0);
                self.made.set(index, 0);
                self.make_null(index);
                self.note_tlas_slot(index, None);
                let _ = self.note_buffer_inner(index, None, false, batch);
            } else if for_draw {
                let _ = self.note_buffer_inner(index, None, false, batch);
            }
            return None;
        };
        let mut already_tabled = false;
        if shown != key {
            let frame = crate::frame::current();
            if tabled_read {
                self.stamp_tabled_atomic(index, is_texture_view(&view), frame);
                already_tabled = true;
            }
            let stale = self.note_buffer_at(index, Some(&view), for_draw, frame, batch);
            let waiting = if for_draw { None } else { view.waiting_texture() };
            if let Some(texture) = waiting {
                super::wait_for(texture, handle);
            }
            let later = !for_draw && (view.is_buffer() || waiting.is_some());
            let mut kin_shown = None;
            if later
                && keep_views()
                && let Some(old) = view_at(shown as u32, (shown >> 32) as u32)
            {
                let kin = kin(&old, &view);
                if kin == Kin::Same {
                    KEPT_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    drop(held);
                    self.unmake_stale(index, stale);
                    return Some((view, already_tabled));
                }
                if is_texture_view(&old) {
                    let kept = kept_meanwhile(&old, &view);
                    rewritten(kin, kept);
                    kin_shown = Some(kin);
                    if hurry_on() {
                        rewritten3(kin, &view, waiting.is_some());
                    }
                    if kept {
                        if !self.sampler && is_texture_view(&view) {
                            let before = noneutral::Before::Other { kept: true };
                            if replaces_kept(before) {
                                let _ = self.stand_in_title(noneutral::Site::Later, index, key, shown, &view, before);
                            } else {
                                let class = noneutral::class(&view);
                                noneutral::count(noneutral::Site::Later, class, noneutral::Way::Kept, None, false);
                            }
                        }
                        if !self.sampler && meanwhile(keep_shown(), kin_shown, is_texture_view(&view)).hurry {
                            self.hurry(false);
                        }
                        drop(held);
                        self.unmake_stale(index, stale);
                        return Some((view, already_tabled));
                    }
                }
            }
            if later
                && !self.sampler
                && view.is_buffer()
                && crate::asked_for!("LEILA_KEEP_BUFFERS")
                && view_at(shown as u32, (shown >> 32) as u32).is_some_and(|old| old.is_buffer())
            {
                drop(held);
                self.unmake_stale(index, stale);
                return Some((view, already_tabled));
            }
            if !later
                && !self.sampler
                && show_new_later()
                && is_texture_view(&view)
                && let Some(after) = begun_before(&view)
            {
                let own = (std::ptr::from_ref(self) as usize, index, key);
                if !NEW_PENDING.lock().unwrap_or_else(|e| e.into_inner()).insert(own) {
                    drop(held);
                    self.unmake_stale(index, stale);
                    return Some((view, already_tabled));
                }
                let old = view_at(shown as u32, (shown >> 32) as u32);
                let kept = old.as_ref().is_some_and(|old| kept_meanwhile(old, &view));
                let before = before_of(shown, old.as_ref(), &view, kept);
                if shown == 0 || !kept || replaces_kept(before) {
                    #[cfg(feature = "diagnostics")]
                    note_before(index, shown, "neutral, new texture");
                    let _ = self.stand_in_title(noneutral::Site::NewLater, index, key, shown, &view, before);
                } else {
                    let class = noneutral::class(&view);
                    noneutral::count(noneutral::Site::NewLater, class, noneutral::Way::Kept, None, false);
                }
                let late = Some(crate::frame::current());
                let flip = Flip { after, heap: std::ptr::from_ref(self) as usize, index, handle, key, late, force: false };
                FLIPS.lock().unwrap_or_else(|e| e.into_inner()).push(flip);
                NEW_LATER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                drop(held);
                self.unmake_stale(index, stale);
                return Some((view, already_tabled));
            }
            #[cfg(feature = "diagnostics")]
            if !self.sampler && is_texture_view(&view) {
                note_before(index, shown, if later { "null, waits" } else { "at once" });
            }
            if later && !self.sampler && meanwhile(keep_shown(), kin_shown, is_texture_view(&view)).hurry {
                self.hurry(kin_shown.is_none());
            }
            self.quick_is(index, 0);
            self.made.set(index, if later { 0 } else { key });
            let mut bias = 0;
            let kept = if later {
                None
            } else {
                make_twinned(&view, self.at(index), self.twin(index), Some(&mut bias))
            };
            if kept.is_none() && !self.sampler && is_texture_view(&view) {
                let site = if later { noneutral::Site::Later } else { noneutral::Site::AtOnce };
                let again = noneutral::on()
                    && matches!(noneutral::class(&view), noneutral::Class::Texture | noneutral::Class::Target);
                let before = if again {
                    self.made.set(index, 0);
                    let old = view_at(shown as u32, (shown >> 32) as u32);
                    before_of(shown, old.as_ref(), &view, false)
                } else {
                    noneutral::Before::Nothing
                };
                let _ = self.stand_in_title(site, index, key, shown, &view, before);
                let made = if later || again { 0 } else { key };
                self.made.set(index, made);
                self.twin_made(index, false);
                self.note_tlas_slot(index, None);
                self.quick_is(index, made);
                drop(held);
                self.unmake_stale(index, stale);
                return Some((view, already_tabled));
            }
            if kept.is_some() && !self.sampler && is_texture_view(&view) {
                let class = noneutral::class(&view);
                noneutral::count(noneutral::Site::AtOnce, class, noneutral::Way::Ready, None, false);
            }
            let stand_in = if kept.is_none() && !self.sampler {
                neutral_for(&view, self.at(index))
            } else {
                None
            };
            if kept.is_some() || !self.sampler {
                self.put(index);
            }
            self.twin_made(index, kept.is_some() && twinned(&view));
            if leila_shader::emit::view_start_remainder() {
                let word = if kept.is_some() || view.is_buffer() { view_stride_word(&view) } else { 0 };
                self.write_stride(index, word | (bias << leila_shader::emit::VIEW_START_SHIFT));
            }
            self.keep(index, kept.flatten().or(stand_in));
            self.note_tlas_slot(index, if later { None } else { tlas_view_va(&view) });
            self.quick_is(index, if later { 0 } else { key });
            drop(held);
            self.unmake_stale(index, stale);
        }
        Some((view, already_tabled))
    }

    fn note_tlas_slot(&self, index: u32, console_va: Option<u64>) {
        use std::sync::atomic::Ordering::{Acquire, Release};
        if let Some(va) = console_va.filter(|_| crate::hwrt::active()) {
            let mut slots = self.tlas_slots.lock().unwrap_or_else(|e| e.into_inner());
            slots.insert(index, va);
            self.has_tlas_slots.store(true, Release);
        } else if self.has_tlas_slots.load(Acquire) {
            let mut slots = self.tlas_slots.lock().unwrap_or_else(|e| e.into_inner());
            slots.remove(&index);
            if slots.is_empty() {
                self.has_tlas_slots.store(false, Release);
            }
        }
    }

    pub(crate) fn refresh_tlas(&self, console_va: u64, host_va: u64, kept: &ID3D12Resource) {
        if self.sampler || !self.has_tlas_slots.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let matching: Vec<u32> = {
            let slots = self.tlas_slots.lock().unwrap_or_else(|e| e.into_inner());
            slots.iter().filter_map(|(&idx, &va)| (va == console_va).then_some(idx)).collect()
        };
        if matching.is_empty() {
            return;
        }
        let Some(host) = host() else { return };
        let desc = tlas_srv(host_va);
        for index in matching {
            let _held = self.made.lock(index);
            let still = {
                let slots = self.tlas_slots.lock().unwrap_or_else(|e| e.into_inner());
                slots.get(&index) == Some(&console_va)
            };
            if !still {
                continue;
            }
            unsafe { host.device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), self.at(index)) };
            self.put(index);
            self.keep(index, Some(kept.clone()));
        }
    }

    pub(crate) fn shows_none(&self, index: u32) -> bool {
        self.made.get(index).unwrap_or(0) == 0 && !self.addressed.contains(index)
    }

    fn quick_is(&self, index: u32, key: u64) {
        if let Some(quick) = self.quick.get(index as usize) {
            quick.store(key, std::sync::atomic::Ordering::Release);
        }
    }

    #[cfg(test)]
    pub(crate) fn made(&self, index: u32) -> bool {
        self.made.get(index).is_some_and(|key| key != 0)
    }

    pub(crate) fn shows(&self, index: u32, buffer: &ID3D12Resource) -> Option<bool> {
        use windows::core::Interface;
        Some(self.raw_in(index)? == buffer.as_raw() as usize)
    }

    fn raw_in(&self, index: u32) -> Option<usize> {
        use windows::core::Interface;
        let kept = self.kept.get(index as usize)?.lock().unwrap_or_else(|e| e.into_inner());
        Some(kept.as_ref()?.as_raw() as usize)
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn shown(&self, index: u32) -> Option<ID3D12Resource> {
        self.kept_in(index)
    }

    pub(crate) fn shows_taken_over(&self, index: u32) -> bool {
        crate::shadow::grow()
            && crate::shadow::any_taken_over()
            && self.kept_in(index).is_some_and(|shown| crate::shadow::taken_over(&shown))
    }

    pub(crate) fn make_again(&self, index: u32) {
        if index >= self.count {
            return;
        }
        let _held = self.made.lock(index);
        self.quick_is(index, 0);
        self.made.set(index, 0);
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn texture_slot_state(&self, index: u32, frame: u64) -> String {
        self.queue(super::queue_site::OTHER).slot_state(index, frame)
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn describe_slot(&self, index: u32) -> Option<String> {
        let key = self.made.get(index)?;
        if key == 0 {
            return Some("null".into());
        }
        let view = view_at(key as u32, (key >> 32) as u32)?;
        let mut text: String = format!("{view:?}").chars().take(120).collect();
        if let Some((address, len)) = buffer_range(&view) {
            let host = crate::shadow::find(address, len.max(1)).map(|s| s.gpu(address));
            text.push_str(&format!(" title {address:#x}+{len:#x} host {host:#x?}"));
        }
        Some(text)
    }
}

fn staged(sampler: bool, which: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
    const THREADS: u32 = 4096;
    struct Stage {
        starts: [usize; 2],
        steps: [usize; 2],
        _heaps: [ID3D12DescriptorHeap; 2],
    }
    unsafe impl Send for Stage {}
    unsafe impl Sync for Stage {}
    static STAGE: std::sync::OnceLock<Option<Stage>> = std::sync::OnceLock::new();
    static PLACES: Mutex<(Vec<u32>, u32)> = Mutex::new((Vec::new(), 0));
    struct Place(Option<u32>);
    impl Drop for Place {
        fn drop(&mut self) {
            if let Some(place) = self.0 {
                PLACES.lock().unwrap_or_else(|e| e.into_inner()).0.push(place);
            }
        }
    }
    thread_local! {
        static PLACE: Place = {
            let mut places = PLACES.lock().unwrap_or_else(|e| e.into_inner());
            Place(places.0.pop().or_else(|| {
                (places.1 < THREADS).then(|| {
                    places.1 += 1;
                    places.1 - 1
                })
            }))
        };
    }
    let stage = STAGE
        .get_or_init(|| {
            if std::env::var_os("LEILA_VIEW_COPY").is_some_and(|v| v == "0") {
                return None;
            }
            let host = host()?;
            let make = |kind: D3D12_DESCRIPTOR_HEAP_TYPE| -> Option<ID3D12DescriptorHeap> {
                unsafe {
                    host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: kind,
                        NumDescriptors: 2 * THREADS,
                        ..Default::default()
                    })
                }
                .inspect_err(|e| tracing::warn!(error = %e, "no heap to make views in: they are made in place"))
                .ok()
            };
            let kinds = [D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER];
            let heaps = [make(kinds[0])?, make(kinds[1])?];
            let (starts, steps) = unsafe {
                (
                    [0, 1].map(|i: usize| heaps[i].GetCPUDescriptorHandleForHeapStart().ptr),
                    kinds.map(|kind| host.device.GetDescriptorHandleIncrementSize(kind) as usize),
                )
            };
            Some(Stage { starts, steps, _heaps: heaps })
        })
        .as_ref()?;
    let place = PLACE.try_with(|p| p.0).ok().flatten()?;
    let kind = usize::from(sampler);
    Some(D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: stage.starts[kind] + (2 * place + which) as usize * stage.steps[kind],
    })
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

fn srv_desc(words: &[u32; 10]) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    let mut words = *words;
    words[0] = crate::resource::pc_format(words[0]);
    unsafe {
        std::ptr::from_ref(&words)
            .cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>()
            .read_unaligned()
    }
}

pub(crate) fn uav_desc(words: &[u32; 10]) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    let mut words = *words;
    words[0] = crate::resource::pc_format(words[0]);
    unsafe {
        std::ptr::from_ref(&words)
            .cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>()
            .read_unaligned()
    }
}

fn element_size(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> u64 {
    let buffer = unsafe { desc.Anonymous.Buffer };
    if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
    }
}

pub(crate) fn placed_buffer_bytes(view: &View) -> Option<(u64, u64, u64)> {
    let View::Placed(false, resource, desc) = view else {
        return None;
    };
    if resource[0] != 1 {
        return None;
    }
    let (start, len) = buffer_range(view)?;
    let element = element_size(&srv_desc(desc[..10].try_into().ok()?));
    (element != 0 && len != 0).then_some((start, len, element))
}

pub(crate) fn buffer_range(view: &View) -> Option<(u64, u64)> {
    let (base, words): (u64, &[u32; 10]) = match view {
        View::Shader(r, Some(desc)) => (
            crate::resource::buffer_bytes(*r as crate::object::This)?.0 as u64,
            desc,
        ),
        View::Placed(false, resource, desc) if resource[0] == 1 => (
            u64::from(desc[10]) | u64::from(desc[11]) << 32,
            desc[..10].try_into().ok()?,
        ),
        View::Unordered(r, _, Some(desc)) => {
            let base = crate::resource::buffer_bytes(*r as crate::object::This)?.0 as u64;
            return unordered_range(base, desc);
        }
        View::Placed(true, resource, desc) if resource[0] == 1 => {
            let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            return unordered_range(base, desc[..10].try_into().ok()?);
        }
        _ => return None,
    };
    let desc = srv_desc(words);
    let element = element_size(&desc);
    let buffer = unsafe { desc.Anonymous.Buffer };
    let address = base.checked_add(buffer.FirstElement.checked_mul(element)?)?;
    Some((address, u64::from(buffer.NumElements) * element))
}

fn tlas_view_va(view: &View) -> Option<u64> {
    const STRUCTURE: u32 = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
    match view {
        View::Shader(_, Some(desc)) if desc[1] == STRUCTURE => {
            Some(u64::from(desc[4]) | u64::from(desc[5]) << 32).filter(|&va| va != 0)
        }
        _ => None,
    }
}

fn tlas_srv(host_va: u64) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV {
                Location: host_va,
            },
        },
    }
}

pub(crate) fn view_table_bytes(view: &View) -> u32 {
    if !leila_shader::emit::size_from_table() {
        return 0;
    }
    buffer_range(view).map_or(0, |range| range.1.min(u64::from(u32::MAX)) as u32)
}

pub(crate) fn view_address(view: &View) -> Option<u64> {
    const STRUCTURE: u32 = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
    let words = match view {
        View::Constant(address, _) => return Some(*address),
        View::Shader(_, Some(desc)) if desc[1] == STRUCTURE => &desc[..],
        View::Placed(false, _, desc) if desc[1] == STRUCTURE => &desc[..10],
        View::Shader(_, Some(desc)) | View::Unordered(_, _, Some(desc)) if desc[1] != 1 => return None,
        _ => return buffer_range(view).map(|range| range.0),
    };
    let address = u64::from(words[4]) | u64::from(words[5]) << 32;
    (address != 0).then_some(address)
}

pub(super) fn placed_shape_address_code(unordered: bool, resource: &[u32; 14], rest: &[u32; 14]) -> u64 {
    const STRUCTURE: u32 = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
    if !unordered && rest[1] == STRUCTURE {
        return super::SHAPE_ADDR_FALLBACK;
    }
    if resource[0] != 1 {
        return super::SHAPE_ADDR_NONE;
    }
    let words: &[u32; 10] = match rest[..10].try_into() {
        Ok(w) => w,
        Err(_) => return super::SHAPE_ADDR_NONE,
    };
    let offset = if unordered {
        unordered_range(0, words).map(|(off, _)| off)
    } else {
        let desc = srv_desc(words);
        let element = element_size(&desc);
        let buffer = unsafe { desc.Anonymous.Buffer };
        buffer.FirstElement.checked_mul(element)
    };
    match offset {
        None => super::SHAPE_ADDR_NONE,
        Some(off) if off < (1u64 << 62) => (off << 2) | 3,
        Some(_) => super::SHAPE_ADDR_FALLBACK,
    }
}

pub(crate) fn buffer_extent(view: &View) -> Option<(u64, u64)> {
    match view {
        View::Shader(r, Some(_)) | View::Unordered(r, _, Some(_)) => {
            let (data, len) = crate::resource::buffer_bytes(*r as crate::object::This)?;
            Some((data as u64, len))
        }
        View::Placed(_, resource, desc) if resource[0] == 1 => Some((
            u64::from(desc[10]) | u64::from(desc[11]) << 32,
            u64::from(resource[4]) | u64::from(resource[5]) << 32,
        )),
        _ => None,
    }
}

fn view_extent() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_VIEW_EXTENT").is_none_or(|v| v != "0"))
}

fn kept_apart() -> bool {
    crate::toggled!("LEILA_KEPT_APART")
}

pub(crate) fn buffer_copy(view: &View) -> Option<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)> {
    let (address, len) = buffer_range(view)?;
    if len == 0 {
        return None;
    }
    if view_extent()
        && let Some((base, width)) = buffer_extent(view)
        && address >= base
        && address - base < width.max(1)
        && let Some(shadow) = crate::shadow::find(base, width)
    {
        let carries = widens(view, &shadow);
        return Some((view_home(shadow, address, len, view_elements(view)?, carries), address, len));
    }
    let shadow = crate::shadow::find(address, len)?;
    let carries = widens(view, &shadow);
    Some((view_home(shadow, address, len, view_elements(view)?, carries), address, len))
}

fn widens(view: &View, shadow: &crate::shadow::Shadow) -> bool {
    let unordered = matches!(view, View::Unordered(..) | View::Placed(true, ..));
    !unordered || unsafe { shadow.buffer.GetDesc() }.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0
}

#[cfg(feature = "diagnostics")]
pub(crate) fn view_outside_buffer(view: &View) -> bool {
    match (buffer_range(view), buffer_extent(view)) {
        (Some((address, _)), Some((base, width))) => address < base || address - base >= width.max(1),
        _ => false,
    }
}

fn unordered_range(base: u64, words: &[u32; 10]) -> Option<(u64, u64)> {
    let desc = uav_desc(words);
    let buffer = unsafe { desc.Anonymous.Buffer };
    let element = if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32)?.0
    };
    let address = base.checked_add(buffer.FirstElement.checked_mul(element)?)?;
    Some((address, u64::from(buffer.NumElements) * element))
}

type Kept = Option<ID3D12Resource>;

fn raw_window(offset: u64, first: u64, count: u32, stride: u32) -> Option<(u64, u32)> {
    if stride == 0 {
        return None;
    }
    let start = first.checked_mul(u64::from(stride))?.checked_add(offset)?;
    let bytes = u64::from(count) * u64::from(stride);
    (start % 16 == 0 && bytes % 4 == 0)
        .then(|| u32::try_from(bytes / 4).ok().map(|dwords| (start / 4, dwords)))
        .flatten()
}

fn buffer_view_ok(format: DXGI_FORMAT, first: u64, count: u32, stride: u32, raw: bool, width: u64, uav: bool) -> bool {
    use crate::resource::family;
    let f = format.0 as u32;
    let element = if raw {
        if format != DXGI_FORMAT_R32_TYPELESS || stride != 0 || !first.is_multiple_of(4) {
            return false;
        }
        4
    } else if stride > 0 {
        if format != DXGI_FORMAT_UNKNOWN || stride > 2048 || !stride.is_multiple_of(4) {
            return false;
        }
        u64::from(stride)
    } else {
        let typeless = family(f) == f && family(f + 1) == f;
        match crate::resource::element(f) {
            Some((bytes, 1)) if f != 0 && !typeless && bytes > 0 => bytes,
            _ => return false,
        }
    };
    count > 0
        && first
            .checked_add(u64::from(count))
            .and_then(|end| end.checked_mul(element))
            .is_some_and(|end| end <= width)
        && (raw || stride > 0 || {
            let required = if uav {
                D3D12_FORMAT_SUPPORT1_BUFFER | D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW
            } else {
                D3D12_FORMAT_SUPPORT1_BUFFER
            };
            buffer_format_support(format).0 & required.0 == required.0
        })
}

fn buffer_format_support(format: DXGI_FORMAT) -> D3D12_FORMAT_SUPPORT1 {
    static FORMATS: [std::sync::OnceLock<D3D12_FORMAT_SUPPORT1>; 256] =
        [const { std::sync::OnceLock::new() }; 256];
    let Some(slot) = FORMATS.get(format.0 as usize) else {
        return D3D12_FORMAT_SUPPORT1_NONE;
    };
    *slot.get_or_init(|| {
        let Some(host) = host() else {
            return D3D12_FORMAT_SUPPORT1_NONE;
        };
        let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
            Format: format,
            ..Default::default()
        };
        let asked = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_FORMAT_SUPPORT,
                (&raw mut support).cast(),
                size_of_val(&support) as u32,
            )
        };
        if asked.is_ok() {
            support.Support1
        } else {
            D3D12_FORMAT_SUPPORT1_NONE
        }
    })
}

pub(crate) static TWINS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn beside(at: D3D12_CPU_DESCRIPTOR_HANDLE) -> bool {
    staged(false, 1).is_some_and(|s| s.ptr == at.ptr)
        || LIST_VIEW_SLOTS.with(|range| {
            let (start, end) = range.get();
            (start..end).contains(&at.ptr)
        })
}

pub(crate) fn move_raw(at: D3D12_CPU_DESCRIPTOR_HANDLE, start: u64, bytes: u32, by: u32) -> bool {
    if by >= bytes {
        return false;
    }
    let mut words = [0u8; 16];
    if !crate::host::read_into(at.ptr as *const u8, &mut words) {
        return false;
    }
    let word = |i: usize| u32::from_le_bytes([words[4 * i], words[4 * i + 1], words[4 * i + 2], words[4 * i + 3]]);
    let address = u64::from(word(0)) | u64::from(word(1)) << 32;
    if address != start || word(2) != bytes || start >> 48 != 0 {
        return false;
    }
    let moved = start + u64::from(by);
    unsafe {
        let words = at.ptr as *mut u32;
        words.write(moved as u32);
        words.add(1).write((moved >> 32) as u32);
        words.add(2).write(bytes - by);
    }
    true
}

fn twin_window(format: DXGI_FORMAT, first: u64, count: u32, stride: u32, raw: bool, width: u64) -> Option<(u64, u32, u32)> {
    use std::sync::atomic::Ordering::Relaxed;
    TWINS[0].fetch_add(1, Relaxed);
    let element = if raw {
        4
    } else if stride > 0 {
        u64::from(stride)
    } else {
        crate::resource::element(format.0 as u32).map_or(0, |(bytes, _)| bytes)
    };
    let (start, end) = (first * element, ((first + u64::from(count)) * element).next_multiple_of(4));
    let end = end.min(width & !3);
    let from = start & !15;
    if end <= start {
        return None;
    }
    let dwords = u32::try_from((end - from) / 4).ok()?;
    if from != start {
        TWINS[1].fetch_add(1, Relaxed);
    }
    Some((from / 4, dwords, (start - from) as u32))
}

fn buffer_srv(
    address: u64,
    len: u64,
    mut desc: D3D12_SHADER_RESOURCE_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
    bias: Option<&mut u32>,
) -> Option<Kept> {
    let mut shadow = crate::shadow::find(address, len)?;
    let mut offset = shadow.offset(address);
    let unit = element_size(&desc);
    let own = unsafe { &mut desc.Anonymous.Buffer };
    let start = address.checked_add(own.FirstElement.checked_mul(unit)?)?;
    let kind = (own.StructureByteStride, own.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0, desc.Format.0 as u32);
    let shifted = (kind.0 > 0 && kind.2 == 0).then(|| {
        let view = viewstart::Geometry { offset, first: own.FirstElement, count: own.NumElements, stride: kind.0, width: shadow.width() };
        viewstart::window(view, false, bias.is_some(), true)
    }).flatten();
    let home = view_home(shadow.clone(), start, u64::from(own.NumElements) * unit, kind, shifted.is_some());
    if !std::sync::Arc::ptr_eq(&home, &shadow) {
        (shadow, offset) = (home, 0);
        own.FirstElement = 0;
    }
    buffer_srv_on(&shadow.buffer, offset, shadow.width(), desc, at, twin, bias)
}

fn buffer_srv_on(
    resource: &ID3D12Resource,
    offset: u64,
    width: u64,
    mut desc: D3D12_SHADER_RESOURCE_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
    bias: Option<&mut u32>,
) -> Option<Kept> {
    let structured = unsafe { desc.Anonymous.Buffer };
    let shifted = (structured.StructureByteStride > 0 && desc.Format == DXGI_FORMAT_UNKNOWN).then(|| {
        let view = viewstart::Geometry {
            offset,
            first: structured.FirstElement,
            count: structured.NumElements,
            stride: structured.StructureByteStride,
            width,
        };
        viewstart::window(view, false, bias.is_some(), true)
    }).flatten();
    let window = shifted.map(|(first, count, _)| (first, count)).or_else(|| (desc.Format == DXGI_FORMAT_UNKNOWN)
        .then(|| raw_window(offset, structured.FirstElement, structured.NumElements, structured.StructureByteStride))
        .flatten());
    if let Some((first, count)) = window {
        desc.Format = DXGI_FORMAT_R32_TYPELESS;
        desc.Anonymous.Buffer = D3D12_BUFFER_SRV {
            FirstElement: first,
            NumElements: count,
            StructureByteStride: 0,
            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
        };
    }
    let element = element_size(&desc);
    let buffer = unsafe { &mut desc.Anonymous.Buffer };
    if window.is_none() {
        if element == 0 || !offset.is_multiple_of(element) {
            once!(
                offset,
                element,
                "buffer view not on an element of its host copy"
            );
            return None;
        }
        buffer.FirstElement += offset / element;
    }
    let (first, count, stride) = (buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride);
    let raw = buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
    if !buffer_view_ok(desc.Format, first, count, stride, raw, width, false) {
        REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        once!(
            format = desc.Format.0,
            first,
            count,
            stride,
            raw,
            width,
            "buffer view the host would refuse left null"
        );
        return None;
    }
    if desc.Shader4ComponentMapping != D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING {
        desc.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    }
    let host = host()?;
    unsafe {
        host.device
            .CreateShaderResourceView(resource, Some(&desc), at)
    };
    if let Some(twin) = twin {
        let window = twin_window(desc.Format, first, count, stride, raw, width);
        if let Some((first, count, by)) = window {
            desc.Format = DXGI_FORMAT_R32_TYPELESS;
            desc.Anonymous.Buffer = D3D12_BUFFER_SRV {
                FirstElement: first,
                NumElements: count,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            };
            let start = unsafe {
                host.device
                    .CreateShaderResourceView(resource, Some(&desc), twin);
                resource.GetGPUVirtualAddress() + first * 4
            };
            if by > 0 && !(beside(twin) && move_raw(twin, start, count.saturating_mul(4), by)) {
                TWINS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                null_buffer_view(twin);
            }
        } else {
            null_buffer_view(twin);
        }
    }
    if let (Some(out), Some((_, _, remainder))) = (bias, shifted) {
        *out = remainder;
    }
    Some(Some(resource.clone()))
}

fn buffer_uav(
    address: u64,
    len: u64,
    mut desc: D3D12_UNORDERED_ACCESS_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
    bias: Option<&mut u32>,
) -> Option<Kept> {
    let mut shadow = crate::shadow::find(address, len)?;
    let unit = {
        let b = unsafe { desc.Anonymous.Buffer };
        if b.StructureByteStride > 0 {
            u64::from(b.StructureByteStride)
        } else if b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
            4
        } else {
            crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
        }
    };
    let own = unsafe { &mut desc.Anonymous.Buffer };
    let start = address.checked_add(own.FirstElement.checked_mul(unit)?)?;
    let kind = (own.StructureByteStride, own.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0, desc.Format.0 as u32);
    let resource = unsafe { shadow.buffer.GetDesc() };
    let writable = resource.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0;
    let shifted = (kind.0 > 0 && kind.2 == 0).then(|| {
        let view = viewstart::Geometry {
            offset: shadow.offset(address),
            first: own.FirstElement,
            count: own.NumElements,
            stride: kind.0,
            width: resource.Width,
        };
        viewstart::window(view, true, bias.is_some(), writable)
    }).flatten();
    let home = view_home(shadow.clone(), start, u64::from(own.NumElements) * unit, kind, shifted.is_some());
    let mut address = address;
    if !std::sync::Arc::ptr_eq(&home, &shadow) {
        (shadow, address) = (home, start);
        own.FirstElement = 0;
    }
    let flags = unsafe { shadow.buffer.GetDesc() }.Flags;
    if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
        once!("unordered access to a buffer whose host copy shaders cannot write");
        return None;
    }
    let buffer = unsafe { &mut desc.Anonymous.Buffer };
    let element = if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
    };
    let offset = shadow.offset(address);
    let window = shifted.map(|(first, count, _)| (first, count)).or_else(|| (desc.Format == DXGI_FORMAT_UNKNOWN)
        .then(|| raw_window(offset, buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride))
        .flatten());
    if let Some((first, count)) = window {
        buffer.FirstElement = first;
        buffer.NumElements = count;
        buffer.StructureByteStride = 0;
        buffer.Flags = D3D12_BUFFER_UAV_FLAG_RAW;
    } else {
        if element == 0 || offset % element != 0 {
            once!(offset, element, "unordered buffer view not on an element of its host copy");
            return None;
        }
        buffer.FirstElement += offset / element;
    }
    buffer.CounterOffsetInBytes = 0;
    let (first, count, stride) = (buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride);
    let raw = buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
    if window.is_some() {
        desc.Format = DXGI_FORMAT_R32_TYPELESS;
    }
    let width = unsafe { shadow.buffer.GetDesc() }.Width;
    if !buffer_view_ok(desc.Format, first, count, stride, raw, width, true) {
        REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        once!(
            format = desc.Format.0,
            first,
            count,
            stride,
            raw,
            width,
            "unordered buffer view the host would refuse left null"
        );
        return None;
    }
    let host = host()?;
    unsafe {
        host.device
            .CreateUnorderedAccessView(&shadow.buffer, None::<&ID3D12Resource>, Some(&desc), at)
    };
    if let Some(twin) = twin {
        let window = twin_window(desc.Format, first, count, stride, raw, width);
        if let Some((first, count, by)) = window {
            desc.Format = DXGI_FORMAT_R32_TYPELESS;
            desc.Anonymous.Buffer = D3D12_BUFFER_UAV {
                FirstElement: first,
                NumElements: count,
                StructureByteStride: 0,
                CounterOffsetInBytes: 0,
                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
            };
            let start = unsafe {
                host.device
                    .CreateUnorderedAccessView(&shadow.buffer, None::<&ID3D12Resource>, Some(&desc), twin);
                shadow.buffer.GetGPUVirtualAddress() + first * 4
            };
            if by > 0 && !(beside(twin) && move_raw(twin, start, count.saturating_mul(4), by)) {
                TWINS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                null_buffer_view(twin);
            }
        } else {
            null_buffer_view(twin);
        }
    }
    if let (Some(out), Some((_, _, remainder))) = (bias, shifted) {
        *out = remainder;
    }
    Some(Some(shadow.buffer.clone()))
}

fn fits(texture: &ID3D12Resource, mut format: Option<&mut DXGI_FORMAT>, unordered: bool) -> bool {
    use crate::resource::{DEPTH_FORMATS, family};
    let d = unsafe { texture.GetDesc() };
    let allowed = if unordered {
        d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0
    } else {
        d.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 == 0
    };
    let own = d.Format.0 as u32;
    if !allowed || DEPTH_FORMATS.iter().any(|&(typed, _)| typed == own) {
        if unordered {
            crate::resource::DEPTH_UNORDERED[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        once!(
            unordered,
            format = own,
            flags = d.Flags.0,
            "view the host does not allow"
        );
        return false;
    }
    let typeless = family(own) == own && family(own + 1) == own;
    if let Some(format) = format.as_deref_mut()
        && unordered
        && let Some(&(_, linear)) = crate::resource::SRGB
            .iter()
            .find(|&&(s, _)| s == format.0 as u32)
    {
        format.0 = linear as i32;
    }
    let view = format.as_ref().map_or(0, |f| f.0 as u32);
    if view == 0 {
        return !typeless;
    }
    if view != own && crate::resource::castable_to(own, view, unordered) && crate::resource::is_castable(texture) {
        return true;
    }
    if view != own && crate::resource::target_format(view) == own {
        if let Some(format) = format {
            *format = d.Format;
        }
        return true;
    }
    if family(view) != family(own) {
        once!(view, own, "view format of another family");
        return false;
    }
    if let Some(format) = format
        && !typeless
    {
        crate::resource::note_cast(
            if unordered { "unordered access" } else { "shader resource" },
            own,
            view,
        );
        *format = d.Format;
    }
    true
}

fn twin_uav(
    twin: &ID3D12Resource,
    desc: Option<&D3D12_UNORDERED_ACCESS_VIEW_DESC>,
) -> Option<D3D12_UNORDERED_ACCESS_VIEW_DESC> {
    let d = unsafe { twin.GetDesc() };
    let mut desc = desc.cloned().unwrap_or_else(|| {
        let mut all = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        if d.DepthOrArraySize > 1 {
            all.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
            all.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_UAV {
                ArraySize: u32::from(d.DepthOrArraySize),
                ..Default::default()
            };
        }
        all
    });
    if d.Format.0 == 60 {
        let mut plane = 0;
        match desc.ViewDimension {
            D3D12_UAV_DIMENSION_TEXTURE2D => {
                let mut view = unsafe { desc.Anonymous.Texture2D };
                plane = std::mem::take(&mut view.PlaneSlice);
                desc.Anonymous.Texture2D = view;
            }
            D3D12_UAV_DIMENSION_TEXTURE2DARRAY => {
                let mut view = unsafe { desc.Anonymous.Texture2DArray };
                plane = std::mem::take(&mut view.PlaneSlice);
                desc.Anonymous.Texture2DArray = view;
            }
            _ => {}
        }
        if plane != 1 && !matches!(desc.Format.0, 22 | 47) {
            return None;
        }
        desc.Format.0 = 62;
        return Some(desc);
    }
    desc.Format.0 = match (desc.Format.0, d.Format.0) {
        (0 | 53 | 55 | 19..=21 | 44..=46, 53) => 56,
        (0 | 39 | 40 | 19..=21 | 44..=46, 39) => 41,
        (other, _) => other,
    };
    Some(desc)
}

fn constant_bytes(size: u32) -> u32 {
    const LARGEST: u32 = 64 << 10;
    size.min(LARGEST).next_multiple_of(256)
}

fn constant_descs(
    base: u64,
    width: u64,
    gpu: u64,
    size: u32,
) -> Option<(D3D12_CONSTANT_BUFFER_VIEW_DESC, Option<D3D12_SHADER_RESOURCE_VIEW_DESC>)> {
    let offset = gpu.checked_sub(base).filter(|&o| o < width && crate::port_cbv::raw_ok(o))?;
    let room = width - offset;
    let want = u64::from(constant_bytes(size));
    let cbv_size = want.min(room & !255) as u32;
    let cbv = if gpu.is_multiple_of(256) && cbv_size > 0 {
        D3D12_CONSTANT_BUFFER_VIEW_DESC {
            BufferLocation: gpu,
            SizeInBytes: cbv_size,
        }
    } else {
        D3D12_CONSTANT_BUFFER_VIEW_DESC::default()
    };
    let bytes = want.min(room) & !3;
    let raw = (bytes > 0).then_some(D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: offset / 4,
                NumElements: (bytes / 4) as u32,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    });
    Some((cbv, raw))
}

fn constant_twinned(
    buffer: &ID3D12Resource,
    gpu: u64,
    size: u32,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> bool {
    let Some(host) = host() else { return false };
    let (base, width) = unsafe { (buffer.GetGPUVirtualAddress(), buffer.GetDesc().Width) };
    let Some((cbv, raw)) = constant_descs(base, width, gpu, size) else {
        return false;
    };
    unsafe {
        host.device.CreateConstantBufferView(Some(&cbv), at);
        match raw {
            Some(raw) => host.device.CreateShaderResourceView(buffer, Some(&raw), twin),
            None => null_buffer_view(twin),
        }
    }
    crate::port_cbv::twinned();
    true
}

fn make(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<Kept> {
    make_twinned(view, at, None, None)
}

fn make_twinned(
    view: &View,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
    bias: Option<&mut u32>,
) -> Option<Kept> {
    let _describing = crate::descriptor::Describing::enter();
    let host = host()?;
    let device = &host.device;
    match view {
        &View::Constant(address, size) => {
            if crate::heap_twin::cbv_direct()
                && address.is_multiple_of(256)
                && let Some((buffer, gpu)) = crate::heap_twin::constants_at(address, u64::from(constant_bytes(size)))
                && gpu.is_multiple_of(256)
            {
                let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
                    BufferLocation: gpu,
                    SizeInBytes: constant_bytes(size),
                };
                unsafe {
                    device.CreateConstantBufferView(Some(&desc), at);
                    if let Some(twin) = twin {
                        device.CreateConstantBufferView(Some(&desc), twin);
                    }
                }
                return Some(Some(buffer));
            }
            let shadow = crate::shadow::find(address, u64::from(size))?;
            let gpu = shadow.gpu(address);
            if let Some(twin) = twin.filter(|_| crate::port_cbv::on()) {
                return constant_twinned(&shadow.buffer, gpu, size, at, twin)
                    .then(|| Some(shadow.buffer.clone()));
            }
            if gpu % 256 != 0 {
                once!(
                    address = format_args!("{address:#x}"),
                    "constant buffer not 256-byte aligned on the host"
                );
                return None;
            }
            let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
                BufferLocation: gpu,
                SizeInBytes: constant_bytes(size),
            };
            unsafe {
                device.CreateConstantBufferView(Some(&desc), at);
                if let Some(twin) = twin {
                    device.CreateConstantBufferView(Some(&desc), twin);
                }
            }
            Some(Some(shadow.buffer.clone()))
        }
        View::Shader(resource, desc) => {
            let resource = *resource as crate::object::This;
            if let Some(console_va) = tlas_view_va(view)
                && crate::hwrt::active()
            {
                let (host_va, kept) = crate::hwrt::tlas_for_descriptor(console_va)?;
                unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&tlas_srv(host_va)), at) };
                return Some(Some(kept));
            }
            if let Some(copy) = crate::resource::host_copy(resource) {
                let texture = &copy.texture;
                #[cfg(feature = "diagnostics")]
                {
                    let own = unsafe { texture.GetDesc() }.Format.0;
                    if matches!(own, 19..=22 | 44..=47) {
                        static SEEN: Mutex<Vec<(i32, Option<[u32; 10]>)>> = Mutex::new(Vec::new());
                        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                        if seen.len() < 64 && !seen.contains(&(own, *desc)) {
                            seen.push((own, *desc));
                            tracing::info!(
                                ?resource,
                                texture_format = own,
                                view = ?desc,
                                "shader view of a depth-stencil texture"
                            );
                        }
                    }
                }
                let mut desc = desc.as_ref().map(srv_desc);
                if desc.is_none() {
                    desc = crate::resource::shared_whole_view(resource, texture);
                }
                if !fits(texture, desc.as_mut().map(|d| &mut d.Format), false) {
                    return None;
                }
                if let Some(first) = crate::resource::first_shown(resource)
                    && first > 0
                {
                    let own = unsafe { texture.GetDesc() };
                    let whole = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: own.Format,
                        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                        Shader4ComponentMapping: 5768,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_SRV {
                                MostDetailedMip: 0,
                                MipLevels: u32::MAX,
                                PlaneSlice: 0,
                                ResourceMinLODClamp: 0.0,
                            },
                        },
                    };
                    crate::tiles::show_from(desc.get_or_insert(whole), first, u32::from(own.MipLevels));
                }
                if copy.base > 0
                    && let Some(desc) = &mut desc
                {
                    let levels = u32::from(unsafe { texture.GetDesc() }.MipLevels);
                    from_base(desc, copy.base, levels);
                }
                unsafe {
                    device.CreateShaderResourceView(
                        texture,
                        desc.as_ref().map(std::ptr::from_ref),
                        at,
                    )
                };
                Some(Some(texture.clone()))
            } else if let (Some((data, len)), Some(desc)) =
                (crate::resource::buffer_bytes(resource), desc)
            {
                buffer_srv(data as u64, len, srv_desc(desc), at, twin, bias)
            } else {
                None
            }
        }
        View::Unordered(resource, _counter, desc) => {
            let resource = *resource as crate::object::This;
            let Some(texture) = crate::resource::host_resource(resource) else {
                return match (crate::resource::buffer_bytes(resource), desc) {
                    (Some((data, len)), Some(desc)) => {
                        buffer_uav(data as u64, len, uav_desc(desc), at, twin, bias)
                    }
                    _ => None,
                };
            };
            if crate::resource::depth_and_unordered(resource) {
                static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 512 {
                    tracing::info!(
                        ?resource,
                        view = ?desc,
                        "unordered access view of a depth texture"
                    );
                }
            }
            let mut desc = desc.as_ref().map(uav_desc);
            let twin = crate::resource::twin_resource(resource)
                .and_then(|twin| Some((twin, twin_uav(twin, desc.as_ref())?)))
                .or_else(|| {
                    let twin = crate::resource::twin_plane_resource(resource)?;
                    Some((twin, twin_uav(twin, desc.as_ref())?))
                });
            let texture = match twin {
                Some((twin, view)) => {
                    desc = Some(view);
                    twin
                }
                None => texture,
            };
            if !fits(texture, desc.as_mut().map(|d| &mut d.Format), true) {
                return None;
            }
            unsafe {
                device.CreateUnorderedAccessView(
                    texture,
                    None::<&ID3D12Resource>,
                    desc.as_ref().map(std::ptr::from_ref),
                    at,
                )
            };
            Some(Some(texture.clone()))
        }
        View::Sampler(words) => {
            let desc = unsafe {
                std::ptr::from_ref(words)
                    .cast::<D3D12_SAMPLER_DESC>()
                    .read_unaligned()
            };
            unsafe { device.CreateSampler(&desc, at) };
            Some(None)
        }
        View::ConsoleSampler(words) => {
            let desc = crate::sampler::console(words, crate::sampler::aniso_point_mip(device));
            unsafe { device.CreateSampler(&desc, at) };
            Some(None)
        }
        View::Placed(unordered, resource, desc) => {
            if let Some(view) = placed_texture(view) {
                return make(&view, at);
            }
            const BUFFER: u32 = 1;
            if resource[0] != BUFFER {
                let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                if *unordered || at != 0 {
                    static SAID: Mutex<std::collections::BTreeSet<u64>> = Mutex::new(std::collections::BTreeSet::new());
                    static TIMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                    let times = TIMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
                    if (said.len() < 64 && said.insert(at)) || times.is_power_of_two() {
                        tracing::warn!(
                            address = format_args!("{at:#x}"),
                            unordered = *unordered,
                            times,
                            "placed texture view not mirrored (null): resource {resource:?}, view {:?}",
                            &desc[..10]
                        );
                    }
                }
                return None;
            }
            let len = u64::from(resource[4]) | u64::from(resource[5]) << 32;
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            let words: &[u32; 10] = desc[..10].try_into().unwrap_or(&[0; 10]);
            if len == 0 {
                return None;
            }
            if *unordered {
                buffer_uav(address, len, uav_desc(words), at, twin, bias)
            } else {
                buffer_srv(address, len, srv_desc(words), at, twin, bias)
            }
        }
    }
}

fn from_base(desc: &mut D3D12_SHADER_RESOURCE_VIEW_DESC, base: u32, levels: u32) {
    let levels = levels.max(1);
    let shift = |most: &mut u32, mips: &mut u32, min_lod: &mut f32| {
        let lost = base.saturating_sub(*most);
        *most = most.saturating_sub(base).min(levels - 1);
        if *mips != u32::MAX {
            *mips = mips.saturating_sub(lost).max(1).min(levels - *most);
        }
        *min_lod = (*min_lod - base as f32).max(0.0);
    };
    match desc.ViewDimension {
        D3D12_SRV_DIMENSION_TEXTURE2D => {
            let t = unsafe { &mut desc.Anonymous.Texture2D };
            shift(&mut t.MostDetailedMip, &mut t.MipLevels, &mut t.ResourceMinLODClamp);
        }
        D3D12_SRV_DIMENSION_TEXTURE2DARRAY => {
            let t = unsafe { &mut desc.Anonymous.Texture2DArray };
            shift(&mut t.MostDetailedMip, &mut t.MipLevels, &mut t.ResourceMinLODClamp);
        }
        _ => {}
    }
}

pub(crate) static KEPT_VIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn keep_views() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_KEEP_VIEWS").is_none_or(|v| v != "0"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kin {
    Same,
    Moved,
    Sized,
    Other,
    None,
}

impl Kin {
    fn kept(self, keep: u8) -> bool {
        match self {
            Kin::Same => true,
            Kin::Moved | Kin::Sized => keep >= 1,
            Kin::Other => keep >= 2,
            Kin::None => false,
        }
    }
}

fn kin(old: &View, new: &View) -> Kin {
    if same_placed_texture(old, new) {
        return Kin::Same;
    }
    if let (View::Placed(false, a, from), View::Placed(false, b, to)) = (old, new) {
        if a[0] == 1 || b[0] == 1 || from[1] != to[1] {
            return Kin::None;
        }
        if a[0] == b[0] && a[2..13] == b[2..13] {
            return Kin::Moved;
        }
        let (wide, high) = ([a[4], b[4]].map(u64::from), [a[6], b[6]].map(u64::from));
        return if from[0] == to[0] && a[0] == b[0] && wide[0] * high[1] == wide[1] * high[0] {
            Kin::Sized
        } else {
            Kin::Other
        };
    }
    let dimension = |view: &View| match view {
        View::Placed(false, resource, desc) if resource[0] != 1 => desc[1],
        View::Shader(r, Some(desc)) if crate::resource::buffer_bytes(*r as crate::object::This).is_none() => desc[1],
        _ => 0,
    };
    match (dimension(old), dimension(new)) {
        (0, _) | (_, 0) => Kin::None,
        (a, b) if a == b => Kin::Other,
        _ => Kin::None,
    }
}

fn keep_shown() -> u8 {
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(on) = crate::ab::pick("LEILA_KEEP_SHOWN") {
        return if on { 2 } else { 0 };
    }
    static KEEP: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *KEEP.get_or_init(|| std::env::var("LEILA_KEEP_SHOWN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1))
}

fn keep_checked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_KEEP_SHOWN").map_or(true, |v| v.trim() == "checked"))
}

static CHECKED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn before_of(shown: u64, old: Option<&View>, new: &View, kept: bool) -> noneutral::Before {
    use noneutral::Before;
    if shown == 0 {
        return Before::Nothing;
    }
    match old.map(|old| kin(old, new)) {
        Some(Kin::Same) => Before::Same,
        Some(Kin::None) | None => Before::Nothing,
        Some(_) => Before::Other { kept },
    }
}

fn unmade_why(view: &View) -> noneutral::Unmade {
    use noneutral::Unmade;
    const STRUCTURE: u32 = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
    let copy = |this: crate::object::This| match crate::resource::made_copy(this) {
        Some(_) => Unmade::NotAllowed,
        None => Unmade::Refused,
    };
    match view {
        View::Shader(_, Some(desc)) if desc[1] == STRUCTURE => Unmade::Structure,
        View::Placed(false, _, desc) if desc[1] == STRUCTURE => Unmade::Structure,
        View::Shader(0, _) => Unmade::Null,
        View::Shader(r, _) => copy(*r as crate::object::This),
        View::Placed(false, resource, desc) => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            if address == 0 {
                return Unmade::Null;
            }
            match crate::resource::texture_at_made(address, resource) {
                Some(this) => copy(this),
                None => Unmade::PlacedNotMade,
            }
        }
        _ => Unmade::Null,
    }
}

fn replaces_kept(before: noneutral::Before) -> bool {
    noneutral::mode() == 2 && matches!(before, noneutral::Before::Other { .. })
}

fn kept_meanwhile(old: &View, new: &View) -> bool {
    match kin(old, new) {
        Kin::Same => true,
        Kin::Moved if keep_checked() => {
            let same = moved_whole(old, new);
            CHECKED[usize::from(!same)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            same
        }
        kin => kin.kept(keep_shown()),
    }
}

fn moved_whole(old: &View, new: &View) -> bool {
    let (View::Placed(false, resource, from), View::Placed(false, _, to)) = (old, new) else {
        return false;
    };
    let at = |d: &[u32]| u64::from(d[10]) | u64::from(d[11]) << 32;
    let Some(bytes) = crate::resource::placed_bytes(resource) else {
        return false;
    };
    same_ends(at(from), at(to), bytes, |at, out| crate::host::read_into(at as *const u8, out))
}

fn same_ends(a: u64, b: u64, bytes: u64, read: impl Fn(u64, &mut [u8]) -> bool) -> bool {
    const END: u64 = 4096;
    if a == 0 || b == 0 || bytes == 0 {
        return false;
    }
    let ends = if bytes <= 2 * END { vec![(0, bytes)] } else { vec![(0, END), (bytes - END, END)] };
    let (mut x, mut y) = (vec![0u8; END as usize * 2], vec![0u8; END as usize * 2]);
    ends.into_iter().all(|(offset, len)| {
        let len = len as usize;
        read(a + offset, &mut x[..len]) && read(b + offset, &mut y[..len]) && x[..len] == y[..len]
    })
}

static REWRITTEN: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

fn rewritten(kin: Kin, kept: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    let class = match kin {
        Kin::Moved | Kin::Same => 0,
        Kin::Sized => 1,
        Kin::Other => 2,
        Kin::None => 3,
    };
    REWRITTEN[class].fetch_add(1, Relaxed);
    REWRITTEN[4].fetch_add(u64::from(kept), Relaxed);
    let n: u64 = REWRITTEN[..4].iter().map(|n| n.load(Relaxed)).sum();
    if n.is_multiple_of(5000) && hurry_on() {
        let h: Vec<u64> = HURRY.iter().map(|n| n.load(Relaxed)).collect();
        tracing::info!(
            "slots that showed a texture and were written with another, since the start: {} of the same kind elsewhere, {} of another size, {} others, {} of another dimension; {} of them kept what they showed meanwhile (LEILA_KEEP_SHOWN); LEILA_KEEP_SHOWN=3: of another dimension {} buffer views, {} textures; {} whose new texture had a host copy already, {} without, {} not known; texture slots hurried {} (of them {} that showed no texture), hurry passes {} taking {} slots, {} frames that reached their count (LEILA_HURRY_PASSES), {} asks while a pass ran",
            REWRITTEN[0].load(Relaxed),
            REWRITTEN[1].load(Relaxed),
            REWRITTEN[2].load(Relaxed),
            REWRITTEN[3].load(Relaxed),
            REWRITTEN[4].load(Relaxed),
            h[HURRY_NONE_BUFFER],
            h[HURRY_NONE_TEXTURE],
            h[HURRY_HAD_COPY],
            h[HURRY_NO_COPY],
            h[HURRY_COPY_UNKNOWN],
            h[HURRY_MARKED],
            h[HURRY_MARKED_FRESH],
            h[HURRY_PASSES],
            h[HURRY_TAKEN],
            h[HURRY_CAPPED],
            h[HURRY_BUSY],
        );
    } else if n.is_multiple_of(5000) {
        tracing::info!(
            "slots that showed a texture and were written with another, since the start: {} of the same kind elsewhere, {} of another size, {} others, {} of another dimension; {} of them kept what they showed meanwhile (LEILA_KEEP_SHOWN); moved ones checked: {} with the same bytes kept, {} with other bytes shown neutral (LEILA_KEEP_SHOWN=checked)",
            REWRITTEN[0].load(Relaxed),
            REWRITTEN[1].load(Relaxed),
            REWRITTEN[2].load(Relaxed),
            REWRITTEN[3].load(Relaxed),
            REWRITTEN[4].load(Relaxed),
            CHECKED[0].load(Relaxed),
            CHECKED[1].load(Relaxed)
        );
    }
}

fn hurry_on() -> bool {
    keep_shown() == 3
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Meanwhile {
    kept: bool,
    hurry: bool,
}

fn meanwhile(keep: u8, kin: Option<Kin>, new_texture: bool) -> Meanwhile {
    Meanwhile {
        kept: kin.is_some_and(|kin| kin.kept(keep)),
        hurry: keep == 3 && new_texture && kin != Some(Kin::Same),
    }
}

fn hurry_due(pending: u64, main_ran: bool, passes: u32, most: u32) -> bool {
    pending > 0 && main_ran && passes < most
}

fn recheck_share(max: usize) -> usize {
    (max / 16).clamp(1, 256)
}

fn hurry_most() -> u32 {
    static MOST: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| std::env::var("LEILA_HURRY_PASSES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(4))
}

#[derive(Default)]
struct Hurry {
    pending: AtomicU64,
    frame: AtomicU64,
    passes: std::sync::atomic::AtomicU32,
    pass: Mutex<()>,
}

static HURRY: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
const HURRY_NONE_BUFFER: usize = 0;
const HURRY_NONE_TEXTURE: usize = 1;
const HURRY_HAD_COPY: usize = 2;
const HURRY_NO_COPY: usize = 3;
const HURRY_COPY_UNKNOWN: usize = 10;
const HURRY_MARKED: usize = 4;
const HURRY_MARKED_FRESH: usize = 5;
const HURRY_PASSES: usize = 6;
const HURRY_TAKEN: usize = 7;
const HURRY_CAPPED: usize = 8;
const HURRY_BUSY: usize = 9;

fn rewritten3(kin: Kin, new: &View, waiting: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    if kin == Kin::None {
        let texture = is_texture_view(new);
        HURRY[if texture { HURRY_NONE_TEXTURE } else { HURRY_NONE_BUFFER }].fetch_add(1, Relaxed);
        if !texture {
            return;
        }
    }
    let had = match new {
        _ if waiting => Some(false),
        #[cfg(feature = "diagnostics")]
        View::Placed(false, resource, desc) => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            Some(
                crate::resource::texture_at_made(address, resource)
                    .is_some_and(|this| crate::resource::made_copy(this).is_some()),
            )
        }
        View::Shader(r, _) => Some(crate::resource::made_copy(*r as crate::object::This).is_some()),
        _ => None,
    };
    HURRY[match had {
        Some(true) => HURRY_HAD_COPY,
        Some(false) => HURRY_NO_COPY,
        None => HURRY_COPY_UNKNOWN,
    }]
    .fetch_add(1, Relaxed);
}

impl HostHeap {
    fn hurry(&self, fresh: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        self.hurry.pending.fetch_add(1, Relaxed);
        HURRY[HURRY_MARKED].fetch_add(1, Relaxed);
        HURRY[HURRY_MARKED_FRESH].fetch_add(u64::from(fresh), Relaxed);
    }

    pub(crate) fn hurry_pass(&self, frame: u64) -> Option<std::sync::MutexGuard<'_, ()>> {
        use std::sync::atomic::Ordering::Relaxed;
        if !(hurry_on() || crate::resource::tex_residency_on()) || self.hurry.pending.load(Relaxed) == 0 {
            return None;
        }
        if self.hurry.frame.swap(frame, Relaxed) != frame {
            self.hurry.passes.store(0, Relaxed);
        }
        let passes = self.hurry.passes.load(Relaxed);
        let most = hurry_most();
        if !hurry_due(self.hurry.pending.load(Relaxed), self.buffer_frame.load(Relaxed) == frame, passes, most) {
            if passes == most && self.hurry.passes.compare_exchange(most, most + 1, Relaxed, Relaxed).is_ok() {
                HURRY[HURRY_CAPPED].fetch_add(1, Relaxed);
            }
            return None;
        }
        let Ok(guard) = self.hurry.pass.try_lock() else {
            HURRY[HURRY_BUSY].fetch_add(1, Relaxed);
            return None;
        };
        let taken = self.hurry.pending.swap(0, Relaxed);
        if taken == 0 {
            return None;
        }
        self.hurry.passes.fetch_add(1, Relaxed);
        HURRY[HURRY_PASSES].fetch_add(1, Relaxed);
        HURRY[HURRY_TAKEN].fetch_add(taken, Relaxed);
        Some(guard)
    }

    pub(crate) fn texture_pass_guard(&self) -> Option<std::sync::MutexGuard<'_, ()>> {
        (hurry_on() || crate::resource::tex_residency_on())
            .then(|| self.hurry.pass.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

#[cfg(feature = "diagnostics")]
fn same_bytes(old: u64, new: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    static SEEN: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];
    let view = |key: u64| view_at(key as u32, (key >> 32) as u32);
    let (Some(old), Some(new)) = (view(old), view(new)) else {
        return;
    };
    let held = |view: &View| {
        let View::Placed(false, resource, desc) = view else {
            return None;
        };
        let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
        crate::resource::texture_held(crate::resource::texture_at_made(address, resource)?)
    };
    let class = match kin(&old, &new) {
        Kin::Moved => 0,
        Kin::Same | Kin::None => return,
        _ => 3,
    };
    let which = match (held(&old), held(&new)) {
        (Some(a), Some(b)) if a == b => 0,
        (Some(a), Some(b)) if a.0 == b.0 => 1,
        _ => 2,
    };
    SEEN[class + which].fetch_add(1, Relaxed);
    let n: u64 = SEEN.iter().map(|n| n.load(Relaxed)).sum();
    if n.is_multiple_of(1000) {
        let seen: Vec<u64> = SEEN.iter().map(|n| n.load(Relaxed)).collect();
        tracing::info!(
            "slots that went on showing another texture until the new one came, since the start: of one of the same kind elsewhere {} had the new one's bytes, {} others, {} not known; of others {}, {}, {}",
            seen[0], seen[1], seen[2], seen[3], seen[4], seen[5]
        );
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn pop_causes() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    let all: u64 = REWRITTEN[..4].iter().map(|n| n.load(Relaxed)).sum();
    let kept = REWRITTEN[4].load(Relaxed);
    [all.saturating_sub(kept), kept, LATE[3].load(Relaxed), STALE[0].load(Relaxed)]
}

fn quick_mirror() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_QUICK_MIRROR").is_none_or(|v| v != "0"))
}

pub(crate) struct Copied<'a> {
    at: *mut u8,
    len: usize,
    step: usize,
    _held: std::sync::MutexGuard<'a, Vec<u8>>,
}

unsafe impl Sync for Copied<'_> {}

impl Copied<'_> {
    pub(crate) unsafe fn changes(&self, first: u32, records: &[u8], out: &mut Vec<u32>) {
        let at = first as usize * self.step;
        let end = (at + records.len()).min(self.len);
        if at >= end {
            return;
        }
        let last = unsafe { std::slice::from_raw_parts_mut(self.at.add(at), end - at) };
        changed_records(last, &records[..end - at], self.step, first, out);
    }

    pub(crate) unsafe fn changes_in_place(&self, first: u32, title: *const u8, count: usize, bits: &mut Vec<u64>, out: &mut Vec<u32>) -> bool {
        let at = first as usize * self.step;
        let count = count.min(self.len.saturating_sub(at) / 32);
        if self.step != 32 || count == 0 {
            return true;
        }
        bits.clear();
        bits.resize(count.div_ceil(64), 0);
        let whole = unsafe { crate::safecopy::changed(title, self.at.add(at), count, bits) };
        for (n, &word) in bits.iter().enumerate() {
            let mut word = word;
            while word != 0 {
                out.push(first + (n * 64) as u32 + word.trailing_zeros());
                word &= word - 1;
            }
        }
        whole
    }

    pub(crate) unsafe fn seen(&self, first: u32, count: usize) -> &[u8] {
        let at = (first as usize * self.step).min(self.len);
        let len = (count * self.step).min(self.len - at);
        unsafe { std::slice::from_raw_parts(self.at.add(at), len) }
    }
}

fn changed_records(last: &mut [u8], records: &[u8], step: usize, first: u32, out: &mut Vec<u32>) {
    const AT_A_TIME: usize = 16;
    let block = AT_A_TIME * step;
    for (b, (old, new)) in last.chunks_mut(block).zip(records.chunks(block)).enumerate() {
        if old == new {
            continue;
        }
        for (n, (old, new)) in old.chunks_exact_mut(step).zip(new.chunks_exact(step)).enumerate() {
            if old != new {
                old.copy_from_slice(new);
                out.push(first + (b * AT_A_TIME + n) as u32);
            }
        }
    }
}

#[cfg(test)]
mod changed_records_tests {
    use super::changed_records;

    #[test]
    fn changed_records_are_those_that_differ_one_by_one() {
        for (step, count) in [(32usize, 128usize), (32, 2048), (16, 77), (32, 5), (32, 17)] {
            let mut seed = 7u64;
            let mut random = move || {
                seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
                (seed >> 33) as usize
            };
            let mut last: Vec<u8> = (0..step * count).map(|_| random() as u8).collect();
            let mut now = last.clone();
            let mut differ = Vec::new();
            for slot in 0..count {
                if random() % 9 == 0 {
                    now[slot * step + random() % step] ^= 1 + (random() % 255) as u8;
                    differ.push(1000 + slot as u32);
                }
            }
            let mut out = Vec::new();
            changed_records(&mut last, &now, step, 1000, &mut out);
            assert_eq!(out, differ);
            assert_eq!(last, now);
            out.clear();
            changed_records(&mut last, &now, step, 1000, &mut out);
            assert!(out.is_empty());
        }
    }
}

fn same_placed_texture(a: &View, b: &View) -> bool {
    match (a, b) {
        (View::Placed(false, resource, desc), View::Placed(false, other, other_desc)) => {
            let same = |from: usize, to: usize| resource[from..to] == other[from..to];
            resource[0] != 1 && resource[0] == other[0] && same(2, 13) && desc[10..12] == other_desc[10..12]
        }
        _ => false,
    }
}

pub(crate) fn placed_texture(view: &View) -> Option<View> {
    const BUFFER: u32 = 1;
    let View::Placed(false, resource, desc) = view else {
        return None;
    };
    if resource[0] == BUFFER {
        return None;
    }
    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    let texture = crate::resource::texture_at(address, resource)?;
    crate::resource::want_level(texture, crate::resource::first_mip(desc));
    Some(View::Shader(texture as usize, desc[..10].try_into().ok()))
}

fn null_for(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let is_buffer = |r: &usize| crate::resource::buffer_bytes(*r as crate::object::This).is_some();
    let (buffer, dimension) = match view {
        View::Unordered(r, _, desc) => (
            is_buffer(r) || desc.is_some_and(|d| d[1] == 1),
            desc.map(|d| d[1]),
        ),
        View::Placed(true, resource, desc) => (resource[0] == 1, Some(desc[1])),
        View::Shader(r, desc) if is_buffer(r) || desc.is_some_and(|d| d[1] == 1) => {
            return null_buffer_view(at);
        }
        View::Placed(false, resource, _) if resource[0] == 1 => return null_buffer_view(at),
        View::Shader(_, Some(desc)) => return null_like(desc, at),
        View::Placed(false, _, desc) => {
            return null_like(desc[..10].try_into().unwrap_or(&[0; 10]), at);
        }
        View::Constant(..) => {
            let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC::default();
            return unsafe { host.device.CreateConstantBufferView(Some(&desc), at) };
        }
        _ => return null_view(at),
    };
    let desc = if buffer {
        D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_UINT,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            ..Default::default()
        }
    } else {
        null_uav_desc(dimension)
    };
    unsafe {
        host.device.CreateUnorderedAccessView(
            None::<&ID3D12Resource>,
            None::<&ID3D12Resource>,
            Some(&desc),
            at,
        )
    };
}

pub(super) fn null_uav_desc(dimension: Option<u32>) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    let mut desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_UINT,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        ..Default::default()
    };
    match dimension.map(|d| D3D12_UAV_DIMENSION(d as i32)) {
        Some(D3D12_UAV_DIMENSION_TEXTURE1D) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE1D;
        }
        Some(D3D12_UAV_DIMENSION_TEXTURE1DARRAY) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE1DARRAY;
            desc.Anonymous.Texture1DArray = D3D12_TEX1D_ARRAY_UAV {
                ArraySize: 1,
                ..Default::default()
            };
        }
        Some(D3D12_UAV_DIMENSION_TEXTURE2DARRAY) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
            desc.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_UAV {
                ArraySize: 1,
                ..Default::default()
            };
        }
        Some(D3D12_UAV_DIMENSION_TEXTURE3D) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE3D;
            desc.Anonymous.Texture3D = D3D12_TEX3D_UAV {
                WSize: u32::MAX,
                ..Default::default()
            };
        }
        _ => {}
    }
    desc
}

fn null_buffer_view(at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                NumElements: 1,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                ..Default::default()
            },
        },
    };
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at)
    };
}

fn null_like(words: &[u32; 10], at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(desc) = null_like_desc(words) else {
        return null_view(at);
    };
    let Some(host) = host() else { return };
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at)
    };
}

pub(super) fn null_like_desc(words: &[u32; 10]) -> Option<D3D12_SHADER_RESOURCE_VIEW_DESC> {
    const TEXTURES: std::ops::RangeInclusive<u32> = 2..=10;
    if !TEXTURES.contains(&words[1]) {
        return None;
    }
    let mut w = [0u32; 10];
    w[1] = words[1];
    match words[1] {
        6 => {}
        7 => w[5] = 1,
        3 | 5 | 10 => (w[5], w[7]) = (1, 1),
        _ => w[5] = 1,
    }
    let mut desc = srv_desc(&w);
    desc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    desc.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    Some(desc)
}

fn null_view(at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MipLevels: 1,
                ..Default::default()
            },
        },
    };
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at)
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rr(size: u64, offset: u64, len: u64) -> (Option<(u64, u32)>, Option<Cut>) {
        let (range, cut) = raw_range(size, offset, len);
        (range.map(|v| (v.first, v.elements)), cut)
    }

    fn range(size: u64, offset: u64, len: u64) -> Option<(u64, u32)> {
        rr(size, offset, len).0
    }

    #[test]
    fn the_range_stays_inside_the_buffer() {
        assert_eq!(range(1024, 0, 256), Some((0, 64)));
        assert_eq!(range(1024, 768, 512), Some((192, 64)));
        assert_eq!(range(1024, 1024, 16), None, "a start at the end");
        assert_eq!(range(1024, 1040, 16), None, "a start past the end");
        assert_eq!(range(100, 112, 16), None, "no intersection: never the tail");
        assert_eq!(range(100, 96, 16), Some((24, 1)), "the last dword");
        assert_eq!(range(100, 96, 4), Some((24, 1)));
        assert_eq!(range(0, 0, 16), None, "an empty buffer");
        assert_eq!(range(3, 0, 16), None, "no whole dword");
        assert_eq!(range(1024, 0, 0), Some((0, 1)), "the floor of one element stands");
        assert_eq!(range(1024, 0, 1), Some((0, 1)), "as does a length under a dword");
        assert_eq!(range(1024, 3, 16), None, "not on 16 bytes");
        assert_eq!(range(1024, u64::MAX, 16), None, "no wrap, no clamp back");
        assert_eq!(range(1024, 0, u64::MAX), Some((0, 256)), "the length is cut");
    }

    #[test]
    fn the_cause_is_the_one_the_counters_would_report() {
        assert_eq!(rr(100, 112, 16), (None, Some(Cut::Past)));
        assert_eq!(rr(1024, 3, 16), (None, Some(Cut::Unaligned)));
        assert_eq!(rr(1024, 0, 0), (Some((0, 1)), Some(Cut::Short)));
        assert_eq!(rr(1024, 768, 512), (Some((192, 64)), Some(Cut::Length)));
        assert_eq!(rr(1024, 0, 256), (Some((0, 64)), None));
        assert_eq!(rr(1024, 0, 1020), (Some((0, 255)), None), "255 of 256 dwords");
    }

    #[test]
    fn a_start_past_32_bits_is_kept() {
        let size = 1u64 << 40;
        let offset = (u64::from(u32::MAX) + 10) * 16;
        let range = range(size, offset, 64).expect("inside the buffer");
        assert_eq!(range.0, offset / 4);
        assert!(range.0 > u64::from(u32::MAX));
        assert_eq!(range.1, 16);
    }

    #[test]
    fn the_length_is_cut_at_32_bits() {
        let size = 1u64 << 40;
        assert_eq!(range(size, 0, u64::MAX), Some((0, u32::MAX)));
    }

    #[test]
    fn an_aligned_start_past_the_buffer_is_refused() {
        let size = 1u64 << 40;
        assert_eq!(rr(size, 1u64 << 60, 64), (None, Some(Cut::Past)));
        assert_eq!(rr(size, size, 64), (None, Some(Cut::Past)));
        assert_eq!(rr(size, size - 16, 64), (Some((size / 4 - 4, 4)), Some(Cut::Length)));
    }

    #[test]
    fn accepted_ranges_hold_their_invariant() {
        let sizes = [0u64, 1, 3, 4, 100, 1024, 4096, 1 << 30];
        let offsets = [0u64, 4, 16, 48, 96, 112, 1024, 1040, 4096, u64::MAX];
        let lens = [0u64, 1, 3, 4, 16, 512, 1 << 20, u64::MAX];
        for size in sizes {
            for offset in offsets {
                for len in lens {
                    let (range, _) = raw_range(size, offset, len);
                    let aligned = offset.is_multiple_of(16);
                    let inside = offset / 4 < size / 4;
                    match range {
                        Some(range) => {
                            assert!(range.elements > 0, "{size} {offset} {len}");
                            assert_eq!(
                                range.first,
                                offset / 4,
                                "{size} {offset} {len}: the start moved"
                            );
                            assert_eq!(range.first % 4, 0, "a raw view starts on 16 bytes");
                            assert!(
                                range.first + u64::from(range.elements) <= size / 4,
                                "{size} {offset} {len}: {} + {} past the buffer",
                                range.first,
                                range.elements
                            );
                        }
                        None => assert!(
                            !(aligned && inside),
                            "{size} {offset} {len}: refused though the rules allow it"
                        ),
                    }
                }
            }
        }
    }

    #[test]
    fn views_count_from_the_first_level_of_the_host_copy() {
        let view = |first, levels, clamp| {
            let mut desc = srv_desc(&[98, 4, 5768, 0, first, levels, 0, 0, 0, 0]);
            desc.Anonymous.Texture2D.ResourceMinLODClamp = clamp;
            from_base(&mut desc, 3, 9);
            let t = unsafe { desc.Anonymous.Texture2D };
            (t.MostDetailedMip, t.MipLevels, t.ResourceMinLODClamp)
        };
        assert_eq!(view(3, 4, 0.0), (0, 4, 0.0));
        assert_eq!(view(5, u32::MAX, 5.5), (2, u32::MAX, 2.5));
        assert_eq!(view(1, 4, 0.0), (0, 2, 0.0));
        assert_eq!(view(3, 12, 0.0), (0, 9, 0.0));
        let small = |first, levels| {
            let mut desc = srv_desc(&[98, 4, 5768, 0, first, levels, 0, 0, 0, 0]);
            from_base(&mut desc, 8, 4);
            let t = unsafe { desc.Anonymous.Texture2D };
            (t.MostDetailedMip, t.MipLevels)
        };
        assert_eq!(small(0, 12), (0, 4));
        assert_eq!(small(0, u32::MAX), (0, u32::MAX));
        assert_eq!(small(11, 1), (3, 1));
        assert_eq!(small(13, 1), (3, 1), "past the copy: its last level");
        let mut array = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_BC7_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
            Shader4ComponentMapping: 5768,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                    MostDetailedMip: 2,
                    MipLevels: 10,
                    FirstArraySlice: 0,
                    ArraySize: 1,
                    PlaneSlice: 0,
                    ResourceMinLODClamp: 0.0,
                },
            },
        };
        from_base(&mut array, 8, 4);
        let t = unsafe { array.Anonymous.Texture2DArray };
        assert_eq!((t.MostDetailedMip, t.MipLevels), (0, 4));
    }

    #[test]
    fn a_texture_not_there_yet_has_a_neutral_stand_in() {
        let Some(host) = host() else { return };
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .unwrap();
            let at = heap.GetCPUDescriptorHandleForHeapStart();
            let view = |dimension| View::Shader(0, Some([98, dimension, 5768, 0, 0, 1, 0, 1, 0, 0]));
            assert!(neutral_for(&view(4), at).is_some());
            assert!(neutral_for(&view(5), at).is_some());
            for dimension in [2, 3, 8, 9, 10] {
                assert_eq!(neutral_for(&view(dimension), at).is_some(), neutral_all_kinds(), "dimension {dimension}");
            }
            assert!(neutral_for(&view(6), at).is_none());
            assert!(host.device.GetDeviceRemovedReason().is_ok());
        }
    }

    #[test]
    fn packed_little_textures_leave_their_neighbours_alone() {
        let mut spans = Spans::default();
        assert_eq!(spans.rule, Rule::Start);
        let base = 0x7_2000_0000u64;
        let little = |n: u64| (base + n * 0x200, base + n * 0x200 + 0x200);
        for n in 0..4u32 {
            let (a, b) = little(u64::from(n));
            assert!(spans.note(10 + n, a, b, true).is_empty(), "texture {n}");
        }
        for n in (0..4u32).rev() {
            let (a, b) = little(u64::from(n));
            assert!(spans.note(10 + n, a, b, true).is_empty());
        }
        assert_eq!(spans.slots_at(little(2).0), vec![12]);
        assert_eq!(spans.note(20, little(1).0 + 0x40, little(1).0 + 0x1c0, true), vec![11]);
        assert_eq!(spans.note(21, little(2).0 + 0x40, little(2).0 + 0x240, true), vec![12, 13]);
        assert_eq!(spans.slots_at(little(0).0), vec![10]);
        let big = 0x7_3000_0000u64;
        assert!(spans.note(30, big, big + 0x40000, true).is_empty());
        assert_eq!(spans.note(31, big + 0x800, big + 0x40800, true), vec![30]);
        assert!(spans.note(32, big + 0x2000, big + 0x42000, true).is_empty());
    }

    #[test]
    fn heads_meet_inside_the_shorter_head() {
        assert!(heads_meet(0x1000, 0x5000, 0x1800, 0x2000));
        assert!(heads_meet(0x1800, 0x2000, 0x1000, 0x5000), "either order");
        assert!(!heads_meet(0x1000, 0x5000, 0x2000, 0x3000), "past the 4 KiB head");
        assert!(!heads_meet(0x1000, 0x1100, 0x1100, 0x1200), "right after a short one");
        assert!(heads_meet(0x1000, 0x1100, 0x10ff, 0x1200));
        assert!(heads_meet(0x1000, 0x1100, 0x1000, 0x1080), "the same start");
    }

    #[test]
    fn a_view_of_smaller_levels_is_not_told_of_memory_past_them() {
        let mut spans = Spans::default();
        spans.note(1, 0x10000, 0x50000, true);
        spans.shows(1, 3, 0x12000);
        spans.note(2, 0x10000, 0x50000, true);
        spans.shows(2, 0, 0x50000);
        assert_eq!(spans.slots_holding(0x11000, 0x11800), vec![1, 2]);
        assert_eq!(spans.slots_holding(0x20000, 0x21000), vec![2]);
        assert_eq!(spans.slots_in(0x20000, 0x21000), vec![2]);
        spans.forget(2);
        assert!(spans.slots_in(0x20000, 0x21000).is_empty());
        assert_eq!(spans.slots_in(0x0, 0x10001), vec![1]);
    }

    #[test]
    fn a_short_filling_is_looked_at_again_a_few_times() {
        let start = 0x7fee_1234_0000u64;
        let pending = || super::SHORT.lock().unwrap().0.remove(&start);
        for _ in 0..super::SHORT_IN_A_ROW {
            super::read_short(start);
            assert!(pending());
        }
        super::read_short(start);
        assert!(!pending());
        super::read_all(start);
        super::read_short(start);
        assert!(pending());
        super::read_all(start);
    }

    #[test]
    fn null_uavs_keep_the_titles_dimension() {
        let d = null_uav_desc(Some(8));
        assert_eq!(d.ViewDimension, D3D12_UAV_DIMENSION_TEXTURE3D);
        assert_eq!(unsafe { d.Anonymous.Texture3D.WSize }, u32::MAX);
        let d = null_uav_desc(Some(5));
        assert_eq!(d.ViewDimension, D3D12_UAV_DIMENSION_TEXTURE2DARRAY);
        assert_eq!(unsafe { d.Anonymous.Texture2DArray.ArraySize }, 1);
        let dimension = |d| null_uav_desc(d).ViewDimension;
        assert_eq!(dimension(Some(2)), D3D12_UAV_DIMENSION_TEXTURE1D);
        assert_eq!(dimension(Some(4)), D3D12_UAV_DIMENSION_TEXTURE2D);
        assert_eq!(dimension(None), D3D12_UAV_DIMENSION_TEXTURE2D);
        assert_eq!(dimension(Some(6)), D3D12_UAV_DIMENSION_TEXTURE2D);
    }

    #[test]
    fn spans_say_the_next_start_and_the_lowest_level_viewed() {
        let mut spans = Spans::default();
        spans.note(1, 0x1_0000, 0x1_0000 + 0x5_6000, true);
        spans.shows(1, 3, u64::MAX);
        spans.note(2, 0x1_0000, 0x1_0000 + 0x5_6000, true);
        spans.shows(2, 1, u64::MAX);
        spans.note(3, 0x1_6000, 0x1_6000 + 0x5_6000, true);
        assert_eq!(spans.next_start(0x1_0000, 0x1_0000 + 0x5_6000), Some(0x1_6000));
        assert_eq!(spans.next_start(0x1_6000, 0x1_6000 + 0x5_6000), None);
        assert_eq!(spans.first_viewed(0x1_0000), Some(1));
        assert_eq!(spans.first_viewed(0x1_6000), None);
        assert_eq!(spans.slots_at(0x1_0000), vec![1, 2]);
        spans.forget(2);
        assert_eq!(spans.first_viewed(0x1_0000), Some(3));
    }

    #[test]
    fn views_of_one_placed_texture_are_told_by_address_and_description() {
        let texture = [3, 0, 0, 0, 512, 0, 512, 0x8_0001, 98, 1, 0, 0x105, 0, 0];
        let view = |resource: [u32; 14], first_mip: u32, address: u32| {
            let mut desc = [0u32; 16];
            (desc[0], desc[1], desc[4], desc[5], desc[10], desc[11]) = (98, 4, first_mip, 8 - first_mip, address, 0xb);
            View::Placed(false, resource, desc)
        };
        let low = view(texture, 3, 0x1000_0000);
        assert!(same_placed_texture(&low, &view(texture, 0, 0x1000_0000)));
        assert!(!same_placed_texture(&low, &view(texture, 3, 0x2000_0000)));
        let mut wider = texture;
        wider[4] = 1024;
        assert!(!same_placed_texture(&low, &view(wider, 3, 0x1000_0000)));
        let mut buffer = texture;
        buffer[0] = 1;
        assert!(!same_placed_texture(&view(buffer, 3, 0x1000_0000), &view(buffer, 3, 0x1000_0000)));
        let View::Placed(_, resource, desc) = low.clone() else { unreachable!() };
        assert!(!same_placed_texture(&low, &View::Placed(true, resource, desc)));
        assert!(!same_placed_texture(&low, &View::Shader(0, None)));
    }

    #[test]
    fn structure_views_report_their_location_as_view_address() {
        const STRUCTURE: u32 = 11;
        let location = 0x0000_0007_8000_1200u64;
        let mut srv = [0u32; 10];
        srv[1] = STRUCTURE;
        assert_eq!(view_address(&View::Shader(0, Some(srv))), None);
        srv[4] = location as u32;
        srv[5] = (location >> 32) as u32;
        assert_eq!(view_address(&View::Shader(0, Some(srv))), Some(location));

        let mut placed = [0u32; 16];
        placed[1] = STRUCTURE;
        assert_eq!(view_address(&View::Placed(false, [0; 14], placed)), None);
        placed[4] = location as u32;
        placed[5] = (location >> 32) as u32;
        assert_eq!(
            view_address(&View::Placed(false, [0; 14], placed)),
            Some(location)
        );
    }

    #[test]
    fn ranges_that_touch_are_one() {
        let mut ranges = vec![(40, 50), (30, 40), (35, 40), (10, 20), (45, 60), (60, 61), (1, 1)];
        join(&mut ranges);
        assert_eq!(ranges, [(1, 1), (10, 20), (30, 61)]);
        join(&mut ranges);
        assert_eq!(ranges.len(), 3);
    }

    #[test]
    fn integer_typed_buffer_views_are_marked_in_the_table_of_strides() {
        use leila_shader::emit::{VIEW_INTEGER, VIEW_SIGNED};
        let uav = |format, stride, flags| View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));
        assert_eq!(view_kind(&uav(12, 0, 0)), VIEW_INTEGER, "R16G16B16A16_UINT");
        assert_eq!(view_kind(&uav(59, 0, 0)), VIEW_INTEGER | VIEW_SIGNED, "R16_SINT");
        assert_eq!(view_kind(&uav(10, 0, 0)), 0, "R16G16B16A16_FLOAT");
        assert_eq!(view_kind(&uav(58, 0, 0)), 0, "R16_SNORM");
        assert_eq!(view_kind(&uav(39, 0, 1)), 0, "raw");
        assert_eq!(view_kind(&uav(0, 16, 0)), 0, "structured");
        assert_eq!(view_stride(&uav(12, 0, 0)), Some(8));
    }

    #[test]
    fn a_slot_shows_on_what_can_stand_for_its_new_texture() {
        let texture = [3, 0, 0, 0, 512, 0, 256, 0x8_0001, 98, 1, 0, 0x105, 0, 0];
        let view = |resource: [u32; 14], format: u32, dimension: u32, address: u32| {
            let mut desc = [0u32; 16];
            (desc[0], desc[1], desc[10], desc[11]) = (format, dimension, address, 0xb);
            View::Placed(false, resource, desc)
        };
        let old = view(texture, 98, 4, 0x1000_0000);
        let mut twice = texture;
        (twice[4], twice[6], twice[7]) = (1024, 512, 0x9_0001);
        let mut square = texture;
        square[6] = 512;
        let mut buffer = texture;
        buffer[0] = 1;
        assert_eq!(kin(&old, &view(texture, 98, 4, 0x1000_0000)), Kin::Same);
        assert_eq!(kin(&old, &view(texture, 98, 4, 0x2000_0000)), Kin::Moved);
        assert_eq!(kin(&old, &view(twice, 98, 4, 0x2000_0000)), Kin::Sized);
        assert_eq!(kin(&old, &view(square, 98, 4, 0x2000_0000)), Kin::Other);
        assert_eq!(kin(&old, &view(twice, 83, 4, 0x2000_0000)), Kin::Other);
        assert_eq!(kin(&old, &view(texture, 98, 9, 0x2000_0000)), Kin::None);
        assert_eq!(kin(&old, &view(buffer, 98, 1, 0x2000_0000)), Kin::None);
        for (kin, kept) in [(Kin::Same, [true; 3]), (Kin::Moved, [false, true, true]), (Kin::Sized, [false, true, true]), (Kin::Other, [false, false, true]), (Kin::None, [false; 3])] {
            assert_eq!([0, 1, 2].map(|keep| kin.kept(keep)), kept, "{kin:?}");
        }
    }

    #[test]
    fn what_a_slot_showed_for_the_no_neutral_decision() {
        use noneutral::Before;
        let texture = [3, 0, 0, 0, 512, 0, 256, 0x8_0001, 98, 1, 0, 0x105, 0, 0];
        let view = |resource: [u32; 14], dimension: u32, address: u32| {
            let mut desc = [0u32; 16];
            (desc[0], desc[1], desc[10], desc[11]) = (98, dimension, address, 0xb);
            View::Placed(false, resource, desc)
        };
        let new = view(texture, 4, 0x2000_0000);
        let mut square = texture;
        square[6] = 512;
        let mut buffer = texture;
        buffer[0] = 1;
        assert_eq!(before_of(0, Some(&view(texture, 4, 0x1000_0000)), &new, true), Before::Nothing);
        assert_eq!(before_of(7, None, &new, false), Before::Nothing);
        assert_eq!(before_of(7, Some(&view(texture, 4, 0x2000_0000)), &new, true), Before::Same);
        assert_eq!(before_of(7, Some(&view(texture, 4, 0x1000_0000)), &new, true), Before::Other { kept: true });
        assert_eq!(before_of(7, Some(&view(square, 4, 0x1000_0000)), &new, false), Before::Other { kept: false });
        assert_eq!(before_of(7, Some(&view(texture, 9, 0x1000_0000)), &new, false), Before::Nothing);
        assert_eq!(before_of(7, Some(&view(buffer, 1, 0x1000_0000)), &new, false), Before::Nothing);
    }

    #[test]
    fn mode_3_keeps_as_2_and_hurries_new_textures() {
        let all = [Some(Kin::Same), Some(Kin::Moved), Some(Kin::Sized), Some(Kin::Other), Some(Kin::None), None];
        for kin in all {
            for keep in 0..=2 {
                for texture in [false, true] {
                    let m = meanwhile(keep, kin, texture);
                    assert_eq!(m.kept, kin.is_some_and(|k| k.kept(keep)), "{keep} {kin:?}");
                    assert!(!m.hurry, "{keep} {kin:?}: hurried below 3");
                }
            }
            assert_eq!(meanwhile(3, kin, true).kept, meanwhile(2, kin, true).kept, "{kin:?}");
            assert!(!meanwhile(3, kin, false).hurry, "{kin:?}");
        }
        for kin in [Some(Kin::Moved), Some(Kin::Sized), Some(Kin::Other), Some(Kin::None), None] {
            assert!(meanwhile(3, kin, true).hurry, "{kin:?}");
        }
        assert_eq!(meanwhile(3, Some(Kin::Same), true), Meanwhile { kept: true, hurry: false });
        assert_eq!(meanwhile(3, Some(Kin::None), true), Meanwhile { kept: false, hurry: true });
    }

    #[test]
    fn a_hurry_pass_waits_for_the_frames_pass_and_its_count() {
        assert!(hurry_due(1, true, 0, 4));
        assert!(hurry_due(9, true, 3, 4));
        assert!(!hurry_due(0, true, 0, 4), "nothing pending");
        assert!(!hurry_due(1, false, 0, 4), "the frame's pass takes them");
        assert!(!hurry_due(1, true, 4, 4), "the count reached");
        assert!(!hurry_due(1, true, 5, 4), "the count reached, noted");
        assert!(!hurry_due(1, true, 0, 0), "LEILA_HURRY_PASSES=0");
    }

    #[test]
    fn an_oversized_constant_buffer_view_leaves_the_device_alive() {
        let Some(host) = host() else {
            return;
        };
        let Some(heap) = HostHeap::new(false, 4) else {
            return;
        };
        let alive = || unsafe { host.device.GetDeviceRemovedReason() }.is_ok();
        let (buffer, _) = host.upload_buffer(1 << 20).expect("an upload buffer");
        let memory = vec![0u8; 2 << 20];
        let at = (memory.as_ptr() as u64).next_multiple_of(64 << 10);
        for size in [969_472u32, 896_256] {
            assert!(make(&View::Constant(at, size), heap.cpu(0)).is_some());
            assert!(alive(), "a view of {size} bytes");
        }
        heap.constant_at(1, &buffer, unsafe { buffer.GetGPUVirtualAddress() }, 969_472);
        assert!(alive(), "a view of the list's own memory");
        assert_eq!(constant_bytes(480), 512);
        assert_eq!(constant_bytes(64 << 10), 64 << 10);
        assert_eq!(constant_bytes(u32::MAX), 64 << 10);
    }

    #[test]
    fn null_3d_uav_is_accepted_by_the_device() {
        let Some(host) = host() else {
            return;
        };
        let Some(heap) = HostHeap::new(false, 4) else {
            return;
        };
        let view = View::Unordered(0, 0, Some([28, 8, 0, 0, 0, 0, 0, 0, 0, 0]));
        null_for(&view, heap.cpu(0));
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
    }

    #[test]
    fn a_structured_view_made_raw_passes_the_host_check() {
        let (first, count) = raw_window(32, 8, 100, 20).unwrap();
        assert_eq!((first, count), (48, 500));
        assert!(buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, first, count, 0, true, 4096, false));
        assert!(!buffer_view_ok(DXGI_FORMAT_UNKNOWN, first, count, 0, true, 4096, false));
        assert!(!buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, first, count, 0, true, 2000, false));
        assert!(raw_window(4, 0, 100, 20).is_none());
        assert!(!buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, 0, 0, 0, true, 4096, false));
        assert!(buffer_view_ok(DXGI_FORMAT_UNKNOWN, 1, 10, 12, false, 4096, false));
    }

    #[test]
    fn formats_without_buffer_support_fail_the_host_check() {
        let Some(host) = host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        for format in [DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_D32_FLOAT] {
            let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
                Format: format,
                ..Default::default()
            };
            unsafe {
                host.device.CheckFeatureSupport(
                    D3D12_FEATURE_FORMAT_SUPPORT,
                    (&raw mut support).cast(),
                    size_of_val(&support) as u32,
                )
            }
            .unwrap();
            assert_eq!(support.Support1.0 & D3D12_FORMAT_SUPPORT1_BUFFER.0, 0);
            assert!(
                !buffer_view_ok(format, 0, 16, 0, false, 4096, false),
                "format {} has no buffer support, but its view passed validation",
                format.0
            );
        }
    }

    #[test]
    fn a_srv_buffer_format_is_not_necessarily_a_uav_format() {
        let Some(host) = host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        let format = DXGI_FORMAT_R32G32B32_FLOAT;
        let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
            Format: format,
            ..Default::default()
        };
        unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_FORMAT_SUPPORT,
                (&raw mut support).cast(),
                size_of_val(&support) as u32,
            )
        }
        .unwrap();
        assert_ne!(support.Support1.0 & D3D12_FORMAT_SUPPORT1_BUFFER.0, 0);
        let uav = support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0;
        assert!(buffer_view_ok(format, 0, 16, 0, false, 4096, false));
        assert_eq!(buffer_view_ok(format, 0, 16, 0, false, 4096, true), uav);
    }

    #[test]
    fn supported_typed_buffer_views_stay_available() {
        let Some(_) = host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        for format in [DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT] {
            for uav in [false, true] {
                assert!(buffer_view_ok(format, 2, 16, 0, false, 4096, uav));
                assert!(!buffer_view_ok(format, 1020, 16, 0, false, 4096, uav));
                assert!(!buffer_view_ok(format, 0, 0, 0, false, 4096, uav));
            }
        }
    }

    #[test]
    fn raw_twins_show_the_views_bytes() {
        let (u16s, u32s, none) = (DXGI_FORMAT(57), DXGI_FORMAT(42), DXGI_FORMAT_UNKNOWN);
        assert_eq!(twin_window(u32s, 4, 10, 0, false, 4096), Some((4, 10, 0)));
        assert_eq!(twin_window(u16s, 8, 7, 0, false, 4096), Some((4, 4, 0)));
        assert_eq!(twin_window(u16s, 8, 7, 0, false, 30), Some((4, 3, 0)));
        assert_eq!(twin_window(none, 2, 3, 24, false, 4096), Some((12, 18, 0)));
        assert_eq!(twin_window(DXGI_FORMAT_R32_TYPELESS, 8, 5, 0, true, 4096), Some((8, 5, 0)));
        assert_eq!(twin_window(none, 1, 3, 24, false, 4096), Some((4, 20, 8)));
        assert_eq!(twin_window(u32s, 1, 10, 0, false, 4096), Some((0, 11, 4)));
        assert_eq!(twin_window(u32s, 1, 10, 0, false, 4), None);
    }

    #[test]
    fn constant_buffer_raw_twins_respect_alignment_and_bounds() {
        let base = 0x1_0000_0000u64;
        assert!(constant_descs(base, 4096, base + 8, 64).is_none());
        assert!(constant_descs(base, 4096, base + 4096, 64).is_none());
        assert!(constant_descs(base, 4096, base - 16, 64).is_none());
        let (cbv, raw) = constant_descs(base, 4096, base + 16, 64).unwrap();
        assert_eq!((cbv.BufferLocation, cbv.SizeInBytes), (0, 0));
        let buf = unsafe { raw.unwrap().Anonymous.Buffer };
        assert_eq!((buf.FirstElement, buf.NumElements, buf.Flags), (4, 64, D3D12_BUFFER_SRV_FLAG_RAW));
        let (cbv, raw) = constant_descs(base, 0x1_0000_1000, base + 256, 300).unwrap();
        assert_eq!((cbv.BufferLocation, cbv.SizeInBytes), (base + 256, 512));
        let buf = unsafe { raw.unwrap().Anonymous.Buffer };
        assert_eq!((buf.FirstElement, buf.NumElements), (64, 128));
        let (cbv, raw) = constant_descs(base, 320, base + 256, 64).unwrap();
        assert_eq!((cbv.BufferLocation, cbv.SizeInBytes), (0, 0));
        let buf = unsafe { raw.unwrap().Anonymous.Buffer };
        assert_eq!((buf.FirstElement, buf.NumElements), (64, 16));
        let (cbv, raw) = constant_descs(base, 4096, base, 0).unwrap();
        assert_eq!((cbv.BufferLocation, cbv.SizeInBytes), (0, 0));
        assert!(raw.is_none());
    }

    #[test]
    fn views_are_made_beside_the_heap_and_copied_in() {
        let Some(host) = host() else {
            eprintln!("no D3D12 host; skipped");
            return;
        };

        let Some(heap) = HostHeap::new(false, 4) else {
            eprintln!("no descriptor heap; skipped");
            return;
        };

        let copy_enabled =
            std::env::var_os("LEILA_VIEW_COPY")
                .is_none_or(|v| v != "0");

        if copy_enabled {
            let (Some(a), Some(b)) =
                (staged(false, 0), staged(false, 1))
            else {
                eprintln!("no staging descriptors; skipped");
                return;
            };

            assert_ne!(a.ptr, b.ptr);

            let other = std::thread::spawn(|| {
                staged(false, 0).map(|h| h.ptr)
            })
            .join()
            .unwrap()
            .expect("another thread's staging slot");

            assert_ne!(a.ptr, other);
        } else {
            assert!(staged(false, 0).is_none());
        }

        const CS: &str = r#"
#define RS "DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE)), UAV(u0)"

ByteAddressBuffer source : register(t0);
RWByteAddressBuffer output : register(u0);

[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main() {
    uint size;
    source.GetDimensions(size);

    uint last = size >= 4 ? size - 4 : 0;

    output.Store(0, source.Load(0));
    output.Store(4, source.Load(last));
    output.Store(8, source.Load(size));
    output.Store(12, size);
}
"#;

        let code = crate::host::compile(
            CS,
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
        )
        .expect("descriptor test shader");

        let root: ID3D12RootSignature = unsafe {
            host.device.CreateRootSignature(0, &code)
        }
        .expect("descriptor test root signature");

        let pso: ID3D12PipelineState = unsafe {
            host.device.CreateComputePipelineState(
                &D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                }
            )
        }
        .expect("descriptor test pipeline");

        let (buffer, source_ptr) = host
            .shared_buffer(1 << 16)
            .expect("source buffer");

        let (output, output_ptr) = host
            .shared_buffer(256)
            .expect("output buffer");

        let index = heap.dynamic(1).expect("dynamic slot");

        unsafe {
            for i in 0..16384usize {
                source_ptr
                    .cast::<u32>()
                    .add(i)
                    .write_volatile(0xA500_0000u32 | i as u32);
            }
        }

        let read_descriptor = || -> [u32; 4] {
            let list = host.new_list().expect("descriptor test list");

            unsafe {
                for i in 0..4 {
                    output_ptr
                        .cast::<u32>()
                        .add(i)
                        .write_volatile(0xDEAD_BEEF);
                }

                list.list.SetDescriptorHeaps(
                    &[Some(heap.heap.clone())]
                );

                list.list.SetComputeRootSignature(&root);
                list.list.SetPipelineState(&pso);

                list.list.SetComputeRootDescriptorTable(
                    0,
                    heap.gpu_handle(index),
                );

                list.list.SetComputeRootUnorderedAccessView(
                    1,
                    output.GetGPUVirtualAddress(),
                );

                list.list.Dispatch(1, 1, 1);
            }

            list.close();
            host.execute(&[&list]);

            unsafe {
                std::array::from_fn(|i| {
                    output_ptr
                        .cast::<u32>()
                        .add(i)
                        .read_volatile()
                })
            }
        };

        heap.raw_at(index, &buffer, 64, 1024);

        let first = read_descriptor();

        assert_eq!(
            first,
            [0xA500_0010, 0xA500_010F, 0, 1024],
            "initial view must preserve address, size and bounds"
        );

        heap.raw_at(index, &buffer, 128, 512);

        let second = read_descriptor();

        assert_eq!(
            second,
            [0xA500_0020, 0xA500_009F, 0, 512],
            "rewritten view must not retain its old address or size"
        );

        heap.null_raw_at(index);

        let null = read_descriptor();

        assert_eq!(
            &null[..3],
            &[0, 0, 0],
            "null descriptor must read zeros"
        );

        assert!(unsafe {
            host.device.GetDeviceRemovedReason()
        }.is_ok());
    }

    #[test]
    fn a_raw_view_is_moved_only_where_its_descriptor_says_where_it_is() {
        let (Some(host), Some(at)) = (host(), staged(false, 1)) else {
            return;
        };
        let (buffer, _) = host.shared_buffer(1 << 16).unwrap();
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 8,
                    NumElements: 100,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        let start = unsafe {
            host.device.CreateShaderResourceView(&buffer, Some(&desc), at);
            buffer.GetGPUVirtualAddress() + 32
        };
        let words = || {
            let mut bytes = [0u8; 32];
            assert!(crate::host::read_into(at.ptr as *const u8, &mut bytes));
            bytes
        };
        let before = words();
        assert!(!move_raw(at, start + 16, 400, 8), "another address");
        assert!(!move_raw(at, start, 404, 8), "another size");
        assert!(!move_raw(at, start, 400, 400), "nothing left");
        assert_eq!(words(), before);
        if move_raw(at, start, 400, 8) {
            let moved = words();
            assert_eq!(moved[..8], (start + 8).to_le_bytes());
            assert_eq!(moved[8..12], 392u32.to_le_bytes());
            assert_eq!(moved[12..], before[12..]);
        } else {
            assert_eq!(words(), before);
        }
    }

    #[test]
    fn a_list_views_twin_slot_may_be_moved() {
        let Some(views) = ListViews::new() else {
            return;
        };
        assert!(beside(views.slot(1)), "a twin of the list's views");
        assert!(beside(views.slot(ListViews::SLOTS - 1)), "its last slot");
        let past = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: views.slot(ListViews::SLOTS - 1).ptr + views.step };
        assert!(!beside(past), "past its slots");
        assert!(!beside(D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0 }), "no slot");
        if let Some(staged) = staged(false, 1) {
            assert!(beside(staged), "the staged twin slot, as before");
        }
    }

    #[test]
    fn a_list_views_unaligned_twin_is_moved() {
        let (Some(host), Some(views)) = (host(), ListViews::new()) else {
            return;
        };
        let (buffer, _) = host.shared_buffer(1 << 16).unwrap();
        let twin = views.slot(1);
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV { FirstElement: 8, NumElements: 100, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW },
            },
        };
        let start = unsafe {
            host.device.CreateShaderResourceView(&buffer, Some(&desc), twin);
            buffer.GetGPUVirtualAddress() + 32
        };
        let mut before = [0u8; 16];
        assert!(crate::host::read_into(twin.ptr as *const u8, &mut before));
        let known = before[..8] == start.to_le_bytes() && before[8..12] == 400u32.to_le_bytes();
        assert_eq!(beside(twin) && move_raw(twin, start, 400, 8), known, "moved where the descriptor is known");
        if known {
            let mut after = [0u8; 16];
            assert!(crate::host::read_into(twin.ptr as *const u8, &mut after));
            assert_eq!(after[..8], (start + 8).to_le_bytes());
            assert_eq!(after[8..12], 392u32.to_le_bytes());
        }
    }

    #[test]
    fn views_off_their_elements_get_a_copy_of_their_bytes() {
        let Some(host) = host() else {
            return;
        };
        const WINDOW: u64 = 4 << 20;
        let memory = vec![0u64; (2 * WINDOW / 8) as usize];
        let start = (memory.as_ptr() as u64).next_multiple_of(WINDOW);
        let cpu: ID3D12DescriptorHeap = unsafe {
            host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                ..Default::default()
            })
        }
        .unwrap();
        let at = unsafe { cpu.GetCPUDescriptorHandleForHeapStart() };
        let view = |address: u64, raw: bool| {
            let resource: [u32; 14] = [1, 0, 0, 0, 4 * 456, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
            let mut desc = [0u32; 16];
            let words = if raw {
                [39, 1, 5768, 0, 0, 0, 32, 0, 1, 0]
            } else {
                [0, 1, 5768, 0, 0, 0, 4, 456, 0, 0]
            };
            desc[..10].copy_from_slice(&words);
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            View::Placed(false, resource, desc)
        };
        let width = |v: &View| {
            let made = make(v, at).expect("a view").expect("a buffer");
            unsafe { made.GetDesc() }.Width
        };
        for (off, raw, len) in [(8, true, 128u64), (8, false, 4 * 456)] {
            let v = view(start + off, raw);
            assert_eq!(width(&v), crate::shadow::exact_alloc_size(len));
            let (copy, address, bytes) = buffer_copy(&v).unwrap();
            assert_eq!((address, bytes), (start + off, len));
            if raw || !leila_shader::emit::view_start_remainder() {
                assert_eq!(copy.span(), (start + off, len));
            }
        }
        for (off, raw) in [(16, true), (32, false)] {
            let v = view(start + off, raw);
            let (copy, ..) = buffer_copy(&v).unwrap();
            assert_ne!(copy.span().0, start + off, "its buffer's copy");
            assert_eq!(width(&v), unsafe { copy.buffer.GetDesc() }.Width);
        }
    }

    #[test]
    fn views_off_their_elements_are_told() {
        assert!(off_elements(8, 0, true, 4));
        assert!(!off_elements(0, 0, true, 4));
        assert!(!off_elements(48, 0, true, 4));
        assert!(!off_elements(456, 456, false, 0));
        assert!(!off_elements(32, 456, false, 0));
        assert!(off_elements(100, 456, false, 0));
        assert!(off_elements(23_702_896, 0, false, 12));
        assert!(!off_elements(48, 0, false, 12));
        assert!(!off_elements(12, 0, false, 4));
        assert!(off_elements(12, 0, false, 8));
    }

    #[test]
    fn buffer_descriptor_and_refresh_use_the_same_copy() {
        let Some(host) = host() else {
            return;
        };
        const WINDOW: u64 = 4 << 20;
        let memory = vec![0u64; (2 * WINDOW / 8) as usize];
        let start = (memory.as_ptr() as u64).next_multiple_of(WINDOW);
        let cpu: ID3D12DescriptorHeap = unsafe {
            host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                ..Default::default()
            })
        }
        .unwrap();
        let at = unsafe { cpu.GetCPUDescriptorHandleForHeapStart() };
        let view = |address: u64, raw: bool| {
            let resource: [u32; 14] = [1, 0, 0, 0, 4 * 456, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
            let mut desc = [0u32; 16];
            let words = if raw {
                [39, 1, 5768, 0, 0, 0, 32, 0, 1, 0]
            } else {
                [0, 1, 5768, 0, 0, 0, 4, 456, 0, 0]
            };
            desc[..10].copy_from_slice(&words);
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            View::Placed(false, resource, desc)
        };
        let width = |v: &View| {
            let mut bias = 0;
            let made = make_twinned(v, at, None, Some(&mut bias)).expect("a view").expect("a buffer");
            unsafe { made.GetDesc() }.Width
        };
        for (off, raw, len) in [(8, true, 128u64), (8, false, 4 * 456)] {
            let v = view(start + off, raw);
            let (copy, address, bytes) = buffer_copy(&v).unwrap();
            assert_eq!((address, bytes), (start + off, len));
            assert_eq!(width(&v), copy.width());
            if raw || !leila_shader::emit::view_start_remainder() {
                assert_eq!(width(&v), crate::shadow::exact_alloc_size(len));
                assert_eq!(copy.span(), (start + off, len));
            } else {
                assert_eq!(copy.offset(address), off);
                assert_ne!(copy.span().0, address, "structured view stays on the buffer");
            }
        }
        for (off, raw) in [(16, true), (32, false)] {
            let v = view(start + off, raw);
            let (copy, ..) = buffer_copy(&v).unwrap();
            assert_ne!(copy.span().0, start + off, "its buffer's copy");
            assert_eq!(width(&v), unsafe { copy.buffer.GetDesc() }.Width);
        }
        let unordered = {
            let resource: [u32; 14] = [1, 0, 0, 0, 4 * 456, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
            let mut desc = [0u32; 16];
            desc[..10].copy_from_slice(&[0, 1, 0, 0, 4, 456, 0, 0, 0, 0]);
            let address = start + 8;
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            View::Placed(true, resource, desc)
        };
        let (copy, address, _) = buffer_copy(&unordered).unwrap();
        assert_eq!(address, start + 8);
        assert_eq!(width(&unordered), copy.width());

        crate::shadow::with_read_only_parent(host, start, WINDOW, || {
            let parent = crate::shadow::find(start + 8, 4 * 456).unwrap();
            assert!(!unsafe { parent.buffer.GetDesc() }.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
            let (copy, address, bytes) = buffer_copy(&unordered).unwrap();
            assert_eq!((address, bytes), (start + 8, 4 * 456));
            assert_eq!(copy.span(), (address, bytes), "the refresh must use the exact writable copy");
            assert!(!std::sync::Arc::ptr_eq(&copy, &parent));
            assert_eq!(width(&unordered), copy.width());
        });
    }

    #[test]
    fn a_streamed_out_slot_whose_memory_came_back_goes_first() {
        let mut q = TextureQueue::default();
        for i in 0..8u32 {
            q.written(10 + i, u64::from(i) + 1, 0, false);
        }
        q.changed_soon(3, 9, 9);
        q.changed(4, 9, 9);
        let order: Vec<u32> = q.due(9, 100).into_iter().map(|d| d.0).collect();
        assert_eq!(order[0], 3);
        assert_eq!(order.len(), 10);
        assert_eq!(q.due(9, 1)[0].0, 3);
        q.changed(3, 10, 10);
        q.written(20, 11, 0, false);
        assert_eq!(q.due(11, 100)[0].0, 20);
    }

    #[test]
    fn the_texture_queue_serves_the_newest_writes_first() {
        let mut q = TextureQueue::default();
        for i in 0..8u32 {
            q.written(10 + i, u64::from(i) + 1, 0, false);
        }
        q.written(5, 9, 0, false);
        let order: Vec<u32> = q.due(9, 100).into_iter().map(|d| d.0).collect();
        assert_eq!(order, [5, 10, 17, 11, 16, 12, 15, 13, 14]);
        assert_eq!(q.due(9, 2).len(), 2);
        assert_eq!(q.census(9), [9, 9, 0, 0, 8, 0, 9, 0, 0]);
        let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
        let w17 = write(&q, 17);
        let mut frame = 9;
        for wait in [1, 2, 4, 4] {
            q.later(17, w17, frame, 4);
            assert!(!q.due(frame + wait - 1, 100).iter().any(|d| d.0 == 17));
            frame += wait;
            assert_eq!(q.due(frame, 100)[0].0, 17);
        }
        assert_eq!(q.census(9)[2], 1);
        for at in [0, 9, frame, u64::MAX] {
            assert_eq!(q.due_and_census(at).1, q.census(at));
        }
        q.done(17, w17);
        assert!(!q.due(u64::MAX, 100).iter().any(|d| d.0 == 17));
        let w16 = write(&q, 16);
        q.partly(16, w16, 12, 4096);
        assert_eq!(q.mapped(16), 4096);
        assert_eq!(q.due(12, 100)[0].0, 16);
        q.written(16, 13, 0, false);
        q.done(16, w16);
        q.later(16, w16, 13, 4);
        assert_eq!(q.mapped(16), 0);
        assert_eq!(q.due(13, 100)[0].0, 16);
        let w15 = write(&q, 15);
        q.partly(15, w15, 20, 8192);
        q.written(15, 14, 0, true);
        assert_eq!(q.mapped(15), 8192);
        q.written(99, 14, 0, true);
        assert!(q.due(14, 100).iter().any(|d| d.0 == 99));
        q.written(98, 14, 16, false);
        assert!(!q.due(15, 100).iter().any(|d| d.0 == 98));
        assert!(q.due(16, 100).iter().any(|d| d.0 == 98));
    }

    #[test]
    fn slots_waiting_for_a_look_again_are_not_waiting_for_their_memory() {
        let mut q = TextureQueue::default();
        q.written(1, 1, 0, false);
        q.written(2, 5, 0, false);
        let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
        let (w1, w2) = (write(&q, 1), write(&q, 2));
        q.recheck(1, w1, 14, (0x1_0000, 4096), 7, 0, 10);
        q.later(2, w2, 10, 4);
        let c = q.census(20);
        assert_eq!((c[2], c[5]), (1, 1));
        assert_eq!(c[4], 15, "the oldest is slot 2's write, not slot 1's");
        assert_eq!((c[6], c[7]), (0, 1), "slot 2 waits on the title, slot 1 on nothing");
        for at in [0, 12, 20] {
            assert_eq!(q.due_and_census(at).1, q.census(at));
        }
    }

    #[test]
    fn slots_held_for_lack_of_room_come_back_when_there_is_room() {
        let mut q = TextureQueue::default();
        for i in 0..4u32 {
            q.written(20 + i, 1, 0, false);
        }
        let due = q.due(1, 100);
        assert_eq!(due.len(), 4);
        for &(index, write) in due.iter().filter(|d| d.0 < 22) {
            q.hold(index, write, 101);
        }
        let now: Vec<u32> = q.due(2, 100).into_iter().map(|d| d.0).collect();
        assert!(!now.contains(&20) && !now.contains(&21));
        assert!(now.contains(&22) && now.contains(&23));
        assert_eq!(q.census(2)[2], 0, "held slots do not wait for their memory");
        assert_eq!(q.due(101, 100), due);
        q.written(21, 3, 0, false);
        assert!(q.due(3, 100).iter().any(|d| d.0 == 21));
        assert_eq!(q.room(5), 1);
        assert!(q.due(5, 100).iter().any(|d| d.0 == 20));
        assert_eq!(q.room(6), 0);
    }

    #[test]
    fn the_census_tells_layer_late_from_title_late_and_counts_held_slots() {
        for indexed in [false, true] {
            let mut q = TextureQueue::with_marks_and_index(std::sync::Arc::new(QueueMarks::new(64)), indexed);
            for i in 1..=6u32 {
                q.written(i, 1, 0, false);
            }
            let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
            let [w2, w3, w4, w5, w6] = [2, 3, 4, 5, 6].map(|i| write(&q, i));
            q.later(2, w2, 1, 4);
            q.recheck(3, w3, 14, (0x1_0000, 4096), 7, 0, 1);
            q.hold(4, w4, 101);
            q.hold(5, w5, 101);
            q.written(5, 2, 0, false);
            q.hold(6, w6, 30);
            let c = q.census(50);
            assert_eq!(c[6..], [3, 1, 1], "only slot 4 is held now, indexed {indexed}");
            assert_eq!(c[1], 5, "slots 5 and 6 are due again, indexed {indexed}");
            assert_eq!(q.due_and_census(50).1, c, "indexed {indexed}");
            let off = q.census_for(50, false);
            assert_eq!(off[..6], c[..6], "indexed {indexed}");
            assert_eq!(off[6..], [0; 3], "indexed {indexed}");
        }
    }

    #[test]
    fn small_neighbours_stay() {
        let mut spans = Spans::default();
        assert_eq!(spans.rule, Rule::Start);
        let at = 0xc_042b_e000u64;
        let table = |from: u64| (at + from, at + from + 0x100);
        let (a, b, c) = (table(0), table(0x100), table(0xa00));
        assert!(spans.note(76_523, a.0, a.1, true).is_empty());
        assert!(spans.note(97_420, b.0, b.1, true).is_empty());
        assert!(spans.note(127_320, c.0, c.1, true).is_empty());
        assert!(spans.note(76_523, a.0, a.1, true).is_empty());
        assert_eq!(spans.slots_at(a.0), vec![76_523]);
        assert_eq!(spans.slots_at(b.0), vec![97_420]);
        assert_eq!(spans.note(5, a.0 + 0x80, a.0 + 0x180, true), vec![76_523, 97_420]);
        assert_eq!(spans.slots_at(c.0), vec![127_320]);
        assert_eq!(spans.note(6, c.0, c.0 + 0x400, true), vec![127_320]);
        let big = 0xb_86bf_8000u64;
        assert!(spans.note(7, big, big + 0x2c000, true).is_empty());
        assert_eq!(spans.note(8, big + 0x800, big + 0x800 + 0x2c000, true), vec![7]);
        assert!(spans.note(9, big + 0x2800, big + 0x2800 + 0x2c000, true).is_empty());
    }

    #[test]
    fn views_of_no_memory_take_no_place() {
        let mut spans = Spans::default();
        assert!(spans.note(11_680, 0, 0x1000, true).is_empty());
        assert!(spans.note(11_681, 0, 0x4000, true).is_empty());
        assert!(spans.note(11_682, 0, 0xc0_0000, true).is_empty());
        assert!(spans.slots_at(0).is_empty());
        let at = 0xc_042b_e000u64;
        assert!(spans.note(3, at, at + 0x100, true).is_empty());
        assert!(spans.note(3, 0, 0x100, true).is_empty());
        assert!(spans.slots_at(at).is_empty());
    }

    #[test]
    fn packed_neighbours_stay() {
        let mut spans = Spans::default();
        assert_eq!(spans.rule, Rule::Start);
        let at = 0xb_86bf_8000u64;
        let (a, b, c) = (at, at + 0x2000, at + 0x6000);
        assert!(spans.note(105_998, a, a + 0x2c000, true).is_empty());
        assert!(spans.note(106_004, b, b + 0x2c000, true).is_empty());
        assert!(spans.note(108_521, c, c + 0x2c000, true).is_empty());
        assert!(spans.note(7, a, a + 0x2c000, true).is_empty());
        assert!(spans.note(106_004, b, b + 0x2c000, true).is_empty());
        let mut all = spans.slots_in(0, u64::MAX);
        all.sort_unstable();
        assert_eq!(all, [7, 105_998, 106_004, 108_521]);
        assert!(spans.note(9, b, b + 0x2c000, false).is_empty());
        assert_eq!(spans.by_slot.get(&9), Some(&b));
    }

    #[test]
    fn a_texture_written_at_the_start_of_another_replaces_it() {
        let mut spans = Spans::default();
        let at = 0x7_0000_0000u64;
        assert!(spans.note(1, at, at + 0x2c000, true).is_empty());
        assert!(spans.note(2, at + 0x2000, at + 0x2e000, true).is_empty());
        assert_eq!(spans.note(3, at, at + 0xb000, true), [1]);
        assert_eq!(spans.note(4, at + 0x800, at + 0x1800, true), [3]);
        assert_eq!(spans.note(5, at + 0x1800, at + 0x4800, true), [2]);
        let mut left = spans.slots_in(0, u64::MAX);
        left.sort_unstable();
        assert_eq!(left, [4, 5]);
        assert!(spans.note(6, at + 0x2800, at + 0x3800, true).is_empty());
        assert!(spans.note(8, at + 0x900, at + 0x2900, false).is_empty());
        assert_eq!(spans.by_slot.get(&8), None);
        assert_eq!(spans.by_slot.len(), 3);
    }

    #[test]
    fn a_slot_rewritten_moves_to_its_new_span() {
        let mut spans = Spans::default();
        assert!(spans.note(1, 0x10000, 0x3c000, true).is_empty());
        assert!(spans.note(2, 0x12000, 0x3e000, true).is_empty());
        assert!(spans.note(1, 0x10000, 0x3c000, true).is_empty());
        assert_eq!(spans.slots_in(0x10000, 0x10001), [1]);
        assert!(spans.note(1, 0x90000, 0x91000, true).is_empty());
        assert_eq!(spans.slots_in(0x10000, 0x10001), [] as [u32; 0]);
        assert_eq!(spans.slots_in(0x12000, 0x12001), [2]);
        assert_eq!(spans.slots_in(0x90000, 0x90001), [1]);
        spans.forget(1);
        spans.forget(2);
        assert!(spans.by_start.is_empty() && spans.by_slot.is_empty());
    }

    #[test]
    fn memory_changed_under_packed_neighbours_names_the_ones_there() {
        let mut spans = Spans::default();
        let at = 0x7_0000_0000u64;
        assert!(spans.note(1, at, at + 0x2c000, true).is_empty());
        assert!(spans.note(2, at + 0x2000, at + 0x2e000, true).is_empty());
        assert!(spans.note(3, at + 0x6000, at + 0x32000, true).is_empty());
        assert_eq!(spans.slots_in(at + 0x1000, at + 0x2000), [1]);
        assert_eq!(spans.slots_in(at + 0x3000, at + 0x4000), [2]);
        assert_eq!(spans.slots_in(at + 0x20000, at + 0x21000), [3]);
        assert_eq!(spans.slots_in(at, at + 0x8000), [1, 2, 3]);
        assert_eq!(spans.slots_in(at + 0x32000, at + 0x33000), [] as [u32; 0]);
    }

    #[test]
    fn a_write_at_the_start_of_a_packed_texture_names_it_alone() {
        let mut spans = Spans::default();
        let at = 0x7_0000_0000u64;
        assert!(spans.note(1, at, at + 0x2c000, true).is_empty());
        assert!(spans.note(2, at + 0x2000, at + 0x2e000, true).is_empty());
        assert!(spans.note(3, at + 0x6000, at + 0x32000, true).is_empty());
        assert_eq!(spans.slots_in(at + 0x2000, at + 0x6000), [1, 2]);
        assert_eq!(spans.slots_holding(at + 0x2000, at + 0x6000), [2]);
        assert_eq!(spans.slots_holding(at + 0x1000, at + 0x3000), [1, 2]);
        assert_eq!(spans.slots_holding(at, at + 0x10000), [1, 2, 3]);
        assert_eq!(spans.slots_holding(at + 0x20000, at + 0x21000), [3]);
        assert_eq!(spans.slots_holding(at + 0x32000, at + 0x33000), [] as [u32; 0]);
        assert_eq!(spans.slots_holding(at + 0x2000, at + 0x2000), [] as [u32; 0]);
    }

    #[test]
    fn a_page_write_makes_an_uploaded_texture_slot_due_when_asked() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return;
        };
        let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
        let at = 0x7fed_0000_0000u64;
        let mut desc = [0u32; 16];
        (desc[10], desc[11]) = (at as u32, (at >> 32) as u32);
        let view = View::Placed(false, [3, 0, 0, 0, 64, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0], desc);
        assert!(heap.note_buffer(1, Some(&view), false).is_empty());
        let written = [(at, at + 0x1000)];
        assert_eq!(heap.slots_written_under(&written, 50, true), [1, 0, 0]);
        let (queued, write) = heap.texture_slots_due(u64::MAX, 8).0[0];
        assert_eq!(queued, 1);
        heap.texture_slot_done(1, write, None);
        assert_eq!(slots(u64::MAX), []);
        assert_eq!(heap.slots_written_under(&[(at + 0x10_0000, at + 0x10_1000)], 60, true), [0, 0, 0]);
        assert_eq!(heap.slots_written_under(&written, 60, false), [1, 1, 0]);
        assert_eq!(slots(u64::MAX), []);
        assert_eq!(heap.slots_written_under(&written, 60, true), [1, 1, 1]);
        assert_eq!(slots(61), []);
        assert_eq!(slots(62), [1]);
    }

    #[test]
    fn a_speculative_recheck_is_claimed_once_and_old_snapshots_cannot_stage() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return;
        };
        let (at, len, print) = (0x7fed_1200_0000, 0x1_0000, 9);
        heap.queue(super::super::queue_site::WRITE).written(1, 1, 2, false);
        let (_, write) = heap.texture_slots_due(2, 8).0[0];
        heap.texture_slot_recheck(1, write, 2, (at, len), print, 0, 1);
        let expected = (at, len, print, 0, 1);
        let claim = heap.claim_texture_recheck(1, write, 2, expected).unwrap();
        assert!(heap.claim_texture_recheck(1, write, 2, expected).is_none());
        drop(claim);
        let claim = heap.claim_texture_recheck(1, write, 2, expected).unwrap();
        heap.texture_slot_recheck(1, write, 3, (at, len), print + 1, 0, 2);
        drop(claim);
        assert!(heap.claim_texture_recheck(1, write, 3, expected).is_none());
        let next = (at, len, print + 1, 0, 2);
        assert!(heap.claim_texture_recheck(1, write, 2, next).is_none());
        assert!(heap.claim_texture_recheck(1, write, 3, next).is_some());
        heap.queue(super::super::queue_site::MADE_DUE).changed(1, 3, 4);
        assert!(heap.claim_texture_recheck(1, write, 4, next).is_none());
    }

    #[test]
    fn never_stale_leaves_overlapping_views_out() {
        let mut spans = Spans { rule: Rule::Never, ..Default::default() };
        assert!(spans.note(1, 0x1000, 0x3000, true).is_empty());
        assert!(spans.note(2, 0x2000, 0x4000, true).is_empty());
        assert!(spans.note(3, 0x1000, 0x2000, true).is_empty());
        assert_eq!(spans.slots_in(0, u64::MAX), [1]);
    }

    #[test]
    fn a_newer_view_of_other_memory_makes_the_older_stale() {
        let mut spans = Spans { rule: Rule::Overlap, ..Default::default() };
        assert!(spans.note(1, 0x1000, 0x3000, true).is_empty());
        assert!(spans.note(2, 0x1000, 0x3000, true).is_empty());
        assert!(spans.note(3, 0x3000, 0x4000, true).is_empty());
        assert!(spans.note(4, 0x8000, 0x9000, true).is_empty());
        assert!(spans.note(2, 0x1000, 0x3000, true).is_empty());
        assert_eq!(spans.slots_in(0x2000, 0x3800), [1, 2, 3]);
        assert_eq!(spans.slots_in(0x4000, 0x8000), [] as [u32; 0]);
        assert!(spans.note(9, 0x2000, 0x3800, false).is_empty());
        assert_eq!(spans.slots_in(0x2000, 0x3800), [1, 2, 3]);
        let mut stale = spans.note(5, 0x2000, 0x4000, true);
        stale.sort_unstable();
        assert_eq!(stale, [1, 2, 3]);
        assert_eq!(spans.slots_in(0, u64::MAX), [5, 4]);
        assert_eq!(spans.note(6, 0x2800, 0x3000, true), [5]);
        assert_eq!(spans.note(7, 0x2800, 0x2c00, true), [6]);
        assert!(spans.note(7, 0x8000, 0x9000, true).is_empty());
        assert_eq!(spans.slots_in(0x2800, 0x2c00), [] as [u32; 0]);
        assert_eq!(spans.slots_in(0x8000, 0x8001), [4, 7]);
        spans.forget(4);
        spans.forget(7);
        assert!(spans.by_start.is_empty() && spans.by_slot.is_empty());
    }

    #[test]
    fn remap_history_delivers_extended_ranges_and_detects_eviction() {
        let mut history = RemapQueue::new();
        assert!(!history.record(10, 20, 2));
        assert!(!history.record(20, 30, 2));
        let captured = history.latest;
        assert_eq!(history.snapshot(0), Some(vec![(10, 30)]));
        assert!(!history.record(30, 40, 2));
        assert_eq!(history.snapshot(captured), Some(vec![(30, 40)]));
        assert!(history.record(60, 70, 2));
        assert_eq!(history.snapshot(0), None);
        assert_eq!(history.snapshot(captured), Some(vec![(30, 40), (60, 70)]));
        assert_eq!(history.snapshot(history.latest), Some(Vec::new()));
        assert_eq!(history.ranges.len(), 2);
    }

    #[test]
    fn claim_texture_rechecks_batches_valid_busy_and_stale_slots() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return;
        };
        for slot in [1u32, 2, 3, 4] {
            heap.queue_texture(slot, true, false, 1);
        }
        let handed = heap.texture_slots_due(u64::MAX, 8).0;
        let write_of = |slot: u32| handed.iter().find(|d| d.0 == slot).unwrap().1;
        let w1 = write_of(1);
        let w2 = write_of(2);
        let w3 = write_of(3);
        let w4 = write_of(4);
        let e1 = (0x1000, 64, 11, 0, 1);
        let e2 = (0x2000, 64, 22, 0, 1);
        let e3 = (0x3000, 64, 33, 0, 1);
        let e4 = (0x4000, 64, 44, 0, 1);
        heap.texture_slot_recheck(1, w1, 2, (e1.0, e1.1), e1.2, e1.3, e1.4);
        heap.texture_slot_recheck(2, w2, 2, (e2.0, e2.1), e2.2, e2.3, e2.4);
        heap.texture_slot_recheck(3, w3, 5, (e3.0, e3.1), e3.2, e3.3, e3.4);
        heap.texture_slot_recheck(4, w4, 2, (e4.0, e4.1), e4.2, e4.3, e4.4);

        let held2 = heap.claim_texture_recheck(2, w2, 2, e2).expect("slot 2 busy");
        let claims = heap.claim_texture_rechecks(
            &[
                (1, w1, e1),
                (2, w2, e2),
                (3, w3, e3),
                (4, w4 + 1, e4),
            ],
            2,
        );
        assert!(claims[0].is_some());
        assert!(claims[1].is_none());
        assert!(claims[2].is_none());
        assert!(claims[3].is_none());

        assert!(heap.claim_texture_recheck(3, w3, 5, e3).is_some());
        assert!(heap.claim_texture_recheck(4, w4, 2, e4).is_some());
        assert!(heap.claim_texture_recheck(1, w1, 2, e1).is_none());
        drop(claims);
        drop(held2);
        assert!(heap.claim_texture_recheck(1, w1, 2, e1).is_some());
        assert!(heap.claim_texture_recheck(2, w2, 2, e2).is_some());
    }

    #[test]
    fn remap_history_compacts_unpublished_bursts_without_evicting() {
        let mut history = RemapQueue::new();
        assert!(!history.record(20, 30, 4));
        assert!(!history.record(10, 20, 4));
        assert!(!history.record(15, 25, 4));
        assert_eq!(history.ranges.len(), 1);
        let first_snap = history.latest;
        assert_eq!(history.snapshot(0), Some(vec![(10, 30)]));

        for _ in 0..20 {
            assert!(!history.record(100, 200, 4));
            assert!(!history.record(300, 400, 4));
            assert!(!history.record(150, 250, 4));
        }
        assert_eq!(history.evicted, 0, "compacting unpublished tail must not evict");
        let mut from_zero = history.snapshot(0).expect("must not evict");
        join(&mut from_zero);
        assert_eq!(from_zero, vec![(10, 30), (100, 250), (300, 400)]);
        let mut from_snap = history.snapshot(first_snap).expect("must not evict");
        join(&mut from_snap);
        assert_eq!(from_snap, vec![(100, 250), (300, 400)]);

        let mut small = RemapQueue::new();
        assert!(!small.record(10, 20, 2));
        assert!(!small.record(30, 40, 2));
        assert!(small.record(50, 60, 2));
        assert_eq!(small.snapshot(0), None);
        assert_eq!(small.ranges.len(), 2);
    }

    #[test]
    fn refresh_remapped_advances_cursor_when_no_slots_match() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return;
        };
        let at = 0x7fec_0000_0000u64;
        let mut desc = [0u32; 16];
        (desc[10], desc[11]) = (at as u32, (at >> 32) as u32);
        let view = View::Placed(false, [3, 0, 0, 0, 64, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0], desc);
        assert!(heap.note_buffer(1, Some(&view), false).is_empty());
        let (_, write) = heap.texture_slots_due(u64::MAX, 8).0[0];
        heap.texture_slot_done(1, write, None);

        let history = Mutex::new(RemapQueue::new());
        *heap.remap_cursor.lock().unwrap() = 0;
        {
            let mut q = history.lock().unwrap();
            assert!(!q.record(at + 0x10_0000, at + 0x10_1000, 2));
            assert!(!q.record(at + 0x20_0000, at + 0x20_1000, 2));
        }
        assert_eq!(heap.refresh_remapped(&history, 10), 0);
        let cursor_after = *heap.remap_cursor.lock().unwrap();
        assert_eq!(cursor_after, history.lock().unwrap().latest);
        {
            let mut q = history.lock().unwrap();
            assert!(q.record(at + 0x30_0000, at + 0x30_1000, 2));
        }
        assert_eq!(heap.refresh_remapped(&history, 11), 0);
        assert!(heap.texture_slots_due(12, 8).0.is_empty(), "slot 1 must not be spuriously rescanned");
    }

    #[test]
    fn remap_history_does_not_thrash_compaction_on_disjoint_overflow_storm() {
        let mut history = RemapQueue::new();
        for i in 0..REMAP_LIMIT as u64 {
            let start = i * 0x2000;
            assert!(!history.record(start, start + 0x1000, REMAP_LIMIT));
        }
        assert!(history.snapshot(0).is_some());
        assert_eq!(history.compactions, 0);

        let base = (REMAP_LIMIT as u64 + 1) * 0x2000;
        let mut evicted_prev = history.evicted;
        let started = std::time::Instant::now();
        for i in 0..100_000u64 {
            let start = base + i * 0x2000;
            assert!(history.record(start, start + 0x1000, REMAP_LIMIT));
            assert!(history.evicted >= evicted_prev, "evicted sequence must be monotonic");
            evicted_prev = history.evicted;
        }
        let elapsed = started.elapsed();
        assert_eq!(history.ranges.len(), REMAP_LIMIT);
        assert!(
            history.compactions <= 32,
            "expected bounded compactions under disjoint overflow storm, got {}",
            history.compactions
        );
        assert_eq!(history.snapshot(0), None, "lagging cursor must still observe overflow");
        assert_eq!(history.compact_after, 0, "snapshot must clear compaction cooldown");
        eprintln!(
            "remap_history disjoint storm: 100_000 records at REMAP_LIMIT={REMAP_LIMIT}, compactions={}, elapsed_ms={:.2}",
            history.compactions,
            elapsed.as_secs_f64() * 1000.0
        );

        let mut small = RemapQueue::new();
        assert!(!small.record(10, 20, 4));
        assert!(small.snapshot(0).is_some());
        for _ in 0..16 {
            assert!(!small.record(100, 200, 4));
            assert!(!small.record(300, 400, 4));
            assert!(!small.record(150, 250, 4));
        }
        assert_eq!(small.evicted, 0);
        assert_eq!(small.compact_after, 0);
    }

    #[test]
    fn remap_history_repeated_overlapping_and_publish_cycles_never_evict() {
        let mut history = RemapQueue::new();
        let mut cursor_a = 0u64;
        let mut cursor_b = 0u64;
        for cycle in 0..8u64 {
            let base = cycle * 0x10_0000;
            let count = (64usize - history.ranges.len()) + 1;
            for step in 0..count {
                let shift = ((step / 2) % 4) as u64 * 0x100;
                let (s, e) = if step % 2 == 0 {
                    (base + 0x1000 + shift, base + 0x2000 + shift)
                } else {
                    (base + 0x5000 + shift, base + 0x6000 + shift)
                };
                assert!(!history.record(s, e, 64), "cycle {cycle} step {step} must compact without evicting");
            }
            assert_eq!(history.evicted, 0, "compressible burst must never evict on cycle {cycle}");
            let mut seen_a = history.snapshot(cursor_a).expect("cursor_a must not miss entries");
            cursor_a = history.latest;
            join(&mut seen_a);
            assert_eq!(seen_a, vec![(base + 0x1000, base + 0x2300), (base + 0x5000, base + 0x6300)]);
            if cycle % 2 == 1 {
                let mut seen_b = history.snapshot(cursor_b).expect("cursor_b must stay valid across 2 cycles");
                cursor_b = history.latest;
                join(&mut seen_b);
                assert_eq!(seen_b.len(), 4);
            }
        }
        assert_eq!(history.evicted, 0);
        assert!(history.compactions >= 8, "expected at least one compaction per cycle, got {}", history.compactions);
    }

    #[test]
    fn remap_history_concurrent_overflow_storm_keeps_lock_contention_bounded() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

        let queue = Arc::new(Mutex::new(RemapQueue::new()));
        {
            let mut q = queue.lock().unwrap();
            for i in 0..REMAP_LIMIT as u64 {
                let start = i * 0x2000;
                assert!(!q.record(start, start + 0x1000, REMAP_LIMIT));
            }
            assert!(q.snapshot(0).is_some());
        }

        let done = Arc::new(AtomicBool::new(false));
        let max_hold_us = Arc::new(AtomicU64::new(0));
        let total_started = std::time::Instant::now();

        let reader_q = Arc::clone(&queue);
        let reader_done = Arc::clone(&done);
        let reader = std::thread::spawn(move || {
            let mut cursor = 0u64;
            let mut snapshots = 0usize;
            while !reader_done.load(Ordering::Relaxed) {
                {
                    let mut q = reader_q.lock().unwrap();
                    let _ = q.snapshot(cursor);
                    cursor = q.latest;
                    snapshots += 1;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            snapshots
        });

        let mut workers = Vec::new();
        for tid in 0..4u64 {
            let q_arc = Arc::clone(&queue);
            let max_us = Arc::clone(&max_hold_us);
            workers.push(std::thread::spawn(move || {
                let thread_base = (tid + 1) * 0x1_0000_0000;
                for i in 0..25_000u64 {
                    let start = thread_base + i * 0x2000;
                    let t0 = std::time::Instant::now();
                    {
                        let mut q = q_arc.lock().unwrap();
                        let prev = q.evicted;
                        let _ = q.record(start, start + 0x1000, REMAP_LIMIT);
                        assert!(q.evicted >= prev, "evicted sequence must stay monotonic under concurrency");
                    }
                    let us = t0.elapsed().as_micros() as u64;
                    max_us.fetch_max(us, Ordering::Relaxed);
                }
            }));
        }

        for w in workers {
            w.join().expect("worker thread must not panic");
        }
        done.store(true, Ordering::Relaxed);
        let snapshots = reader.join().expect("reader thread must not panic");
        let total_ms = total_started.elapsed().as_secs_f64() * 1000.0;
        let q = queue.lock().unwrap();
        assert_eq!(q.ranges.len(), REMAP_LIMIT);
        assert!(q.evicted > 0);
        let max_expected = (snapshots + 2) * 16;
        assert!(
            q.compactions <= max_expected,
            "concurrent overflow storm compacted too often: {} > {max_expected} (snapshots={snapshots})",
            q.compactions
        );
        eprintln!(
            "remap_history concurrent storm: 100_000 records (4 writers + reader), snapshots={snapshots}, compactions={}, total_ms={total_ms:.2}, max_lock_wait_ms={:.2}",
            q.compactions,
            max_hold_us.load(Ordering::Relaxed) as f64 / 1000.0
        );
    }

    #[test]
    fn remapped_memory_makes_its_texture_slots_due() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return;
        };
        let other = HostHeap::new(false, 8).expect("second view heap");
        let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
        let at = 0x7fee_0000_0000u64;
        let view = |address: u64, width: u32| {
            let mut desc = [0u32; 16];
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            View::Placed(false, [3, 0, 0, 0, width, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0], desc)
        };
        let len = crate::resource::placed_bytes(&[3, 0, 0, 0, 64, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0]).unwrap();
        assert!(heap.note_buffer(1, Some(&view(at, 64)), false).is_empty());
        let (queued, write) = heap.texture_slots_due(u64::MAX, 8).0[0];
        assert_eq!(queued, 1);
        heap.texture_slot_done(1, write, None);
        assert_eq!(slots(u64::MAX), []);
        assert!(other.note_buffer(3, Some(&view(at, 64)), false).is_empty());
        let (queued, write) = other.texture_slots_due(u64::MAX, 8).0[0];
        assert_eq!(queued, 3);
        other.texture_slot_done(3, write, None);
        remapped_ranges([((at + 2 * len) as usize, 0x1000), (at as usize, 0x1000)]);
        assert_eq!(heap.texture_slots_remapped(50), 1);
        assert_eq!(other.texture_slots_remapped(50), 1);
        assert!(other.texture_slots_due(50, 8).0.is_empty());
        assert_eq!(other.texture_slots_due(51, 8).0[0].0, 3);
        assert_eq!(other.texture_slots_remapped(51), 0);
        assert_eq!(slots(50), []);
        assert_eq!(slots(51), [1]);
        heap.texture_slot_done(1, heap.texture_slots_due(51, 8).0[0].1, None);
        other.tabled_in(3, true, 51);
        assert!(other.note_buffer(4, Some(&view(at - 4 * len, 64)), false).is_empty());
        other.texture_slot_done(4, other.texture_slots_due(u64::MAX, 8).0[0].1, None);
        let history = Mutex::new(RemapQueue::new());
        *heap.remap_cursor.lock().unwrap() = 0;
        *other.remap_cursor.lock().unwrap() = 0;
        {
            let mut ranges = history.lock().unwrap();
            ranges.record(at, at + 0x1000, 2);
            ranges.record(at + 4 * len, at + 4 * len + 0x1000, 2);
            ranges.record(at + 8 * len, at + 8 * len + 0x1000, 2);
        }
        assert_eq!(other.refresh_remapped(&history, 52), 1);
        assert_eq!(heap.refresh_remapped(&history, 52), 1);
        assert_eq!(other.refresh_remapped(&history, 53), 0);
        assert_eq!(other.texture_slots_due(53, 8).0[0].0, 4);
        assert_eq!(heap.refresh_remapped(&history, 53), 0);
        assert_eq!(slots(53), [1]);
        assert_eq!(heap.note_buffer(2, Some(&view(at, 128)), false), [(1, 0)]);
        assert_eq!(slots(u64::MAX), [2]);
    }

    #[test]
    fn writes_of_other_views_leave_the_spans_as_under_their_lock() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return;
        };
        let marked = |slot: u32| heap.spanned.all(|_| true).contains(&slot);
        let at = 0x7fed_0000_0000u64;
        let view = |address: u64, width: u32| {
            let mut desc = [0u32; 16];
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            View::Placed(false, [3, 0, 0, 0, width, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0], desc)
        };
        assert!(heap.note_buffer(1, Some(&view(at, 64)), false).is_empty());
        assert!(marked(1) && !marked(2));
        assert_eq!(heap.note_buffer(2, Some(&view(at, 128)), false), [(1, 0)]);
        assert!(marked(1) && marked(2));
        assert!(heap.placed.lock().unwrap().first.contains_key(&1));
        assert!(heap.note_buffer(1, None, false).is_empty());
        assert!(!marked(1) && !heap.placed.lock().unwrap().first.contains_key(&1));
        assert!(heap.note_buffer(3, None, false).is_empty());
        assert!(heap.note_buffer(2, None, false).is_empty());
        let spans = heap.placed.lock().unwrap();
        assert!(spans.by_slot.is_empty() && spans.by_start.is_empty() && spans.first.is_empty());
        assert!(heap.spanned.all(|_| true).is_empty());
    }

    #[test]
    fn a_set_of_slots_holds_what_was_put_in() {
        let set = Slots::new(200);
        for slot in [199, 0, 64, 63, 130, 64] {
            set.put(slot);
        }
        assert_eq!(set.all(|_| true), [0, 63, 64, 130, 199]);
        assert_eq!(set.all(|slot| slot % 2 == 0), [0, 64, 130]);
        assert!(set.remove(64) && !set.remove(64) && !set.remove(5));
        assert_eq!(set.take(), [0, 63, 130, 199]);
        assert!(set.take().is_empty());
    }

    #[test]
    fn masked_slot_partitions_match_the_full_scan_in_slot_order() {
        let set = Slots::new(200);
        for slot in [0, 1, 3, 63, 64, 65, 127, 128, 129, 199] {
            set.put(slot);
        }
        for parts in [1, 2, 3, 8, 32, 64, 65, 128] {
            for part in 0..parts {
                assert_eq!(set.partition(part, parts), set.all(|slot| slot % parts == part));
            }
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_ryzen_slot_partitions() {
        let set = Slots::new(1 << 20);
        for slot in (0..1 << 20).step_by(13) {
            set.put(slot);
        }
        let mut samples = [Vec::new(), Vec::new()];
        for round in 0..12 {
            for mode in [round % 2, 1 - round % 2] {
                let start = std::time::Instant::now();
                for part in 0..8 {
                    let slots = if mode == 0 { set.all(|slot| slot % 8 == part) } else { set.partition(part, 8) };
                    std::hint::black_box(slots);
                }
                if round > 0 {
                    samples[mode].push(start.elapsed() / 8);
                }
            }
        }
        for (label, mut times) in ["full scan", "word mask"].into_iter().zip(samples) {
            times.sort_unstable();
            eprintln!("{label}: {:?} per partition (median)", times[times.len() / 2]);
        }
    }

    #[test]
    fn slots_read_through_tables_leave_the_texture_queue() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return;
        };
        let frame = 100;
        let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
        let texture = View::Placed(false, [3, 0, 0, 0, 4, 0, 4, 0x1_0001, 28, 1, 0, 0x105, 0, 0], [0; 16]);
        assert!(is_texture_view(&texture));
        heap.queue_texture(2, true, false, frame);
        heap.queue_texture(3, true, false, frame);
        assert_eq!(slots(frame), [3, 2]);
        heap.tabled_in(3, true, frame);
        assert_eq!(slots(frame), [2]);
        heap.queue_texture(3, true, true, frame);
        assert_eq!(slots(frame), [2]);
        heap.queue_texture(3, true, false, frame + 1);
        assert_eq!(slots(frame + TABLED_GRACE), [2]);
        assert_eq!(slots(frame + 1 + TABLED_GRACE), [3, 2]);
        heap.tabled_in(3, true, frame + 1);
        assert_eq!(slots(u64::MAX), [2]);
        heap.tabled_in(2, false, frame + 1);
        assert_eq!(slots(frame + 1), [2]);
        heap.queue_texture(2, true, false, frame + 2);
        assert_eq!(slots(frame + 2), []);
        heap.queue_texture(2, true, false, frame + 3 + TABLED_FRAMES);
        assert_eq!(slots(frame + 3 + TABLED_FRAMES), [2]);
        let marks = |heap: &HostHeap| (0..8).map(|i| heap.queued(i)).collect::<Vec<_>>();
        let held = |queued: &[u32]| (0..8).map(|i| queue_marks().then_some(queued.contains(&i))).collect::<Vec<_>>();
        assert_eq!(marks(&heap), held(&[2]));
        heap.queue_texture(5, false, false, frame + 4 + TABLED_FRAMES);
        heap.queue_texture(2, true, true, frame + 4 + TABLED_FRAMES);
        heap.tabled_in(6, true, frame + 4 + TABLED_FRAMES);
        assert_eq!(slots(u64::MAX), [2]);
        assert_eq!(marks(&heap), held(&[2]));
        heap.queue_texture(2, false, false, frame + 5 + TABLED_FRAMES);
        assert_eq!(slots(u64::MAX), []);
        assert_eq!(marks(&heap), held(&[]));
    }

    #[test]
    fn a_slot_written_after_its_read_leaves_at_the_next_read_when_asked() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return;
        };
        if !tabled_out() || !queue_marks() {
            return;
        }
        let frame = 200;
        let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
        heap.tabled_in_as(4, true, frame, true);
        heap.queue_texture(4, true, false, frame);
        assert_eq!(slots(frame + TABLED_GRACE - 1), []);
        assert_eq!(slots(frame + TABLED_GRACE), [4]);
        heap.tabled_in_as(4, true, frame, false);
        assert_eq!(slots(frame + TABLED_GRACE), [4]);
        let before = TABLED_WRITES[2].load(std::sync::atomic::Ordering::Relaxed);
        heap.tabled_in_as(4, true, frame, true);
        assert_eq!(slots(u64::MAX), []);
        assert!(TABLED_WRITES[2].load(std::sync::atomic::Ordering::Relaxed) > before);
        assert!(!heap.texture_slot_queued(4));
        heap.tabled_in_as(5, true, frame, true);
        heap.tabled_in_as(5, true, frame, true);
        assert_eq!(slots(u64::MAX), []);
    }

    #[test]
    fn mirror_tabled_batched_stamps_before_queueing_and_batches_removals() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return;
        };
        if !tabled_out() || !queue_marks() {
            return;
        }
        let record = |view| {
            let [i, generation] = crate::descriptor::words_for(view);
            [VIEW_TAG, i, generation]
        };
        let mut tex_resource = [0u32; 14];
        tex_resource[0] = 3;
        let mut tex_desc = [0u32; 16];
        tex_desc[0] = 28;
        tex_desc[1] = 4;
        tex_desc[10] = 0x1000;
        let tex_rec1 = record(View::Placed(false, tex_resource, tex_desc));
        tex_desc[10] = 0x2000;
        let tex_rec2 = record(View::Placed(false, tex_resource, tex_desc));
        let buf_rec = record(View::Constant(0x0000_0010_0000_0000, 256));

        let frame = crate::frame::current();
        heap.queue_texture(2, true, false, frame);
        assert!(heap.texture_slot_queued(2));

        {
            let mut batch = QueueFlusher::new(&heap);
            let (_, already1) = batch.mirror_tabled(1, tex_rec1.as_ptr() as u64).unwrap();
            assert!(already1);
            assert!(!heap.texture_slot_queued(1));
            assert_ne!(heap.tabled_stamp(1) & TABLED_READ, 0);

            let (_, already2) = batch.mirror_tabled(2, tex_rec2.as_ptr() as u64).unwrap();
            assert!(already2);
            assert_ne!(heap.tabled_stamp(2) & TABLED_READ, 0);

            let (_, already3) = batch.mirror_tabled(3, buf_rec.as_ptr() as u64).unwrap();
            assert!(already3);
            assert_eq!(heap.tabled_stamp(3) & TABLED_READ, 0);
            assert_ne!(heap.tabled_stamp(3), 0);
        }

        assert!(!heap.texture_slot_queued(1));
        assert!(!heap.texture_slot_queued(2));
        assert_eq!(heap.texture_slots_due(u64::MAX, 8).0, []);
    }

    #[test]
    fn the_slots_due_come_with_what_is_known_of_them() {
        let mut q = TextureQueue::default();
        for i in 0..4u32 {
            q.written(30 + i, 1, 0, false);
        }
        let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
        let w31 = write(&q, 31);
        q.recheck(31, w31, 5, (0x2000, 4096), 9, 0, 2);
        let w32 = write(&q, 32);
        q.later(32, w32, 2, 4);
        let (order, known) = q.due_and_census(u64::MAX).0.ordered(100);
        assert_eq!(order, q.due(u64::MAX, 100));
        assert_eq!(known.len(), order.len());
        for (&(index, _), knew) in order.iter().zip(&known) {
            assert_eq!(*knew, q.checked(index));
        }
        assert_eq!(known.iter().filter(|k| k.is_some()).count(), 1);
        let (order, known) = q.due_and_census(u64::MAX).0.ordered(1);
        assert_eq!((order.len(), known.len()), (1, 1));
    }

    #[test]
    fn slots_told_together_end_as_told_one_at_a_time() {
        let (Some(a), Some(b)) = (HostHeap::new(false, 8), HostHeap::new(false, 8)) else {
            return;
        };
        for heap in [&a, &b] {
            for i in 0..6 {
                heap.queue_texture(i, true, false, 10);
            }
        }
        let due = |heap: &HostHeap, at: u64| heap.texture_slots_due(at, 8).0;
        let handed = due(&a, u64::MAX);
        assert_eq!(handed, due(&b, u64::MAX));
        let w = |i: u32| handed.iter().find(|d| d.0 == i).unwrap().1;
        let what = [
            (0, Told::Done(None)),
            (1, Told::Done(Some((12, 4096)))),
            (2, Told::Recheck(14, (0x1000, 64), 7, 0, 10)),
            (3, Told::Later(10, 4)),
            (4, Told::Held(30)),
            (5, Told::Done(None)),
        ];
        let mut told: Vec<_> = what.iter().map(|&(i, t)| (i, if i == 5 { 0 } else { w(i) }, 10, t)).collect();
        a.texture_slots_told(&mut told);
        assert!(told.is_empty());
        b.texture_slot_done(0, w(0), None);
        b.texture_slot_done(1, w(1), Some((12, 4096)));
        b.texture_slot_recheck(2, w(2), 14, (0x1000, 64), 7, 0, 10);
        b.texture_slot_later(3, w(3), 10, 4);
        b.texture_slot_held(4, w(4), 30);
        b.texture_slot_done(5, 0, None);
        for at in [10, 11, 12, 14, 30, u64::MAX] {
            assert_eq!(due(&a, at), due(&b, at), "due at {at}");
        }
        for i in 0..6 {
            assert_eq!(a.texture_slot_checked(i), b.texture_slot_checked(i));
            assert_eq!(a.texture_slot_mapped(i), b.texture_slot_mapped(i));
            assert_eq!(a.texture_slot_write(i).map(|w| w != 0), b.texture_slot_write(i).map(|w| w != 0));
        }
    }

    #[test]
    fn the_texture_queue_marks_what_it_holds() {
        let marks = std::sync::Arc::new(QueueMarks::new(32));
        let mut q = TextureQueue::with_marks(marks.clone());
        let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
        q.written(1, 1, 0, false);
        q.written(2, 1, 0, false);
        let w1 = write(&q, 1);
        assert_eq!(marks.get(1), Some(w1));
        q.written(1, 2, 0, true);
        assert_eq!(marks.get(1), Some(w1));
        q.done(1, w1);
        assert_eq!(marks.get(1), Some(0));
        q.written(1, 3, 0, false);
        let w1b = write(&q, 1);
        q.done(1, w1);
        assert_eq!(marks.get(1), Some(w1b));
        q.changed(1, 4, 5);
        assert_eq!(marks.get(1), Some(write(&q, 1)));
        assert_ne!(marks.get(1), Some(w1b));
        let w2 = write(&q, 2);
        q.later(2, w2, 4, 4);
        q.partly(2, w2, 6, 4096);
        q.recheck(2, w2, 8, (0x1000, 4096), 7, 0, 6);
        q.hold(2, w2, 9);
        assert_eq!(marks.get(2), Some(w2));
        q.remove(2);
        assert_eq!(marks.get(2), Some(0));
        assert!(q.take_out(1));
        assert!(!q.take_out(1));
        assert_eq!(marks.get(1), Some(0));
        assert_eq!(marks.get(32), None);
        let mut plain = TextureQueue::default();
        plain.written(40, 1, 0, false);
        assert!(plain.take_out(40));
    }

    #[test]
    fn dense_texture_queue_invariants_and_cold_maps() {
        let marks = std::sync::Arc::new(QueueMarks::new(64));
        let mut q = TextureQueue::with_marks(marks.clone());
        let check_invariants = |q: &TextureQueue| {
            assert_eq!(q.entries.len(), q.by_slot.len());
            assert_eq!(q.marks.writes(), q.writes);
            assert_eq!(q.marks.has_held(), !q.held.is_empty());
            let mut checked_count = 0usize;
            let mut mapped_count = 0usize;
            for (pos, e) in q.entries.iter().enumerate() {
                assert_eq!(q.by_slot.get(&e.index), Some(&(pos as u32)));
                assert_eq!(q.marks.get(e.index), Some(e.write));
                if e.flags & FLAG_CHECKED != 0 {
                    checked_count += 1;
                    let c = q.checked.get(&e.index).expect("FLAG_CHECKED must be in checked map");
                    assert_ne!(c.2, 0);
                } else {
                    assert!(!q.checked.contains_key(&e.index));
                }
                if e.flags & FLAG_MAPPED != 0 {
                    mapped_count += 1;
                    let &m = q.mapped.get(&e.index).expect("FLAG_MAPPED must be in mapped map");
                    assert!(m >= 1);
                } else {
                    assert!(!q.mapped.contains_key(&e.index));
                }
            }
            assert_eq!(q.checked.len(), checked_count);
            assert_eq!(q.mapped.len(), mapped_count);
            for at in [0, 5, 10, 25, u64::MAX] {
                assert_eq!(q.due_and_census(at).1, q.census(at));
            }
        };

        for slot in [10u32, 20, 30, 40, 50] {
            q.written(slot, 1, 0, false);
        }
        check_invariants(&q);
        assert!(!marks.has_held());

        let w10 = q.entry(10).unwrap().write;
        q.partly(10, w10, 6, 4096);
        assert_eq!(q.mapped(10), 4096);
        assert_eq!(q.checked(10), None);
        assert!(q.was_uploaded(10));
        check_invariants(&q);

        q.recheck(10, w10, 8, (0x1000, 4096), 0xabc, 1, 5);
        assert_eq!(q.mapped(10), 0);
        assert_eq!(q.checked(10), Some((0x1000, 4096, 0xabc, 1, 5)));
        check_invariants(&q);

        q.partly(10, w10, 9, 8192);
        assert_eq!(q.mapped(10), 8192);
        assert_eq!(q.checked(10), None);
        let (due, known) = q.due_and_census(9).0.ordered(100);
        let pos = due.iter().position(|&(slot, _)| slot == 10).unwrap();
        assert_eq!(known[pos], None);
        check_invariants(&q);

        let pos10 = q.by_slot[&10];
        q.written(10, 10, 10, false);
        assert_eq!(q.by_slot[&10], pos10);
        assert_eq!(q.mapped(10), 0);
        assert_eq!(q.checked(10), None);
        assert!(!q.was_uploaded(10));
        check_invariants(&q);

        let w20 = q.entry(20).unwrap().write;
        q.recheck(20, w20, 12, (0x2000, 1024), 99, 0, 5);
        assert!(q.checked(20).is_some());
        q.later(20, w20, 12, 4);
        assert_eq!(q.checked(20), None);
        check_invariants(&q);
        q.recheck(20, w20, 13, (0x2000, 1024), 99, 0, 5);
        check_invariants(&q);
        q.recheck(20, w20, 14, (0x2000, 1024), 0, 1, 5);
        assert_eq!(q.checked(20), None);
        assert_eq!(q.entry(20).unwrap().flags & FLAG_CHECKED, 0);
        check_invariants(&q);

        let w30 = q.entry(30).unwrap().write;
        q.hold(30, w30, 100);
        assert!(marks.has_held());
        check_invariants(&q);
        assert_eq!(q.room(10), 1);
        assert!(!marks.has_held());
        check_invariants(&q);

        let w40 = q.entry(40).unwrap().write;
        q.partly(40, w40, 3, 2048);
        let pos40 = q.by_slot[&40];
        q.changed(40, 11, 20);
        assert_eq!(q.by_slot[&40], pos40);
        assert_eq!(q.entry(40).unwrap().due, 3);
        assert_eq!(q.mapped(40), 0);
        check_invariants(&q);

        let w50 = q.entry(50).unwrap().write;
        q.recheck(50, w50, 5, (0x5000, 512), 55, 0, 2);
        check_invariants(&q);
        assert!(q.take_out(10));
        assert_eq!(marks.get(10), Some(0));
        check_invariants(&q);
        assert!(q.take_out(30));
        assert_eq!(marks.get(30), Some(0));
        check_invariants(&q);
        assert!(q.take_out(50));
        assert_eq!(marks.get(50), Some(0));
        assert_eq!(q.checked(50), None);
        check_invariants(&q);
        assert!(q.take_out(40));
        assert!(q.take_out(20));
        assert!(!q.take_out(20));
        assert!(q.entries.is_empty());
        check_invariants(&q);
    }

    #[test]
    fn due_ordered_truncation_matches_full_sort() {
        let reference = |q: &TextureQueue, frame: u64, max: usize| -> (Vec<(u32, u64)>, Vec<Option<Checked>>) {
            let mut again: Vec<(u32, u64, Option<Checked>)> = Vec::new();
            let mut fresh: Vec<(u32, u64)> = Vec::new();
            for e in &q.entries {
                if e.due <= frame {
                    let mapped = e.flags & FLAG_MAPPED != 0;
                    if e.looks > 0 || mapped {
                        again.push((e.index, e.write, q.checked(e.index)));
                    } else {
                        fresh.push((e.index, e.write));
                    }
                }
            }
            again.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
            fresh.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
            let mut order: Vec<(u32, u64)> = again.iter().map(|&(i, w, _)| (i, w)).collect();
            let mut known: Vec<Option<Checked>> = again.iter().map(|a| a.2).collect();
            let (mut new, mut old) = (0, fresh.len());
            while new < old && order.len() < max {
                order.push(fresh[new]);
                new += 1;
                if new < old && order.len() < max {
                    old -= 1;
                    order.push(fresh[old]);
                }
            }
            order.truncate(max);
            known.resize(order.len(), None);
            (order, known)
        };

        let mut mixed = TextureQueue::default();
        for i in 0..28u32 {
            mixed.written(100 + i, 1, 0, false);
        }
        for i in [3u32, 19, 7, 25, 11, 0, 14] {
            mixed.written(100 + i, 2, 0, false);
        }
        for (k, i) in [0u32, 2, 5, 7, 9, 11, 13, 15, 17, 19, 21].into_iter().enumerate() {
            let slot = 100 + i;
            let w = mixed.entry(slot).unwrap().write;
            match k % 3 {
                0 => mixed.recheck(slot, w, 5, (0x1000 * (u64::from(i) + 1), 4096), u64::from(i) + 1, k as u8, 2),
                1 => mixed.partly(slot, w, 5, 1024 * (u64::from(i) + 1)),
                _ => mixed.later(slot, w, 3, 2),
            }
        }
        for max in 0..=32 {
            let got = mixed.due_and_census(20).0.ordered(max);
            let want = reference(&mixed, 20, max);
            assert_eq!(got, want, "mixed mismatch at max={max}");
        }

        let mut fresh_only = TextureQueue::default();
        for i in 0..23u32 {
            fresh_only.written(200 + ((i * 7) % 23), 1, 0, false);
        }
        for max in 0..=25 {
            let got = fresh_only.due_and_census(10).0.ordered(max);
            let want = reference(&fresh_only, 10, max);
            assert_eq!(got, want, "fresh-only mismatch at max={max}");
        }

        let mut again_only = TextureQueue::default();
        for i in 0..15u32 {
            again_only.written(300 + i, 1, 0, false);
            let w = again_only.entry(300 + i).unwrap().write;
            again_only.recheck(300 + i, w, 4, (0x8000, 4096), u64::from(i) + 1, 0, 1);
        }
        for max in 0..=17 {
            let got = again_only.due_and_census(10).0.ordered(max);
            let want = reference(&again_only, 10, max);
            assert_eq!(got, want, "again-only mismatch at max={max}");
        }
    }

    #[test]
    fn queue_batch_remove_if_never_clobbers_newer_write_and_matches_unbatched() {
        let marks = std::sync::Arc::new(QueueMarks::new(32));
        let mut q = TextureQueue::with_marks(marks.clone());
        for slot in 1..=5u32 {
            q.written(slot, 10, 0, false);
        }
        let w2_old = marks.get(2).unwrap();
        let w3_cur = marks.get(3).unwrap();
        let w4_cur = marks.get(4).unwrap();

        q.written(2, 11, 0, false);
        let w2_new = marks.get(2).unwrap();
        assert_ne!(w2_new, w2_old);

        let mut batch = QueueBatch::default();
        for op in [
            QueueOp::RemoveIf { index: 2, state: 0, write: w2_old, frame: 12 },
            QueueOp::RemoveIf { index: 3, state: 0, write: w3_cur, frame: 12 },
            QueueOp::Write { index: 4, state: 1, frame: 12, due: 0, seen: true },
            QueueOp::Write { index: 6, state: 1, frame: 12, due: 15, seen: false },
        ] {
            batch.seen_bits |= 1u64 << (op.index() & 63);
            batch.ops.push(op);
        }
        assert!(batch.has_slot(2) && batch.has_slot(6) && !batch.has_slot(7));
        batch.apply(&mut q, &[]);
        assert!(batch.ops.is_empty() && batch.seen_bits == 0);

        assert_eq!(marks.get(2), Some(w2_new));
        assert_eq!(marks.get(3), Some(0));
        assert_eq!(q.entry(3), None);
        assert_eq!(marks.get(4), Some(w4_cur));
        assert_eq!(q.entry(6).map(|e| e.due), Some(15));

        let (Some(a), Some(b)) = (HostHeap::new(false, 128), HostHeap::new(false, 128)) else {
            return;
        };
        let mut heap_batch = QueueBatch::default();
        for i in 0..100u32 {
            let slot = i % 80;
            let texture = i % 5 != 0;
            let seen = i % 7 == 0;
            let frame = 50 + u64::from(i / 20);
            a.queue_texture_inner(slot, texture, seen, frame, Some(&mut heap_batch));
            b.queue_texture_inner(slot, texture, seen, frame, None);
        }
        for &(slot, texture, seen) in &[
            (5u32, true, false),
            (5, false, false),
            (6, true, false),
            (6, true, true),
            (6, false, false),
            (6, true, false),
        ] {
            a.queue_texture_inner(slot, texture, seen, 60, Some(&mut heap_batch));
            b.queue_texture_inner(slot, texture, seen, 60, None);
        }
        heap_batch.flush(&a);

        for at in [50, 60, 100, u64::MAX] {
            let (oa, ka, ca) = a.texture_slots_due_known(at, 200);
            let (ob, kb, cb) = b.texture_slots_due_known(at, 200);
            assert_eq!(oa, ob, "order mismatch at frame {at}");
            assert_eq!(ka, kb, "known mismatch at frame {at}");
            assert_eq!(ca, cb, "census mismatch at frame {at}");
        }
        assert_eq!(a.texture_news().0, b.texture_news().0);
        for slot in 0..80u32 {
            assert_eq!(a.texture_slot_write(slot), b.texture_slot_write(slot));
        }
    }

    #[test]
    fn due_buckets_matches_flat_texture_queue() {
        let marks_flat = std::sync::Arc::new(QueueMarks::new(128));
        let marks_idx = std::sync::Arc::new(QueueMarks::new(128));
        let mut flat = TextureQueue::with_marks_and_index(marks_flat.clone(), false);
        let mut idx = TextureQueue::with_marks_and_index(marks_idx.clone(), true);

        let check_invariants = |q: &TextureQueue| {
            let b = q.due_buckets.as_ref().expect("indexed queue");
            assert!(q.entries.is_empty() && q.by_slot.is_empty());
            assert_eq!(b.len, b.by_slot.len());
            let mut total = 0usize;
            let mut counts = [0u64; 3];
            let mut checked_count = 0usize;
            let mut mapped_count = 0usize;
            for (&due_frame, bucket) in &b.by_due {
                assert!(!bucket.is_empty(), "empty bucket left in by_due at frame {due_frame}");
                for (pos, e) in bucket.iter().enumerate() {
                    total += 1;
                    assert_eq!(e.due, due_frame);
                    assert_eq!(b.by_slot.get(&e.index), Some(&(due_frame, pos as u32)));
                    assert_eq!(q.marks.get(e.index), Some(e.write));
                    if let Some(k) = entry_census_kind(e) {
                        counts[k] += 1;
                    }
                    if e.flags & FLAG_CHECKED != 0 {
                        checked_count += 1;
                        assert!(q.checked.contains_key(&e.index));
                    } else {
                        assert!(!q.checked.contains_key(&e.index));
                    }
                    if e.flags & FLAG_MAPPED != 0 {
                        mapped_count += 1;
                        assert!(q.mapped.contains_key(&e.index));
                    } else {
                        assert!(!q.mapped.contains_key(&e.index));
                    }
                }
            }
            assert_eq!(total, b.len);
            assert_eq!(counts, b.counts);
            assert_eq!(checked_count, q.checked.len());
            assert_eq!(mapped_count, q.mapped.len());
            assert_eq!(q.marks.writes(), q.writes);
            assert_eq!(q.marks.has_held(), !q.held.is_empty());
        };

        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for step in 0..4000u64 {
            let frame = 10 + step / 15;
            let slot = (next() % 112) as u32;
            let cur_write = flat.entry(slot).map_or(0, |e| e.write);
            let use_write = if next() % 6 == 0 { cur_write.wrapping_add(1) } else { cur_write };
            match next() % 11 {
                0 | 1 => {
                    let due = frame + (next() % 8);
                    let seen = next() % 3 == 0;
                    flat.written(slot, frame, due, seen);
                    idx.written(slot, frame, due, seen);
                }
                2 => {
                    flat.remove(slot);
                    idx.remove(slot);
                }
                3 => {
                    flat.done(slot, use_write);
                    idx.done(slot, use_write);
                }
                4 => {
                    let most = 1 + (next() % 32);
                    flat.later(slot, use_write, frame, most);
                    idx.later(slot, use_write, frame, most);
                }
                5 => {
                    let due = frame + 1 + (next() % 40);
                    flat.hold(slot, use_write, due);
                    idx.hold(slot, use_write, due);
                }
                6 => {
                    let r_flat = flat.room(frame);
                    let r_idx = idx.room(frame);
                    assert_eq!(r_flat, r_idx);
                }
                7 => {
                    let due = frame + (next() % 12);
                    let mapped = next() % 65536;
                    flat.partly(slot, use_write, due, mapped);
                    idx.partly(slot, use_write, due, mapped);
                }
                8 => {
                    let due = frame + (next() % 16);
                    let print = if next() % 4 == 0 { 0 } else { next() | 1 };
                    let looks = (next() % 5) as u8;
                    flat.recheck(slot, use_write, due, (0x1000 + u64::from(slot), 4096), print, looks, frame);
                    idx.recheck(slot, use_write, due, (0x1000 + u64::from(slot), 4096), print, looks, frame);
                }
                9 => {
                    let due = frame + (next() % 10);
                    flat.changed(slot, frame, due);
                    idx.changed(slot, frame, due);
                }
                _ => {
                    let mut b_flat = QueueBatch::default();
                    let mut b_idx = QueueBatch::default();
                    let op = if next() % 2 == 0 {
                        QueueOp::Write { index: slot, state: 0, frame, due: frame + (next() % 5), seen: next() % 2 == 0 }
                    } else {
                        QueueOp::RemoveIf { index: slot, state: 0, write: use_write, frame }
                    };
                    b_flat.ops.push(op);
                    b_idx.ops.push(op);
                    let states: Vec<std::sync::atomic::AtomicU32> = (0..=slot).map(|_| std::sync::atomic::AtomicU32::new(0)).collect();
                    b_flat.apply(&mut flat, &states);
                    b_idx.apply(&mut idx, &states);
                }
            }

            if step % 25 == 0 {
                check_invariants(&idx);
                for probe in [0, frame.saturating_sub(2), frame, frame + 5, u64::MAX] {
                    let (df, cf) = flat.due_and_census(probe);
                    let (di, ci) = idx.due_and_census(probe);
                    assert_eq!(cf, ci, "census mismatch at step {step} probe {probe}");
                    assert_eq!(flat.census(probe), idx.census(probe), "census() mismatch at step {step}");
                    assert_eq!(df.ordered(17), di.ordered(17), "ordered(17) mismatch at step {step}");
                    let (df2, _) = flat.due_and_census(probe);
                    let (di2, _) = idx.due_and_census(probe);
                    assert_eq!(df2.ordered(200), di2.ordered(200), "ordered(200) mismatch at step {step}");
                    let mut af = flat.all_due(probe);
                    let mut ai = idx.all_due(probe);
                    af.sort_unstable();
                    ai.sort_unstable();
                    assert_eq!(af, ai, "all_due mismatch at step {step}");
                }
                for s in 0..112u32 {
                    assert_eq!(flat.checked(s), idx.checked(s));
                    assert_eq!(flat.mapped(s), idx.mapped(s));
                    assert_eq!(flat.was_uploaded(s), idx.was_uploaded(s));
                    assert_eq!(marks_flat.get(s), marks_idx.get(s));
                }
            }
        }
        check_invariants(&idx);
    }

    #[test]
    fn due_buckets_skips_future_and_recycles_spare() {
        let marks = std::sync::Arc::new(QueueMarks::new(32));
        let mut q = TextureQueue::with_marks_and_index(marks, true);
        for slot in 0..16u32 {
            q.written(slot, 10, 50, false);
        }
        let (due_early, census_early) = q.due_and_census(49);
        assert!(due_early.again.is_empty() && due_early.fresh.is_empty());
        assert_eq!(census_early, [16, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(q.census(49), census_early);

        for slot in 0..16u32 {
            let w = q.entry(slot).unwrap().write;
            q.done(slot, w);
        }
        let buckets = q.due_buckets.as_ref().unwrap();
        assert!(buckets.by_due.is_empty());
        assert!(buckets.spare.as_ref().is_some_and(|v| v.capacity() >= 16));

        q.written(0, 51, 51, false);
        let buckets = q.due_buckets.as_ref().unwrap();
        assert!(buckets.spare.is_none());
        assert!(buckets.by_due[&51].capacity() >= 16);
    }

    #[test]
    fn due_buckets_matches_flat_on_sampled_wake_and_flag_soon() {
        let mut flat = TextureQueue::with_marks_and_index(std::sync::Arc::new(QueueMarks::new(32)), false);
        let mut idx = TextureQueue::with_marks_and_index(std::sync::Arc::new(QueueMarks::new(32)), true);
        for q in [&mut flat, &mut idx] {
            q.written(1, 10, 10, false);
            let w1 = q.entry(1).unwrap().write;
            q.hold(1, w1, 200);
            q.written(2, 11, 11, false);
            let w2 = q.entry(2).unwrap().write;
            q.hold(2, w2, 200);
            q.written(3, 12, 12, false);
            let w3 = q.entry(3).unwrap().write;
            q.hold(3, w3, 200);
            q.written(3, 15, 200, false);
            q.changed_soon(4, 15, 20);
        }
        let (mut df, mut di) = (Due::default(), Due::default());
        let wake = |slot: u32| slot == 1 || slot == 3;
        let cf = flat.collect_due_and_census_with(20, &mut df, true, wake);
        let ci = idx.collect_due_and_census_with(20, &mut di, true, wake);
        assert_eq!(cf, ci);
        assert_eq!(cf[1], 2, "only woken slot 1 and due slot 4");
        assert_eq!(cf[8], 1);
        assert_eq!(df.fresh, vec![(1, 1)]);
        assert_eq!(di.fresh, vec![(1, 1)]);
        assert_eq!(df.again, vec![(4, 5, NO_CHECKED)]);
        assert_eq!(di.again, vec![(4, 5, NO_CHECKED)]);
    }

    #[test]
    fn hot_missing_textures_precede_checked_rechecks() {
        let mut q = TextureQueue::with_marks_and_index(std::sync::Arc::new(QueueMarks::new(32)), false);
        q.written(10, 1, 1, false);
        let w10 = q.entry(10).unwrap().write;
        q.recheck(10, w10, 10, (0x1000, 4096), 0xdead_beef, 1, 1);
        q.written(11, 2, 2, false);
        let w11 = q.entry(11).unwrap().write;
        q.later(11, w11, 9, 10);
        q.written(12, 3, 10, false);
        q.written(13, 4, 10, false);

        let mut due = Due::default();
        let _ = q.collect_due_and_census_with(10, &mut due, false, |_| false);
        let (order, known) = due.ordered_with(3, 0, |slot| slot == 11 || slot == 12);
        let slots: Vec<u32> = order.iter().map(|&(s, _)| s).collect();
        assert_eq!(slots, vec![12, 11, 10]);
        assert_eq!(known[0], None);
        assert_eq!(known[1], None);
        assert_eq!(known[2], Some((0x1000, 4096, 0xdead_beef, 1, 1)));
    }

    #[test]
    fn residency_mode_two_gives_the_rechecks_due_longest_a_share_first() {
        let mut q = TextureQueue::with_marks_and_index(std::sync::Arc::new(QueueMarks::new(64)), false);
        for (slot, at) in [(20u32, 0x1000u64), (21, 0x2000), (22, 0x3000)] {
            q.written(slot, 1, 1, false);
            let w = q.entry(slot).unwrap().write;
            q.recheck(slot, w, 10, (at, 4096), 7, 1, 1);
        }
        q.written(30, 2, 10, false);
        q.written(31, 3, 10, false);
        let collect = |q: &TextureQueue| {
            let mut due = Due::default();
            let _ = q.collect_due_and_census_with(10, &mut due, false, |_| false);
            due
        };
        let (order, _) = collect(&q).ordered_with(2, 0, |slot| slot >= 30);
        assert_eq!(order.iter().map(|e| e.0).collect::<Vec<_>>(), vec![31, 30]);
        let (order, known) = collect(&q).ordered_with(4, 2, |slot| slot >= 30);
        assert_eq!(order.iter().map(|e| e.0).collect::<Vec<_>>(), vec![20, 21, 31, 30]);
        assert_eq!(known[0], Some((0x1000, 4096, 7, 1, 1)));
        assert_eq!(known[2], None);
        let (order, _) = collect(&q).ordered_with(1, 2, |slot| slot >= 30);
        assert_eq!(order.iter().map(|e| e.0).collect::<Vec<_>>(), vec![20]);
        assert_eq!(recheck_share(4096), 256);
        assert_eq!(recheck_share(64), 4);
    }

    #[test]
    fn held_heaps_counter_tracks_queue_marks_lifecycle() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Acquire};
        let flag = AtomicBool::new(false);
        let counter = AtomicUsize::new(0);
        toggle_held_counter(&flag, &counter, true);
        assert_eq!(counter.load(Acquire), 1);
        toggle_held_counter(&flag, &counter, true);
        assert_eq!(counter.load(Acquire), 1);
        toggle_held_counter(&flag, &counter, false);
        assert_eq!(counter.load(Acquire), 0);
        toggle_held_counter(&flag, &counter, false);
        assert_eq!(counter.load(Acquire), 0);

        let marks = std::sync::Arc::new(QueueMarks::new(8));
        let mut q = TextureQueue::with_marks_and_index(marks, false);
        q.written(1, 1, 1, false);
        let w1 = q.entry(1).unwrap().write;
        q.hold(1, w1, 50);
        assert!(any_held_textures());
        assert_eq!(q.room(10), 1);
    }

    #[test]
    fn queue_batch_concurrent_published_writes_and_removes_stay_consistent() {
        use std::sync::{Arc, atomic::Ordering::SeqCst};

        let Some(heap) = HostHeap::new(false, 64).map(Arc::new) else {
            return;
        };
        std::thread::scope(|s| {
            for tid in 0..8u32 {
                let heap = heap.clone();
                s.spawn(move || {
                    let mut batch = QueueBatch::default();
                    let mut x = 0x9e37_79b9u32.wrapping_mul(tid + 1);
                    for iter in 0..2000u32 {
                        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                        let slot = (x >> 16) % 32;
                        let texture = (x & 1) != 0;
                        let seen = (x & 2) != 0;
                        let use_batch = (tid & 1) == 0 || (x & 4) != 0;
                        let frame = 100 + u64::from(iter / 250);
                        {
                            let _held = heap.made.lock(slot);
                            heap.queue_texture_inner(
                                slot,
                                texture,
                                seen,
                                frame,
                                use_batch.then_some(&mut batch),
                            );
                        }
                        if iter % 17 == 0 {
                            batch.flush(&heap);
                        }
                    }
                    batch.flush(&heap);
                });
            }
        });
        let textures = heap.textures.lock().unwrap_or_else(|e| e.into_inner());
        for slot in 0..32u32 {
            let want_queued = (heap.slot_state[slot as usize].load(SeqCst) & 1) != 0;
            let in_queue = textures.entry(slot).is_some();
            let marked = heap.marks.get(slot).unwrap_or(0) != 0;
            assert_eq!(in_queue, want_queued, "slot {slot} queue presence mismatch");
            assert_eq!(marked, want_queued, "slot {slot} mark presence mismatch");
        }
    }

    #[test]
    fn dynamic_slots_are_held_until_released() {
        let Some(heap) = HostHeap::new(false, 4) else {
            return;
        };
        let a = heap.dynamic(heap.dynamic - 100).unwrap();
        let b = heap.dynamic(60).unwrap();
        assert_eq!((a, b), (4, 4 + heap.dynamic - 100));
        assert_eq!(heap.dynamic(50), None);
        heap.release(heap.id(), a, 50, true);
        assert_eq!(heap.dynamic(50), Some(4));
        assert_eq!(heap.dynamic(40), Some(4 + heap.dynamic - 40));
    }

    #[test]
    fn dynamic_slots_are_given_back_only_to_the_heap_that_took_them() {
        let (Some(a), Some(b)) = (HostHeap::new(false, 4), HostHeap::new(false, 4)) else {
            return;
        };
        assert_ne!(a.id(), b.id());
        let first = a.dynamic(2).unwrap();
        let after_alloc = a.free.load(std::sync::atomic::Ordering::Relaxed);
        a.release(b.id(), first, 2, true);
        assert_eq!(
            a.free.load(std::sync::atomic::Ordering::Relaxed),
            after_alloc,
            "releasing with another heap's identity must not free slots"
        );
        a.release(a.id(), first, 2, true);
        assert_eq!(a.free.load(std::sync::atomic::Ordering::Relaxed), after_alloc + 2);
    }

    #[test]
    fn releasing_dynamic_slots_removes_only_their_resource_owners() {
        let (Some(host), Some(heap)) = (host(), HostHeap::new(false, 4)) else {
            eprintln!("no host descriptor heap; skipped");
            return;
        };
        let (buffer, _) = host.upload_buffer(256).expect("upload buffer");
        let first = heap.dynamic(2).expect("two dynamic slots");
        for slot in [0, first, first + 1] {
            heap.keep_ref(slot, Some(&buffer));
            assert!(heap.kept_in(slot).is_some());
        }

        heap.release(heap.id().wrapping_add(1), first, 1, true);
        assert!(heap.kept_in(first).is_some());
        heap.release(heap.id(), first, 1, true);
        assert!(heap.kept_in(first).is_none());

        heap.release(heap.id(), first, 1, true);
        assert!(heap.kept_in(0).is_some());
        assert!(heap.kept_in(first + 1).is_some());
        heap.release(heap.id(), first + 1, 1, true);
        assert!(heap.kept_in(first + 1).is_none());

        let attached = heap.dynamic(1).expect("a dynamic slot");
        heap.keep_ref(attached, Some(&buffer));
        heap.release(heap.id(), attached, 1, false);
        assert!(heap.kept_in(attached).is_some());
    }

    #[test]
    fn a_batch_gives_slots_back_and_takes_what_only_the_taken_ones_keep() {
        use std::sync::atomic::Ordering::Relaxed;
        let (Some(host), Some(heap)) = (host(), HostHeap::new(false, 4)) else {
            eprintln!("no host descriptor heap; skipped");
            return;
        };
        let (buffer, _) = host.upload_buffer(256).expect("upload buffer");
        let a = heap.dynamic(2).expect("two dynamic slots");
        let b = heap.dynamic(3).expect("three dynamic slots");
        let c = heap.dynamic(1).expect("a dynamic slot");
        for slot in a..=c {
            heap.keep_ref(slot, Some(&buffer));
        }
        heap.release(heap.id(), c, 1, false);
        assert!(heap.kept_in(c).is_some());
        let free = heap.free.load(Relaxed);

        heap.release_batch(heap.id(), [(a, 2), (b + 1, 1), (a, 2), (c, 1)], true);
        assert_eq!(heap.free.load(Relaxed), free + 3);
        assert!(heap.kept_in(a).is_none() && heap.kept_in(a + 1).is_none());
        assert!(heap.kept_in(b + 1).is_none());
        assert!(heap.kept_in(b).is_some() && heap.kept_in(b + 2).is_some());
        assert!(heap.kept_in(c).is_some(), "a slot that is free already keeps what it has");

        heap.release_batch(heap.id().wrapping_add(1), [(b, 1)], true);
        assert!(heap.kept_in(b).is_some());
        assert_eq!(heap.free.load(Relaxed), free + 3);
    }

    #[test]
    fn dynamic_search_can_find_a_run_across_the_cursor() {
        let Some(heap) = HostHeap::new(false, 4) else {
            eprintln!("no host descriptor heap; skipped");
            return;
        };
        let first = heap.dynamic(1).unwrap();
        let left = heap.dynamic(2).unwrap();
        let right = heap.dynamic(2).unwrap();
        let rest = heap.dynamic(heap.dynamic - 5).unwrap();
        assert_eq!((first, left, right, rest), (4, 5, 7, 9));

        heap.release(heap.id(), left, 2, true);
        assert_eq!(heap.dynamic(2), Some(left));
        heap.release(heap.id(), left, 2, true);
        heap.release(heap.id(), right, 2, true);
        assert_eq!(heap.dynamic(4), Some(left));
        assert_eq!(heap.dynamic(1), None);

        heap.release(heap.id(), first, 1, true);
        let last = first + heap.dynamic - 1;
        heap.release(heap.id(), last, 1, true);
        assert_eq!(heap.dynamic(2), None);
    }

    #[test]
    fn guest_view_addresses_follow_title_records_and_deferred_copies() {
        let Some(heap) = HostHeap::new(false, 2) else { return };
        let (_, _, data) = heap.strides.as_ref().expect("mapped view metadata");
        let entry = |index: usize| {
            assert!(index <= heap.count as usize + 1);
            unsafe {
                ((*data as *const u8).add(VIEW_ADDRESSES_OFFSET as usize) as *const u64)
                    .add(index).read_volatile()
            }
        };
        let record = |view| {
            let [i, generation] = crate::descriptor::words_for(view);
            [VIEW_TAG, i, generation]
        };
        let acceleration = |address: u64| {
            let mut desc = [0; 10];
            desc[1] = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
            desc[4] = address as u32;
            desc[5] = (address >> 32) as u32;
            record(View::Shader(0, Some(desc)))
        };
        let address = 0x0000_0012_3456_7800;
        let structure = acceleration(address);
        let constant = record(View::Constant(0x0000_0010_4321_0000, 256));
        let empty = [0u32; 3];
        assert_eq!([entry(0), entry(1), entry(2), entry(3)], [2, 0, 0, 0]);
        heap.mirror(1, structure.as_ptr() as u64, false);
        assert_eq!(entry(2), address);

        heap.copied_view_address(1, constant.as_ptr() as u64);
        assert_eq!(entry(2), 0x0000_0010_4321_0000);
        heap.mirror(1, structure.as_ptr() as u64, false);
        assert_eq!(entry(2), address);
        heap.mirror(1, empty.as_ptr() as u64, false);
        assert_eq!(entry(2), 0);

        let mut resource = [0; 14];
        resource[0] = 1;
        let mut desc = [0; 16];
        desc[1] = 1;
        desc[4] = 3;
        desc[7] = 16;
        desc[10] = address as u32;
        desc[11] = (address >> 32) as u32;
        let placed = record(View::Placed(false, resource, desc));
        heap.copied_view_address(0, placed.as_ptr() as u64);
        assert_eq!(entry(1), address + 48);
        assert!(!heap.shows_none(0));
        heap.mirror(0, empty.as_ptr() as u64, false);
        assert!(heap.shows_none(0));
        assert_eq!([entry(1), entry(2), entry(3)], [0, 0, 0]);
    }

    #[test]
    fn copied_view_address_sync_matches_view_address_across_placed_and_constant_views() {
        let record = |view| {
            let [i, generation] = crate::descriptor::words_for(view);
            [VIEW_TAG, i, generation]
        };
        let base = 0x0000_0012_3456_7000u64;

        let mut buf_res = [0u32; 14];
        buf_res[0] = 1;
        let mut srv_desc = [0u32; 16];
        srv_desc[1] = 1;
        srv_desc[4] = 5;
        srv_desc[7] = 16;
        srv_desc[10] = base as u32;
        srv_desc[11] = (base >> 32) as u32;
        let placed_srv = record(View::Placed(false, buf_res, srv_desc));
        assert_eq!(crate::descriptor::view_address_at(placed_srv[1], placed_srv[2]), base + 80);

        let mut uav_desc = [0u32; 16];
        uav_desc[1] = 1;
        uav_desc[2] = 7;
        uav_desc[5] = 32;
        uav_desc[10] = base as u32;
        uav_desc[11] = (base >> 32) as u32;
        let placed_uav = record(View::Placed(true, buf_res, uav_desc));
        assert_eq!(crate::descriptor::view_address_at(placed_uav[1], placed_uav[2]), base + 224);

        let mut tex_res = [0u32; 14];
        tex_res[0] = 3;
        let mut tex_desc = [0u32; 16];
        tex_desc[1] = 4;
        tex_desc[10] = base as u32;
        tex_desc[11] = (base >> 32) as u32;
        let placed_tex = record(View::Placed(false, tex_res, tex_desc));
        assert_eq!(crate::descriptor::view_address_at(placed_tex[1], placed_tex[2]), 0);

        let mut rt_desc = [0u32; 16];
        rt_desc[1] = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
        let rt_addr = 0x0000_0024_68AC_F000u64;
        rt_desc[4] = rt_addr as u32;
        rt_desc[5] = (rt_addr >> 32) as u32;
        let placed_rt = record(View::Placed(false, tex_res, rt_desc));
        assert_eq!(crate::descriptor::view_address_at(placed_rt[1], placed_rt[2]), rt_addr);

        let constant = record(View::Constant(0x0000_0010_4321_0000, 256));
        assert_eq!(crate::descriptor::view_address_at(constant[1], constant[2]), 0x0000_0010_4321_0000);

        let Some(heap) = HostHeap::new(false, 2) else { return };
        let (_, _, data) = heap.strides.as_ref().expect("mapped view metadata");
        let entry = |index: usize| unsafe {
            ((*data as *const u8).add(VIEW_ADDRESSES_OFFSET as usize) as *const u64)
                .add(index)
                .read_volatile()
        };

        heap.copied_view_address_sync(0, placed_tex.as_ptr() as u64, placed_tex, true);
        assert_eq!(entry(1), 0);
        assert!(!heap.addressed.contains(0));

        heap.copied_view_address_sync(0, placed_srv.as_ptr() as u64, placed_srv, true);
        assert_eq!(entry(1), base + 80);
        assert!(heap.addressed.contains(0));

        heap.quick_is(0, u64::from(placed_srv[2]) << 32 | u64::from(placed_srv[1]));
        heap.copied_view_address_sync(0, placed_srv.as_ptr() as u64, placed_srv, true);
        assert_eq!(heap.quick[0].load(Ordering::Acquire), u64::from(placed_srv[2]) << 32 | u64::from(placed_srv[1]));

        heap.copied_view_address_sync(0, placed_tex.as_ptr() as u64, placed_tex, true);
        assert_eq!(entry(1), 0);
        assert!(!heap.addressed.contains(0));
        assert_eq!(heap.quick[0].load(Ordering::Acquire), 0);
    }

    #[test]
    fn dynamic_slots_populate_and_clear_stride_table() {
        use leila_shader::emit::{VIEW_INTEGER, VIEW_SIGNED};
        let Some(heap) = HostHeap::new(false, 4) else {
            return;
        };
        let Some((_, _, data)) = heap.strides else {
            panic!("view heap should allocate strides table");
        };
        let read_stride = |slot: u32| -> u32 {
            unsafe { *(data as *const u32).add(slot as usize) }
        };
        let memory = vec![0u64; 1 << 11];
        let addr = (memory.as_ptr() as u64).next_multiple_of(4096);
        let placed_typed = |uav: bool, dxgi_fmt: u32, elems: u32| {
            let resource: [u32; 14] = [1, 0, 0, 0, 4096, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
            let mut desc = [0u32; 16];
            let words = if uav {
                [dxgi_fmt, 1, 0, 0, elems, 0, 0, 0, 0, 0]
            } else {
                [dxgi_fmt, 1, 5768, 0, 0, 0, elems, 0, 0, 0]
            };
            desc[..10].copy_from_slice(&words);
            (desc[10], desc[11]) = (addr as u32, (addr >> 32) as u32);
            View::Placed(uav, resource, desc)
        };

        let s0 = heap.dynamic(4).unwrap();
        let u16x4 = placed_typed(true, 12, 64);
        heap.make_at(s0, &u16x4);
        assert_eq!(read_stride(s0), 8 | VIEW_INTEGER);

        let s16 = placed_typed(false, 59, 64);
        heap.make_at(s0 + 1, &s16);
        assert_eq!(read_stride(s0 + 1), 2 | VIEW_INTEGER | VIEW_SIGNED);

        let f16x4 = placed_typed(true, 10, 64);
        heap.make_at(s0 + 2, &f16x4);
        assert_eq!(read_stride(s0 + 2), 8);

        heap.make_null(s0);
        assert_eq!(read_stride(s0), 0);
        heap.null_raw_at(s0 + 1);
        assert_eq!(read_stride(s0 + 1), 0);
        heap.null_raw_uav_at(s0 + 2);
        assert_eq!(read_stride(s0 + 2), 0);

        let mut slot_mem = [0u32; 8];
        crate::descriptor::record(slot_mem.as_mut_ptr() as u64, u16x4);
        let rec = [slot_mem[0], slot_mem[1], slot_mem[2]];
        assert!(heap.make_listed(0x1234, rec, s0).is_some());
        assert_eq!(read_stride(s0), 8 | VIEW_INTEGER);
        heap.make_null(s0 + 3);
        assert_eq!(read_stride(s0 + 3), 0);
        assert!(heap.make_listed(0x1234, rec, s0 + 3).is_some());
        assert_eq!(read_stride(s0 + 3), 8 | VIEW_INTEGER);
    }

    #[test]
    fn unaligned_dynamic_views_publish_and_replace_their_remainder() {
        let Some(heap) = HostHeap::new(false, 4) else { return };
        let Some((_, _, data)) = heap.strides else { panic!("no stride table") };
        let read = |slot: u32| -> u32 {
            unsafe { (data as *const u32).add(slot as usize).read_volatile() }
        };
        let memory = vec![0u64; 1 << 11];
        let addr = (memory.as_ptr() as u64).next_multiple_of(4096);
        let resource = [1, 0, 0, 0, 4096, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
        let slot = heap.dynamic(2).unwrap();
        for stride in [4, 8, 12, 24, 36, 68, 16, 4] {
            for write in [false, true] {
                let mut desc = [0; 16];
                let words = if write { [0, 1, 1, 0, 2, stride, 0, 0, 0, 0] }
                    else { [0, 1, 5768, 0, 1, 0, 2, stride, 0, 0] };
                desc[..10].copy_from_slice(&words);
                (desc[10], desc[11]) = (addr as u32, (addr >> 32) as u32);
                let view = View::Placed(write, resource, desc);
                let mut raw = [0u32; 8];
                crate::descriptor::record(raw.as_mut_ptr() as u64, view.clone());
                heap.make_at(slot, &view);
                assert!(heap.make_listed(1234, [raw[0], raw[1], raw[2]], slot + 1).is_some());
                let bias = if leila_shader::emit::view_start_remainder() { stride & 15 } else { 0 };
                let expected = stride | (bias << leila_shader::emit::VIEW_START_SHIFT);
                assert_eq!((read(slot), read(slot + 1)), (expected, expected));
            }
        }
        heap.make_null(slot);
        assert_eq!(read(slot), 0);
    }

    #[test]
    fn dynamic_slots_for_portable_and_uncapped_hosts() {
        let nvidia_null = PORTABLE_VIEWS - 1;
        assert_eq!(dynamic_slots_for(1_000_000, nvidia_null, None), (PORTABLE_DYNAMIC_DEFAULT, false));
        assert_eq!(dynamic_slots_for(1_048_576, nvidia_null, None), (PORTABLE_DYNAMIC_DEFAULT, false));
        assert_eq!(dynamic_slots_for(1_000_000, nvidia_null, Some(393_216)), (393_216, false));
        assert_eq!(dynamic_slots_for(1_000_000, nvidia_null, Some(524_288)), (524_288, false));
        assert_eq!(
            dynamic_slots_for(1_000_000, nvidia_null, Some(900_000)),
            (PORTABLE_DYNAMIC_CAP, true)
        );
        assert_eq!(dynamic_slots_for(600_000, nvidia_null, None), (399_998, false));
        assert_eq!(dynamic_slots_for(4, nvidia_null, None), (PORTABLE_DYNAMIC_CAP, false));

        let amd_null = UNCAPPED_VIEWS - 1;
        assert_eq!(dynamic_slots_for(1_000_000, amd_null, None), (DYNAMIC << 2, false));
        assert_eq!(dynamic_slots_for(1_000_000, amd_null, Some(524_288)), (524_288, false));

        assert_eq!(dynamic_slots_for(4, 0, None), (DYNAMIC, false));
        assert_eq!(dynamic_slots_for(4, 0, Some(393_216)), (393_216, false));
    }

    #[test]
    fn host_heap_honors_dynamic_slots_within_portable_views_cap() {
        let nvidia_null = PORTABLE_VIEWS - 1;
        let Some(default_heap) = HostHeap::new_with(false, 1_000_000, Some(nvidia_null), None)
        else {
            return;
        };
        assert_eq!(unsafe { default_heap.heap.GetDesc().NumDescriptors }, PORTABLE_VIEWS);
        assert_eq!(default_heap.dynamic, PORTABLE_DYNAMIC_DEFAULT);
        assert_eq!(default_heap.count, nvidia_null - PORTABLE_DYNAMIC_DEFAULT);

        let raised = HostHeap::new_with(false, 1_000_000, Some(nvidia_null), Some(393_216))
            .expect("PORTABLE_VIEWS heap with 393,216 dynamic slots");
        assert_eq!(unsafe { raised.heap.GetDesc().NumDescriptors }, PORTABLE_VIEWS);
        assert_eq!(raised.dynamic, 393_216);
        assert_eq!(raised.count, nvidia_null - 393_216);
        assert_eq!(raised.dynamic(393_216), Some(raised.count));
        assert_eq!(raised.dynamic(1), None);

        let capped = HostHeap::new_with(false, 1_000_000, Some(nvidia_null), Some(900_000))
            .expect("PORTABLE_VIEWS heap with capped dynamic slots");
        assert_eq!(capped.dynamic, PORTABLE_DYNAMIC_CAP);
        assert_eq!(capped.count, nvidia_null - PORTABLE_DYNAMIC_CAP);
        assert_eq!(capped.dynamic(PORTABLE_DYNAMIC_CAP), Some(capped.count));
    }

    #[test]
    fn host_heap_new_honors_env_dynamic_slots_on_host_device() {
        const CHILD: &str = "LEILA_TEST_DYNAMIC_SLOTS_CHILD";
        if std::env::var_os(CHILD).is_some() {
            if let Some(heap) = HostHeap::new(false, 1_000_000) {
                println!("\nheap-dynamic={} heap-count={}", heap.dynamic, heap.count);
            } else {
                println!("\nheap-none");
            }
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "host_heap_new_honors_env_dynamic_slots_on_host_device",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .env("LEILA_DYNAMIC_SLOTS", "393216")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        if stdout.contains("heap-none") {
            return;
        }
        let stats = stdout
            .split_once("heap-dynamic=")
            .map(|(_, rest)| rest.lines().next().unwrap_or(rest))
            .unwrap_or_else(|| panic!("child output missing heap stats: {stdout}"));
        assert!(
            stats.starts_with("393216 "),
            "HostHeap::new ignored LEILA_DYNAMIC_SLOTS=393216: heap-dynamic={stats}"
        );
    }

    #[test]
    fn raw_view_clamp_bounds_srv_and_uav_on_hardware_and_warp() {
        use crate::host::transition;
        use crate::indirect::tests::WarpHarness;
        use windows::core::{Interface, s};

        const SHADER: &str = r#"
#define RS "DescriptorTable(SRV(t0), UAV(u0), UAV(u1))"
ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);
RWByteAddressBuffer out_buf : register(u1);
[RootSignature(RS)]
[numthreads(4, 1, 1)]
void main(uint3 tid : SV_DispatchThreadID) {
    uint i = tid.x;
    out_buf.Store(i * 4, src.Load(i * 4));
    dst.Store(i * 4, 0x11111111u * (i + 1));
}
"#;
        let debug = cfg!(feature = "diagnostics") && crate::switch::on("LEILA_D3D12_DEBUG");
        if debug {
            let _ = host();
        }
        let code = crate::host::compile(SHADER, s!("main"), s!("cs_5_1"))
            .expect("raw clamp test shader compiles");

        let mut ran = 0;
        for (label, software) in [("hardware", false), ("warp", true)] {
            let Some(mut harness) = WarpHarness::on(software) else {
                eprintln!("no {label} D3D12 device; skipped");
                continue;
            };
            unsafe {
                if let Ok(queue) = harness.device.cast::<ID3D12InfoQueue>() {
                    queue.ClearStoredMessages();
                }
                let root: ID3D12RootSignature =
                    harness.device.CreateRootSignature(0, &code).unwrap();
                let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&Some(root.clone())),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                };
                let pso: ID3D12PipelineState =
                    harness.device.CreateComputePipelineState(&pso_desc).unwrap();

                let make_buf = |heap_type, width, flags, state| -> ID3D12Resource {
                    let mut res: Option<ID3D12Resource> = None;
                    harness
                        .device
                        .CreateCommittedResource(
                            &D3D12_HEAP_PROPERTIES {
                                Type: heap_type,
                                ..Default::default()
                            },
                            D3D12_HEAP_FLAG_NONE,
                            &D3D12_RESOURCE_DESC {
                                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                                Width: width,
                                Height: 1,
                                DepthOrArraySize: 1,
                                MipLevels: 1,
                                SampleDesc: DXGI_SAMPLE_DESC {
                                    Count: 1,
                                    Quality: 0,
                                },
                                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                                Flags: flags,
                                ..Default::default()
                            },
                            state,
                            None,
                            &mut res,
                        )
                        .unwrap();
                    res.unwrap()
                };

                let src_buf = make_buf(
                    D3D12_HEAP_TYPE_DEFAULT,
                    100,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );
                let dst_buf = make_buf(
                    D3D12_HEAP_TYPE_DEFAULT,
                    100,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );
                let out_buf = make_buf(
                    D3D12_HEAP_TYPE_DEFAULT,
                    64,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                );
                let upload_src = make_buf(
                    D3D12_HEAP_TYPE_UPLOAD,
                    256,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                );
                let upload_dst = make_buf(
                    D3D12_HEAP_TYPE_UPLOAD,
                    256,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                );
                let readback = make_buf(
                    D3D12_HEAP_TYPE_READBACK,
                    256,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );

                let mut up_src_ptr = std::ptr::null_mut();
                upload_src.Map(0, None, Some(&mut up_src_ptr)).unwrap();
                let mut up_dst_ptr = std::ptr::null_mut();
                upload_dst.Map(0, None, Some(&mut up_dst_ptr)).unwrap();
                for i in 0..25u32 {
                    up_src_ptr.cast::<u32>().add(i as usize).write(0xAAAA_0000 + i);
                    up_dst_ptr.cast::<u32>().add(i as usize).write(0x5555_0000 + i);
                }

                let heap: ID3D12DescriptorHeap = harness
                    .device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 3,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .unwrap();
                let step = harness
                    .device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                    as usize;
                let cpu0 = heap.GetCPUDescriptorHandleForHeapStart();
                let cpu_at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: cpu0.ptr + i * step,
                };

                harness.list.CopyBufferRegion(&src_buf, 0, &upload_src, 0, 100);
                crate::barstat::rb(&harness.list, &[transition(
                    &src_buf,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
                harness.submit_and_wait();

                let out_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 0,
                            NumElements: 16,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                harness.device.CreateUnorderedAccessView(
                    &out_buf,
                    None::<&ID3D12Resource>,
                    Some(&out_uav),
                    cpu_at(2),
                );

                let cases: &[(&str, u64, u64, [u32; 4], &[(usize, u32)])] = &[
                    (
                        "shortened_tail",
                        96,
                        16,
                        [0xAAAA_0018, 0, 0, 0],
                        &[(24, 0x1111_1111)],
                    ),
                    ("past_end", 112, 16, [0, 0, 0, 0], &[]),
                    ("unaligned", 4, 16, [0, 0, 0, 0], &[]),
                    (
                        "in_bounds",
                        16,
                        16,
                        [0xAAAA_0004, 0xAAAA_0005, 0xAAAA_0006, 0xAAAA_0007],
                        &[
                            (4, 0x1111_1111),
                            (5, 0x2222_2222),
                            (6, 0x3333_3333),
                            (7, 0x4444_4444),
                        ],
                    ),
                ];

                let local_srv_counts = [const { AtomicU64::new(0) }; 4];
                let local_uav_counts = [const { AtomicU64::new(0) }; 4];

                for &(case_name, offset, len, want_read, want_writes) in cases {
                    match raw_view_range(&src_buf, offset, len, &local_srv_counts) {
                        Some(r) => {
                            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                                Format: DXGI_FORMAT_R32_TYPELESS,
                                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                    Buffer: D3D12_BUFFER_SRV {
                                        FirstElement: r.first,
                                        NumElements: r.elements,
                                        StructureByteStride: 0,
                                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                                    },
                                },
                            };
                            harness
                                .device
                                .CreateShaderResourceView(&src_buf, Some(&desc), cpu_at(0));
                        }
                        None => {
                            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                                Format: DXGI_FORMAT_R32_TYPELESS,
                                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                    Buffer: D3D12_BUFFER_SRV {
                                        NumElements: 1,
                                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                                        ..Default::default()
                                    },
                                },
                            };
                            harness.device.CreateShaderResourceView(
                                None::<&ID3D12Resource>,
                                Some(&desc),
                                cpu_at(0),
                            );
                        }
                    }
                    match raw_view_range(&dst_buf, offset, len, &local_uav_counts) {
                        Some(r) => {
                            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                                Format: DXGI_FORMAT_R32_TYPELESS,
                                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                    Buffer: D3D12_BUFFER_UAV {
                                        FirstElement: r.first,
                                        NumElements: r.elements,
                                        StructureByteStride: 0,
                                        CounterOffsetInBytes: 0,
                                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                                    },
                                },
                            };
                            harness.device.CreateUnorderedAccessView(
                                &dst_buf,
                                None::<&ID3D12Resource>,
                                Some(&desc),
                                cpu_at(1),
                            );
                        }
                        None => {
                            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                                Format: DXGI_FORMAT_R32_TYPELESS,
                                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                    Buffer: D3D12_BUFFER_UAV {
                                        NumElements: 1,
                                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                                        ..Default::default()
                                    },
                                },
                            };
                            harness.device.CreateUnorderedAccessView(
                                None::<&ID3D12Resource>,
                                None::<&ID3D12Resource>,
                                Some(&desc),
                                cpu_at(1),
                            );
                        }
                    }

                    harness.list.CopyBufferRegion(&dst_buf, 0, &upload_dst, 0, 100);
                    crate::barstat::rb(&harness.list, &[transition(
                        &dst_buf,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    )]);

                    harness.list.SetDescriptorHeaps(&[Some(heap.clone())]);
                    harness.list.SetComputeRootSignature(&root);
                    harness.list.SetPipelineState(&pso);
                    harness.list.SetComputeRootDescriptorTable(
                        0,
                        heap.GetGPUDescriptorHandleForHeapStart(),
                    );
                    harness.list.Dispatch(1, 1, 1);

                    crate::barstat::rb(&harness.list, &[
                        transition(
                            &out_buf,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                        ),
                        transition(
                            &dst_buf,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                        ),
                    ]);
                    harness.list.CopyBufferRegion(&readback, 0, &out_buf, 0, 16);
                    harness.list.CopyBufferRegion(&readback, 16, &dst_buf, 0, 100);
                    crate::barstat::rb(&harness.list, &[
                        transition(
                            &out_buf,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        ),
                        transition(
                            &dst_buf,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        ),
                    ]);
                    harness.submit_and_wait();

                    let mut rb_ptr = std::ptr::null_mut();
                    readback.Map(0, None, Some(&mut rb_ptr)).unwrap();
                    let got_read = std::slice::from_raw_parts(rb_ptr.cast::<u32>(), 4);
                    assert_eq!(got_read, want_read, "{label} {case_name}: SRV read mismatch");
                    let got_dst = std::slice::from_raw_parts(rb_ptr.cast::<u32>().add(4), 25);
                    for (idx, &val) in got_dst.iter().enumerate() {
                        let expected = want_writes
                            .iter()
                            .find(|&&(w_idx, _)| w_idx == idx)
                            .map_or(0x5555_0000 + idx as u32, |&(_, w_val)| w_val);
                        assert_eq!(val, expected, "{label} {case_name}: dst dword {idx} mismatch");
                    }
                    readback.Unmap(0, None);
                }

                assert_eq!(
                    local_srv_counts.each_ref().map(|c| c.load(Ordering::Relaxed)),
                    [1, 1, 0, 1],
                    "{label}: SRV clamp counts"
                );
                assert_eq!(
                    local_uav_counts.each_ref().map(|c| c.load(Ordering::Relaxed)),
                    [1, 1, 0, 1],
                    "{label}: UAV clamp counts"
                );

                if let Ok(queue) = harness.device.cast::<ID3D12InfoQueue>() {
                    let mut severities = [
                        D3D12_MESSAGE_SEVERITY_CORRUPTION,
                        D3D12_MESSAGE_SEVERITY_ERROR,
                    ];
                    let filter = D3D12_INFO_QUEUE_FILTER {
                        AllowList: D3D12_INFO_QUEUE_FILTER_DESC {
                            NumSeverities: severities.len() as u32,
                            pSeverityList: severities.as_mut_ptr(),
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    queue.PushRetrievalFilter(&filter).unwrap();
                    assert_eq!(
                        queue.GetNumStoredMessagesAllowedByRetrievalFilter(),
                        0,
                        "{label}: D3D12 debug layer errors"
                    );
                    queue.PopRetrievalFilter();
                } else {
                    assert!(
                        !debug,
                        "{label}: expected D3D12 info queue under LEILA_D3D12_DEBUG=1"
                    );
                }
            }
            ran += 1;
        }
        assert!(ran > 0, "no D3D12 device available for raw view clamp test");

        if let (Some(h), Some(host_dev)) = (HostHeap::new(false, 4), host())
            && let Some(buf) = host_dev.uav_buffer(100)
        {
            let before = raw_view_counts();
            let slot = h.dynamic(2).expect("two dynamic slots");
            for (off, len) in [(112, 16), (96, 16), (0, 1), (4, 16)] {
                h.raw_at(slot, &buf, off, len);
                h.raw_uav_at(slot + 1, &buf, off, len);
            }
            let after = raw_view_counts();
            for kind in 0..2 {
                for cut in 0..4 {
                    assert!(
                        after[kind][cut] > before[kind][cut],
                        "raw_view_counts()[{kind}][{cut}] did not increment: before={before:?} after={after:?}"
                    );
                }
            }
            h.release(h.id(), slot, 2, true);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Listed {
    pub(crate) kind: Option<leila_shader::native::ResourceType>,
    pub(crate) texture: bool,
    pub(crate) ready: (u64, usize, bool),
    pub(crate) tabled: Option<(u32, bool)>,
    pub(crate) ready_recording: u64,
}

struct ListView {
    view: View,
    at: u32,
    twin: bool,
    stride_word: u32,
    kept: Kept,
    listed: Listed,
    shadow_gen: u64,
    buf_copy: Option<CachedBufCopy>,
}

struct ListViews {
    recording: u64,
    frame: u64,
    shadow_gen: u64,
    heap: ID3D12DescriptorHeap,
    step: usize,
    start: usize,
    made: std::collections::HashMap<[u32; 3], ListView, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
}

impl ListViews {
    const SLOTS: u32 = 32768;

    fn new() -> Option<ListViews> {
        let host = host()?;
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: Self::SLOTS,
                    ..Default::default()
                })
                .ok()?;
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            LIST_VIEW_SLOTS.with(|range| range.set((start, start + Self::SLOTS as usize * step)));
            Some(ListViews { recording: 0, frame: u64::MAX, shadow_gen: 0, heap, step, start, made: Default::default() })
        }
    }

    fn slot(&self, i: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(i < Self::SLOTS && !windows::core::Interface::as_raw(&self.heap).is_null());
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.start + i as usize * self.step }
    }
}

thread_local! {
    static LIST_VIEWS: std::cell::RefCell<Option<ListViews>> = const { std::cell::RefCell::new(None) };
    static LIST_VIEW_SLOTS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

pub(crate) fn listed_view(recording: u64, words: [u32; 3]) -> Option<View> {
    LIST_VIEWS.with(|views| {
        let views = views.borrow();
        let views = views.as_ref().filter(|v| list_views_frame() || v.recording == recording)?;
        views.made.get(&words).map(|m| m.view.clone())
    })
}

pub(crate) fn note_listed(recording: u64, words: [u32; 3], listed: Listed) {
    LIST_VIEWS.with(|views| {
        if let Some(views) = views.borrow_mut().as_mut().filter(|v| list_views_frame() || v.recording == recording)
            && let Some(made) = views.made.get_mut(&words)
        {
            made.listed = listed;
        }
    });
}

pub(crate) fn list_views() -> bool {
    crate::toggled!("LEILA_LIST_VIEWS")
}

#[cfg(test)]
mod zero_alloc_tests {
    use super::*;

    #[test]
    fn a_dynamic_slot_showing_a_texture_still_blocks_its_eviction() {
        use windows::core::Interface;

        let Some(h) = host() else {
            return;
        };
        let Some(heap) = HostHeap::new(false, 4) else {
            return;
        };
        let s0 = heap.dynamic(1).unwrap();
        assert!(s0 >= heap.count, "a dynamic slot lies past the title's");
        assert_eq!(heap.made.get(s0), None, "and has no Made key");
        let (buf, _) = h.upload_buffer(256).expect("upload buffer");
        let raw = buf.as_raw() as usize;
        heap.keep_ref(s0, Some(&buf));
        let found = heap.slots_showing(&std::collections::HashSet::from([raw]), 0, 0);
        assert_eq!(found.len(), 1, "the dynamic slot is reported");
        let (index, shown, key, ok, _, indexed) = found[0];
        assert_eq!((index, shown, key), (s0, raw, 0));
        assert!(!ok && !indexed, "neither made again by a draw nor picked by index: blocked");
        heap.keep_ref(s0, None);
    }

    #[test]
    fn keep_ref_skips_clone_on_identity_and_retires_on_replacement() {
        use windows::core::Interface;

        let Some(h) = host() else {
            return;
        };
        let Some(heap) = HostHeap::new(false, 4) else {
            return;
        };
        let s0 = heap.dynamic(1).unwrap();
        let (buf_a, _) = h.upload_buffer(256).expect("upload buffer A");
        let (buf_b, _) = h.upload_buffer(256).expect("upload buffer B");

        assert_eq!(crate::host::references(&buf_a), 1);
        assert_eq!(crate::host::references(&buf_b), 1);

        heap.keep_ref(s0, Some(&buf_a));
        assert_eq!(crate::host::references(&buf_a), 2);
        assert_eq!(
            heap.kept_in(s0).as_ref().map(Interface::as_raw),
            Some(buf_a.as_raw())
        );
        #[cfg(feature = "diagnostics")]
        assert_eq!(heap.shows(s0, &buf_a), Some(true));

        for _ in 0..16 {
            heap.keep_ref(s0, Some(&buf_a));
        }
        assert_eq!(crate::host::references(&buf_a), 2);
        assert_eq!(
            heap.kept_in(s0).as_ref().map(Interface::as_raw),
            Some(buf_a.as_raw())
        );

        heap.keep_ref(s0, Some(&buf_b));
        assert_eq!(
            heap.kept_in(s0).as_ref().map(Interface::as_raw),
            Some(buf_b.as_raw())
        );
        assert_eq!(crate::host::references(&buf_b), 2);
        assert!(matches!(crate::host::references(&buf_a), 1 | 2));
        #[cfg(feature = "diagnostics")]
        {
            assert_eq!(heap.shows(s0, &buf_b), Some(true));
            assert_eq!(heap.shows(s0, &buf_a), Some(false));
        }

        heap.keep_ref(s0, None);
        assert!(heap.kept_in(s0).is_none());
        heap.keep_ref(s0, None);
        assert!(heap.kept_in(s0).is_none());
        assert!(matches!(crate::host::references(&buf_b), 1 | 2));

        heap.release(heap.id(), s0, 1, true);
    }
}

#[cfg(test)]
mod bake_flip_tests {
    use super::*;

    #[test]
    fn stale_show_later_keeps_the_replacement_and_the_upload_key() {
        use crate::descriptor::{HEAP_IIDS, HeapDesc, Placement, SHADER_VISIBLE, VIEWS_KIND, create_heap, release};
        use crate::object::{S_OK, This};

        #[repr(C)]
        struct Extended(HeapDesc, Placement);

        struct TitleHeap(This);
        impl Drop for TitleHeap {
            fn drop(&mut self) {
                release(self.0);
            }
        }

        let (Some(device), Some(host_heap)) = (host(), HostHeap::new_with(false, 1, Some(15), None)) else {
            eprintln!("no host adapter or descriptor heap; skipped");
            return;
        };
        let extended = Extended(
            HeapDesc { kind: VIEWS_KIND, count: 1, flags: SHADER_VISIBLE, nodes: 1 },
            Placement { address: 0, size: 0 },
        );
        let mut raw = std::ptr::null();
        assert_eq!(create_heap(std::ptr::null(), &extended.0, &HEAP_IIDS[0], &mut raw), S_OK);
        let title = TitleHeap(raw);
        let guest = crate::descriptor::heap(title.0);
        let index = 0;
        let handle = guest.handle(index).expect("registered descriptor slot");

        let view = |address: u32| {
            let mut desc = [0; 16];
            (desc[0], desc[1], desc[2], desc[5], desc[10]) = (98, 4, 5768, 1, address);
            View::Placed(false, [3, 0, 0, 0, 64, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0], desc)
        };
        crate::descriptor::record(handle, view(0x10000));
        assert_eq!(crate::descriptor::view(handle), Some(view(0x10000)));
        let (_, uploaded) = host_heap.prepare_texture_slot(index, handle).expect("first placed view");
        crate::descriptor::record(handle, view(0x20000));
        assert_eq!(crate::descriptor::view(handle), Some(view(0x20000)));
        let (_, replacement) = host_heap.prepare_texture_slot(index, handle).expect("replacement placed view");
        assert_ne!(uploaded, replacement);

        assert!(guest.host.set(Some(host_heap)).is_ok());
        let heap = guest.host().expect("test host heap");
        let list = device.new_list().expect("host list for a deferred flip");
        let owner = std::ptr::from_ref(heap) as usize;
        let list_address = std::ptr::from_ref(&list) as usize;
        let pending_flip = || {
            let pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            pending.iter().find(|p| p.origin.0 == list_address && p.flip.heap == owner && p.flip.index == index)
                .map(|p| (p.id, p.flip.key))
        };

        assert_eq!(heap.made.get(index), Some(0));
        heap.texture_slot_show_after(&list, index, handle, uploaded);
        assert_eq!(pending_flip(), None);
        {
            let _made = heap.made.lock(index);
            heap.made.set(index, replacement);
            heap.quick_is(index, replacement);
        }
        heap.texture_slot_show_after(&list, index, handle, uploaded);
        assert_eq!(heap.made.get(index), Some(replacement));
        assert_eq!(heap.quick[index as usize].load(Ordering::Acquire), replacement);
        assert_eq!(pending_flip(), None);

        heap.texture_slot_flip(&list, index, handle, uploaded);
        let (id, key) = pending_flip().expect("pending upload flip");
        assert_eq!(key, uploaded);
        let landed = take_pending_list_flip(id).expect("upload flip");
        FLIPS.lock().unwrap_or_else(|e| e.into_inner()).push(landed);
        assert_eq!(heap.texture_slots_flip(), 0);
        assert_eq!(heap.made.get(index), Some(replacement));
    }

    #[test]
    fn pending_list_flips_promote_once_and_clean_up() {
        let heap = 0xdead_beefusize;
        let id1 = NEXT_PENDING_FLIP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id2 = NEXT_PENDING_FLIP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            pending.push(PendingListFlip {
                id: id1,
                origin: (1, 1),
                flip: Flip { after: 0, heap, index: 7, handle: 0, key: 11, late: Some(1), force: false },
            });
            pending.push(PendingListFlip {
                id: id2,
                origin: (2, 1),
                flip: Flip { after: 0, heap, index: 8, handle: 0, key: 12, late: Some(1), force: false },
            });
            PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
        }
        let taken = take_pending_list_flip(id1).expect("id1 should be present");
        assert_eq!(taken.index, 7);
        assert!(take_pending_list_flip(id1).is_none(), "second take must be a no-op");
        remove_pending_list_flip(id2);
        assert!(take_pending_list_flip(id2).is_none(), "removed entry must be gone");
    }

    #[test]
    fn deferred_flip_closure_keeps_pending_entry_alive_until_called_or_dropped() {
        let heap = 0xcafe_babeusize;
        let id1 = NEXT_PENDING_FLIP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id2 = NEXT_PENDING_FLIP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            for (id, idx) in [(id1, 10), (id2, 11)] {
                pending.push(PendingListFlip {
                    id,
                    origin: (3, 1),
                    flip: Flip { after: 0, heap, index: idx, handle: 0, key: 20, late: Some(1), force: false },
                });
            }
            PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
        }
        struct TestGuard(u64);
        impl TestGuard {
            fn id(&self) -> u64 {
                self.0
            }
        }
        impl Drop for TestGuard {
            fn drop(&mut self) {
                remove_pending_list_flip(self.0);
            }
        }
        let make_cb = |id: u64| -> Box<dyn Fn() -> Option<u32> + Send + 'static> {
            let guard = TestGuard(id);
            Box::new(move || take_pending_list_flip(guard.id()).map(|f| f.index))
        };
        let cb1 = make_cb(id1);
        let cb2 = make_cb(id2);
        assert_eq!(cb1(), Some(10));
        assert_eq!(cb1(), None);
        drop(cb2);
        assert!(take_pending_list_flip(id2).is_none(), "dropping uncalled closure cleans up entry");
    }

    #[test]
    fn a_moved_texture_is_kept_only_with_the_same_ends() {
        let memory: Vec<u8> = (0..64 * 1024u32).map(|i| (i * 31 + i / 4096) as u8).collect();
        let mut moved = memory.clone();
        let mut other = memory.clone();
        moved[20_000] ^= 0xff;
        other[64 * 1024 - 1] ^= 1;
        let all = [memory.as_slice(), moved.as_slice(), other.as_slice()];
        let base = |i: usize| (i as u64 + 1) << 32;
        let read = |at: u64, out: &mut [u8]| {
            let Some(bytes) = all.get(((at >> 32) as usize).wrapping_sub(1)) else {
                return false;
            };
            let offset = (at & 0xffff_ffff) as usize;
            match bytes.get(offset..offset + out.len()) {
                Some(src) => {
                    out.copy_from_slice(src);
                    true
                }
                None => false,
            }
        };
        let len = memory.len() as u64;
        assert!(super::same_ends(base(0), base(1), len, read));
        assert!(!super::same_ends(base(0), base(2), len, read));
        assert!(!super::same_ends(base(0), base(7), len, read));
        assert!(!super::same_ends(0, base(1), len, read));
        assert!(super::same_ends(base(0), base(1), 6000, read));
    }
}

#[cfg(all(test, windows))]
mod audit_regressions {
    use super::*;
    #[test]
    fn audit_shared_copy_table() {
        audit_shared_copy(false);
    }

    #[test]
    fn audit_shared_copy_stale() {
        audit_shared_copy(true);
    }

    fn audit_shared_copy(stale: bool) {
        use crate::descriptor::{
            FUNCTIONS, Heap, HeapDesc, SHADER_HEAPS, SHADER_VISIBLE, VIEW_TAG, mirror_range,
            words_for,
        };
        use crate::object::Object;
        let bytes = vec![0u8; 65536];
        let address = bytes.as_ptr() as u64;
        let view = |width| {
            let mut desc = [0; 16];
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            View::Placed(
                false,
                [3, 0, 0, 0, width, 0, 64, 0x10001, 98, 1, 0, 0x105, 0, 0],
                desc,
            )
        };
        let words = words_for(view(64));
        let mut records = [0u32; 64];
        records[..3].copy_from_slice(&[VIEW_TAG, words[0], words[1]]);
        let start = records.as_ptr() as u64;
        let heap = Box::new(Heap {
            object: Object::new(&FUNCTIONS),
            desc: HeapDesc {
                kind: 0,
                count: 8,
                flags: SHADER_VISIBLE,
                nodes: 0,
            },
            start,
            memory: None,
            host: Default::default(),
            pending: Default::default(),
            written: None,
        });
        let Some(host_heap) = HostHeap::new(false, 8) else {
            return;
        };
        heap.host.set(Some(host_heap)).ok().unwrap();
        SHADER_HEAPS
            .write()
            .unwrap()
            .push((start, start + 256, &*heap as *const Heap as usize));
        let h = heap.host.get().unwrap().as_ref().unwrap();
        std::thread::scope(|s| {
            let second = h.made.lock(1);
            let a = s.spawn(move || mirror_range(start, 2, 32));
            let limit = std::time::Instant::now() + std::time::Duration::from_secs(8);
            let mut reached = false;
            while std::time::Instant::now() < limit {
                if !h.spanned.all(|i| i == 0).is_empty() {
                    reached = true;
                    break;
                }
                std::thread::yield_now();
            }
            if reached {
                drop(h.made.lock(0));
                if stale {
                    let victims = h.note_buffer(2, Some(&view(128)), false);
                    assert!(victims.iter().any(|&(slot, _)| slot == 0));
                    h.unmake_stale(2, victims);
                } else {
                    h.texture_slot_tabled(0, true);
                }
            }
            drop(second);
            a.join().unwrap();
            assert!(reached);
        });
        let order = h.texture_slots_due(u64::MAX, 16).0;
        assert!(
            !order.iter().any(|&(i, _)| i == 0),
            "shared bulk mirror left slot 0 queued: {order:?}"
        );
    }
}

#[cfg(test)]
mod view_limit_tests {
    use super::*;

    #[test]
    fn shader_visible_view_heap_stays_within_device_limit() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::core::Interface;

        unsafe {
            let mut dbg: Option<ID3D12Debug> = None;
            if std::env::var_os("LEILA_TEST_DEBUG_LAYER").is_some_and(|v| v == "1")
                && D3D12GetDebugInterface(&mut dbg).is_ok()
                && let Some(d) = &dbg
            {
                d.EnableDebugLayer();
            }
        }
        let Some((adapter, _, _)) = leila_shader::emit::host::hardware_adapter() else {
            return;
        };
        let mut device: Option<ID3D12Device> = None;
        if unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device) }.is_err() {
            return;
        }
        let Some(device) = device else { return };
        let info = device.cast::<ID3D12InfoQueue>().ok();
        if let Some(q) = &info {
            unsafe { q.ClearStoredMessages() };
        }

        let max = max_shader_visible_views(&device);
        if let Some(limit) = max {
            assert!(limit >= PORTABLE_VIEWS, "unexpected view heap limit {limit}");
            let probe_size = limit.min(2 * RAW_TWINS);
            let made: windows::core::Result<ID3D12DescriptorHeap> = unsafe {
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: probe_size,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
            };
            assert!(made.is_ok(), "heap of {probe_size} views within limit {limit} must succeed");
        }

        probe_view_limit();
        let chosen_null = leila_shader::emit::view_heap_limit();
        let chosen_raw = leila_shader::emit::raw_views();
        let chosen_total = if chosen_raw == 0 { chosen_null + 1 } else { 2 * chosen_raw };
        if let Some(limit) = max {
            assert!(
                chosen_total <= limit,
                "chosen host view heap size {chosen_total} exceeds device limit {limit}"
            );
        }
        let heap = HostHeap::new(false, 1024).expect("host view heap");
        assert!(heap.count() > 0);

        if let Some(q) = &info {
            let mut bad = Vec::new();
            unsafe {
                for i in 0..q.GetNumStoredMessages() {
                    let mut size = 0;
                    if q.GetMessage(i, None, &mut size).is_err() || size == 0 {
                        continue;
                    }
                    let mut buf = vec![0u64; size.div_ceil(8)];
                    let m = buf.as_mut_ptr().cast::<D3D12_MESSAGE>();
                    if q.GetMessage(i, Some(m), &mut size).is_ok()
                        && ((*m).Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0
                            || (*m).ID == D3D12_MESSAGE_ID_CREATE_DESCRIPTOR_HEAP_INVALID_DESC)
                    {
                        let text = std::slice::from_raw_parts((*m).pDescription, (*m).DescriptionByteLength);
                        bad.push(format!("id={} sev={}: {}", (*m).ID.0, (*m).Severity.0, String::from_utf8_lossy(text).trim_end_matches('\0')));
                    }
                }
                q.ClearStoredMessages();
            }
            assert!(bad.is_empty(), "unexpected D3D12 heap validation errors: {bad:?}");
        }
    }
}

thread_local! {
    static FOR_PASS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
