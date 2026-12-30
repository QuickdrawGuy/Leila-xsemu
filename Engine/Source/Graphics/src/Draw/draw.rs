use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use leila_shader::{ResourceType, RootType, UsedResource};

use crate::askwhy::{Ask, Who};
use crate::descriptor::View;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;
use crate::tablefill::Described;

#[derive(Debug, Clone, Default)]
enum Root {
    #[default]
    None,
    Table(u64),
    Constants(Vec<u32>),
    View(u64, u64),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;

thread_local! {
    static STORES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    #[cfg(feature = "diagnostics")]
    static CELLS_READ: std::cell::Cell<(usize, usize, u64)> = const { std::cell::Cell::new((0, 0, 0)) };
    static CAST_USE: std::cell::RefCell<CastUse> = const {
        std::cell::RefCell::new(CastUse {
            written: Vec::new(),
            #[cfg(feature = "diagnostics")]
            read: Vec::new(),
            #[cfg(feature = "diagnostics")]
            both: false,
        })
    };
}

pub(crate) const BAKE_PIXEL_SHADERS: [&str; 12] = [
    "c0a7fe77b1862e10",
    "0d1575a396dfe513",
    "b7cfd8dda91ebb6b",
    "280967ad158cee0b",
    "fcee612943c008e0",
    "d126bcae5d5d8d26",
    "a467d848ace5810d",
    "8992ac65c3b6b5eb",
    "f9b6e2728e0628b0",
    "1b86ffadd1d70850",
    "8919e24c5ce2816a",
    "2a0d503ba0532798",
];

#[derive(Clone, Copy)]
enum Quad {
    Whole,
    Pixels(u32, bool),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Prepare {
    Ready,
    MaskedOut,
    Dropped,
}

#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
enum QuadN {
    Set,
    SetOther,
    ResetUnused,
    UsedSets,
    Pixels0,
    Pixels1,
    Pixels2,
    Pixels3,
    Pixels4,
    Variant,
    Whole,
    Partial,
    Skipped,
    Translated,
    TranslatedFirst,
    TranslatedFirstStores,
    Made,
    MadeStage,
}

#[cfg(feature = "diagnostics")]
static QUAD: [AtomicU64; 18] = [const { AtomicU64::new(0) }; 18];

#[cfg(feature = "diagnostics")]
fn quad_count(n: impl Into<usize>, by: u64) {
    QUAD[n.into()].fetch_add(by, Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
impl From<QuadN> for usize {
    fn from(n: QuadN) -> usize {
        n as usize
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_translated(first: bool, stores: bool) {
    quad_count(QuadN::Translated, 1);
    if first {
        quad_count(QuadN::TranslatedFirst, 1);
        if stores {
            quad_count(QuadN::TranslatedFirstStores, 1);
        }
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_made(stage: bool) {
    quad_count(QuadN::Made, 1);
    if stage {
        quad_count(QuadN::MadeStage, 1);
    }
}

#[cfg(feature = "diagnostics")]
fn quad_value_seen(mask: u64) {
    static SEEN: std::sync::Mutex<Option<crate::host::FastSet<u64>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() < 1024 && seen.insert(mask) {
        let fields = [0, 1, 2, 3].map(|i| format!("{:#06x}", (mask >> (16 * i)) & 0xffff));
        tracing::debug!(
            frame = crate::frame::current(),
            "quad sample mask: first set: {mask:#018x} (by pixel of the quad, x even y even, x odd y even, x even y \
             odd, x odd y odd: {})",
            fields.join(" ")
        );
    }
}

#[cfg(feature = "diagnostics")]
fn quad_report(frames: f64) {
    use QuadN::*;
    let take = |n: QuadN| QUAD[n as usize].swap(0, Ordering::Relaxed) as f64 / frames;
    let [set, other, reset, used] = [Set, SetOther, ResetUnused, UsedSets].map(take);
    let [p0, p1, p2, p3, p4] = [Pixels0, Pixels1, Pixels2, Pixels3, Pixels4].map(take);
    let [variant, whole, partial, skipped] = [Variant, Whole, Partial, Skipped].map(take);
    let total = |n: QuadN| QUAD[n as usize].load(Ordering::Relaxed);
    tracing::debug!(
        "  quad sample mask, per frame: {set:.1} set ({other:.1} not all enabled, {used:.1} of those used by a draw, \
         {reset:.1} put back by a pipeline set before any draw used them); draws with a mask other than their \
         pipeline's: {:.1} by the pixels of the quad enabled: 1 {p1:.1}, 2 {p2:.1}, 3 {p3:.1}, 4 (fewer samples) \
         {p4:.1}, none {p0:.1} (drawn for their stores); {variant:.1} drawn with the variant, {whole:.1} drawn whole \
         (its variant not made yet, or none), {partial:.1} with a pixel of only some of its samples enabled (drawn as \
         all of them); {skipped:.1} draws not recorded (no pixel enabled); since the start: {} pixel programs' \
         variants translated ({} of programs the console depth-tests before they run, {} of those storing through \
         views, which the variant runs for pixels the depth test rejects), {} variant pipelines made ({} given a pixel \
         stage)",
        p0 + p1 + p2 + p3 + p4,
        total(Translated),
        total(TranslatedFirst),
        total(TranslatedFirstStores),
        total(Made),
        total(MadeStage),
    );
}

#[cfg(feature = "diagnostics")]
pub(crate) fn window_report(frames: f64) {
    split_report(frames);
    quad_report(frames);
    let views = UPLOAD_VIEWS[0].swap(0, Ordering::Relaxed);
    let bytes = UPLOAD_VIEWS[1].swap(0, Ordering::Relaxed);
    if views > 0 {
        tracing::debug!(
            "  root views inside a block their list handed out (the list's allocation method): {:.1} a frame, {:.3} MB \
             a frame of blocks shown from the list's upload memory, no copy of title memory",
            views as f64 / frames,
            bytes as f64 / 1e6 / frames,
        );
    }
}

#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewKey {
    Range(u64, u64),
    Texture(usize),
}

#[cfg(feature = "diagnostics")]
impl ViewKey {
    fn meets(&self, other: &ViewKey) -> bool {
        match (self, other) {
            (ViewKey::Range(a, b), ViewKey::Range(c, d)) => a < d && c < b,
            (ViewKey::Texture(a), ViewKey::Texture(b)) => a == b,
            _ => false,
        }
    }
}

#[cfg(feature = "diagnostics")]
struct BoundView {
    key: ViewKey,
    ordering: u64,
    stored: Option<u64>,
}

#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Views {
    list: u64,
    bound: Vec<BoundView>,
    indirect: bool,
    keys: Vec<ViewKey>,
}

#[cfg(feature = "diagnostics")]
impl crate::host::Reuse for Views {
    fn reuse(&mut self) {
        self.list = 0;
        self.bound.reuse();
        self.indirect = false;
        self.keys.reuse();
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires D3D12; two real shader-visible heaps, no title"]
fn every_rebound_stride_table_lives_until_the_list_is_released() {
    let list = crate::host::host().unwrap().new_list().unwrap();
    let heaps = [crate::descriptor::test_view_heap(), crate::descriptor::test_view_heap()];
    let mut state = Box::<State>::default();
    for heap in &heaps {
        state.set_heaps(&[std::ptr::from_ref(heap.as_ref()).cast()]);
        let host = heap.host().unwrap();
        assert_eq!(state.heap_buffers(&list), host.strides_gpu());
    }
    for heap in &heaps {
        assert!(list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
    list.close();
    list.release();
    for heap in &heaps {
        assert!(!list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
    let host_pointers: Vec<usize> = heaps
        .iter()
        .map(|heap| std::ptr::from_ref(heap.host().unwrap()) as usize)
        .collect();
    {
        let mut guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = guard.get_or_insert_with(Default::default);
        for &at in &host_pointers {
            picks.entry(at).or_insert_with(Picks::default);
        }
    }
    drop(heaps);
    let guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
    for &at in &host_pointers {
        assert!(
            !guard.as_ref().is_some_and(|picks| picks.contains_key(&at)),
            "a destroyed heap's picks must go"
        );
    }
}

type RawBinding = (crate::rrraw::state::Token, Option<crate::rrraw::state::BootFrame>);

#[derive(Default)]
pub(crate) struct State {
    hud_radar_group: u8,
    pipeline: usize,
    cached_pipeline: Option<(usize, usize)>,
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    index: IndexView,
    targets: Vec<usize>,
    depth: usize,
    targets_key: u64,
    depth_state: u32,
    targets_noted: Option<((u64, u64), u32)>,
    topology: u32,
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    foveated: crate::vrs::Fovea,
    target_views: Vec<crate::descriptor::RtvRecord>,
    depth_view: Option<crate::descriptor::RtvRecord>,
    viewports: Vec<D3D12_VIEWPORT>,
    viewports_set: bool,
    scissors: Vec<RECT>,
    scissors_set: bool,
    scissors_emptied: bool,
    hud_scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    quad_mask: Option<u64>,
    quad_classed: Option<(usize, Quad)>,
    quad_bits: u32,
    #[cfg(feature = "diagnostics")]
    quad_unused: bool,
    #[cfg(feature = "diagnostics")]
    views: Views,
    raw_binding: Option<Box<RawBinding>>,
    host_pipeline: usize,
    host_depth_bias: Option<[f32; 3]>,
    host_roots: [usize; 2],
    sent: Sent,
    host_heaps: [usize; 2],
    heap_tables: [(u64, [usize; 2], u64); 2],
    windows_waited: u64,
    dynamic: Vec<(usize, u32, u32)>,
    held: Vec<HeldResource>,
    live: crate::descriptor::stage::Live,
    seen: Seen,
    root_uav_slots: crate::host::FastMap<(usize, u64, u64), RootSlot>,
    table_slots: [Vec<SlotTable>; 2],
    persistent: crate::host::FastMap<u32, Box<Built>>,
    built_pool: Vec<Box<Built>>,
    lent: Option<Box<Built>>,
    singles: (usize, Vec<u32>),
    bundles: crate::descriptor::host::BundleRefs,
    root_views: crate::root_srv::Views,
    list_views: crate::host::FastMap<(usize, usize), u32>,
    last_list_view: Option<((usize, usize), u32)>,
    tables_gone: bool,
    upload_blocks: UploadBlocks,
    part: u64,
    scratch: Scratch,
    memo: Memo,
    refreshes: RefreshCache,
    input_vertex: Option<InputKey>,
    input_index: Option<InputKey>,
    input_copies: Vec<(bool, std::sync::Arc<crate::shadow::Shadow>, u64, u64)>,
    entry_cache: EntryCache,
    host_input: HostInputViews,
    recycled_clean: bool,
    kept_list: u64,
    kept_ptrs: crate::host::FastSet<usize>,
    noted_pipelines: crate::host::FastSet<usize>,
    kept_unk: Vec<KeptUnk>,
    borrowed: bool,
    borrowed_bound: bool,
}

#[derive(Default)]
struct Worked {
    seen: Seen,
    table_slots: [Vec<SlotTable>; 2],
    persistent: crate::host::FastMap<u32, Box<Built>>,
    built_pool: Vec<Box<Built>>,
    entry_cache: EntryCache,
    scratch: Scratch,
    kept_ptrs: crate::host::FastSet<usize>,
    noted_pipelines: crate::host::FastSet<usize>,
}

#[derive(Default)]
struct Bound {
    root_views: crate::root_srv::Views,
    sent: Sent,
}

thread_local! {
    static BOUND: std::cell::RefCell<Bound> = std::cell::RefCell::default();
    static WORKED: std::cell::RefCell<Worked> = std::cell::RefCell::default();
}

const WORKED_POOL_MOST: usize = 64;

pub(crate) struct KeptUnk(pub(crate) usize, pub(crate) windows::core::IUnknown);
unsafe impl Send for KeptUnk {}

const ENTRY_CACHE_SETS: usize = 256;
const ENTRY_CACHE_SLOTS: usize = ENTRY_CACHE_SETS * 2;
static ENTRY_CACHE_STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn entry_cache_counted() -> bool {
    crate::cardzones::times()
}

pub(crate) fn entry_cache_stats() -> [u64; 5] {
    ENTRY_CACHE_STATS.each_ref().map(|n| n.load(Ordering::Relaxed))
}

#[derive(Clone, Copy, Default)]
struct EntryCacheSlot {
    record: [u64; 4],
    epoch: u32,
    word: u32,
    buffers: u64,
    textures: u64,
    objects: u64,
    kind: u8,
    own: u8,
    lasts: u8,
    flags: u8,
}

#[derive(Default)]
struct EntryCache {
    list_id: u64,
    live_serial: u64,
    heap_key: usize,
    moved: u64,
    epoch: u32,
    next_way: u8,
    slots: Option<Box<[EntryCacheSlot; ENTRY_CACHE_SLOTS]>>,
}

impl EntryCache {
    #[inline]
    fn hash_set(record: [u64; 4], kind: u8) -> usize {
        let mut h = record[0]
            ^ record[1].rotate_left(13)
            ^ record[2].rotate_left(29)
            ^ record[3].rotate_left(47)
            ^ u64::from(kind).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
        (h as usize) & (ENTRY_CACHE_SETS - 1)
    }

    #[inline]
    fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.epoch = 1;
            if let Some(slots) = self.slots.as_mut() {
                for s in slots.iter_mut() {
                    s.epoch = 0;
                }
            }
        }
        self.list_id = 0;
    }

    #[inline]
    fn sync(&mut self, list_id: u64, live_serial: u64, heap_key: usize, moved: u64) {
        if self.epoch == 0
            || self.list_id != list_id
            || self.live_serial != live_serial
            || self.heap_key != heap_key
            || self.moved != moved
        {
            self.invalidate();
            self.list_id = list_id;
            self.live_serial = live_serial;
            self.heap_key = heap_key;
            self.moved = moved;
        }
    }

    #[inline]
    fn lookup(&self, record: [u64; 4], kind: u8, now: Counts, read: bool) -> Option<(Entry, bool)> {
        let slots = self.slots.as_deref()?;
        let base = Self::hash_set(record, kind) * 2;
        for w in 0..2 {
            let s = &slots[base + w];
            if s.epoch == self.epoch && s.kind == kind && s.record == record {
                let lasts = match s.lasts {
                    1 => Lasts::Opening,
                    2 => Lasts::List,
                    _ => Lasts::Counts,
                };
                let was_owed = (s.flags & 2) != 0;
                let still_ready = match lasts {
                    Lasts::List => true,
                    Lasts::Counts => !was_owed && (s.buffers, s.textures) == (now.buffers, now.textures),
                    Lasts::Opening => !was_owed && s.objects == now.objects,
                };
                if !still_ready && read {
                    return None;
                }
                let own = match s.own {
                    1 => Own::View,
                    2 => Own::Refused,
                    3 => Own::Place,
                    _ => Own::None,
                };
                let was_bytes = (s.flags & 1) != 0;
                return Some((
                    Entry { word: s.word, owed: !still_ready, lasts, own },
                    was_bytes,
                ));
            }
        }
        None
    }

    #[inline]
    fn insert(&mut self, record: [u64; 4], kind: u8, entry: &Entry, was_bytes: bool, now: Counts) {
        let slots = self.slots.get_or_insert_with(|| Box::new([EntryCacheSlot::default(); ENTRY_CACHE_SLOTS]));
        let base = Self::hash_set(record, kind) * 2;
        let epoch = self.epoch;
        let way = if slots[base].epoch == epoch && slots[base].kind == kind && slots[base].record == record {
            0
        } else if slots[base + 1].epoch == epoch && slots[base + 1].kind == kind && slots[base + 1].record == record {
            1
        } else if slots[base].epoch != epoch {
            0
        } else if slots[base + 1].epoch != epoch {
            1
        } else {
            self.next_way ^= 1;
            self.next_way as usize
        };
        slots[base + way] = EntryCacheSlot {
            record,
            epoch,
            word: entry.word,
            buffers: now.buffers,
            textures: now.textures,
            objects: now.objects,
            kind,
            own: entry.own as u8,
            lasts: entry.lasts as u8,
            flags: u8::from(was_bytes) | (u8::from(entry.owed) << 1),
        };
    }
}

type InputKey = ((u64, u64), u64, u64, u32);

#[derive(Clone, Copy)]
struct HostInputViews {
    vertex: [D3D12_VERTEX_BUFFER_VIEW; 32],
    vertex_count: u8,
    index: Option<D3D12_INDEX_BUFFER_VIEW>,
}

impl Default for HostInputViews {
    fn default() -> Self {
        Self {
            vertex: [D3D12_VERTEX_BUFFER_VIEW::default(); 32],
            vertex_count: 0,
            index: None,
        }
    }
}

impl HostInputViews {
    fn clear(&mut self) {
        self.vertex_count = 0;
        self.index = None;
    }
}

#[inline]
fn vertex_views_match(
    bound: &[D3D12_VERTEX_BUFFER_VIEW],
    bound_count: u8,
    next: &[D3D12_VERTEX_BUFFER_VIEW],
) -> bool {
    if next.len() > usize::from(bound_count) || next.len() > bound.len() {
        return false;
    }
    bound[..next.len()].iter().zip(next).all(|(a, b)| {
        a.BufferLocation == b.BufferLocation
            && a.SizeInBytes == b.SizeInBytes
            && a.StrideInBytes == b.StrideInBytes
    })
}

#[inline]
fn index_view_match(bound: Option<D3D12_INDEX_BUFFER_VIEW>, next: D3D12_INDEX_BUFFER_VIEW) -> bool {
    bound.is_some_and(|a| {
        a.BufferLocation == next.BufferLocation
            && a.SizeInBytes == next.SizeInBytes
            && a.Format == next.Format
    })
}

struct HeldResource(#[allow(dead_code)] ID3D12Resource);
unsafe impl Send for HeldResource {}

#[cfg(feature = "diagnostics")]
fn repeat_differs(what: &str, at: u64, note: u64) {
    use crate::descriptor::host::drawstat;
    drawstat::add(drawstat::REPEAT_DIFFERENT, 1);
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            note,
            "bind path check: {what} was skipped as a repeat but its list does not have it (the first 16 are said)"
        );
    }
}

#[derive(Clone, Copy)]
enum Asker {
    Vertex,
    Index,
    RootCbv,
    ViewBias,
    Constants,
    Indirect,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    TableView,
    RootSrv,
}

impl Asker {
    #[cfg(feature = "diagnostics")]
    fn words(self) -> &'static str {
        match self {
            Asker::Vertex => "a vertex buffer",
            Asker::Index => "an index buffer",
            Asker::RootCbv => "a root constant view",
            Asker::RootSrv => "a root shader resource view",
            Asker::ViewBias => "a root view's bias",
            Asker::Constants => "a table's constant view",
            Asker::Indirect => "indirect arguments or count",
            Asker::TableView => "a table's buffer view",
        }
    }
}

const MEMO_SLOTS: usize = 64;

#[derive(Default)]
struct Memo {
    slots: Vec<Option<(u64, u64, std::sync::Arc<crate::shadow::Shadow>)>>,
    filled: u64,
    seq: u64,
    frame: u64,
}

fn ones(mut bits: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        let at = (bits != 0).then(|| bits.trailing_zeros() as usize)?;
        bits &= bits - 1;
        Some(at)
    })
}

const _: () = assert!(MEMO_SLOTS <= 64 && REFRESH_SLOTS <= 64);

impl Memo {
    fn clear(&mut self) {
        if self.filled == 0 {
            return;
        }
        if crate::listbinds::on() {
            for i in ones(self.filled) {
                self.slots[i] = None;
            }
        } else {
            self.slots.iter_mut().for_each(|s| *s = None);
        }
        self.filled = 0;
    }

    #[track_caller]
    fn find(&mut self, address: u64, len: u64, asker: Asker) -> Option<std::sync::Arc<crate::shadow::Shadow>> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(not(feature = "diagnostics"))]
        let _ = asker;
        if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_FED, 1);
                let stamp = crate::descriptor::stage::seq();
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the fed heap",
                    address,
                    len,
                    stamp,
                    None,
                    Some((fed, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            return Some(fed.clone());
        }
        let seq = crate::descriptor::stage::seq();
        let frame = crate::frame::current();
        if seq != self.seq || frame != self.frame {
            self.clear();
            self.seq = seq;
            self.frame = frame;
        }
        if self.slots.is_empty() {
            self.slots.resize_with(MEMO_SLOTS, || None);
        }
        let h = (address ^ address >> 17 ^ len.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let i = (h >> 58) as usize % MEMO_SLOTS;
        if let Some((a, l, shadow)) = &self.slots[i]
            && *a == address
            && *l == len
        {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_MEMO, 1);
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the draw state's memo",
                    address,
                    len,
                    self.seq,
                    None,
                    Some((shadow, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            shadow.used_again();
            return Some(shadow.clone());
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(
            match asker {
                Asker::RootSrv => drawstat::FIND_ROOT_SRV,
                asker => drawstat::FINDS + asker as usize,
            },
            1,
        );
        let found = crate::shadow::find(address, len);
        if let Some(shadow) = &found {
            self.filled |= 1 << i;
            self.slots[i] = Some((address, len, shadow.clone()));
        }
        found
    }
}

const REFRESH_SLOTS: usize = 64;

struct RefreshCache {
    key: (u64, u64),
    live: u64,
    slots: [(usize, u64, u64); REFRESH_SLOTS],
}

impl Default for RefreshCache {
    fn default() -> Self {
        Self { key: (u64::MAX, u64::MAX), live: 0, slots: [(0, 0, 0); REFRESH_SLOTS] }
    }
}

impl RefreshCache {
    #[inline]
    fn clear(&mut self) {
        self.begin((u64::MAX, u64::MAX), crate::listbinds::on());
    }

    #[inline]
    fn begin(&mut self, key: (u64, u64), bits: bool) {
        self.key = key;
        self.live = 0;
        if !bits {
            self.slots.fill((0, 0, 0));
        }
    }

    #[inline]
    fn slot(ptr: usize, address: u64, tag: u64) -> usize {
        let h = (ptr as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ address.rotate_left(17) ^ tag.rotate_left(37);
        ((h ^ (h >> 32)) as usize) & (REFRESH_SLOTS - 1)
    }

    #[inline]
    fn hit_or_record(&mut self, key: (u64, u64), ptr: usize, address: u64, tag: u64) -> bool {
        if self.key != key {
            self.begin(key, crate::listbinds::on());
        }
        let entry = (ptr, address, tag);
        let at = Self::slot(ptr, address, tag);
        let slot = &mut self.slots[at];
        if self.live & 1 << at != 0 && *slot == entry {
            return true;
        }
        self.live |= 1 << at;
        *slot = entry;
        false
    }

    #[inline]
    fn refresh(
        &mut self,
        list: &HostList,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: u64,
        len: u64,
        ask: Ask,
    ) {
        if crate::perf_flags::draw_refresh_dedup() && !shadow.only_held() {
            let clamped = len.min(shadow.left(address));
            if self.hit_or_record(
                list.refresh_key(),
                std::sync::Arc::as_ptr(shadow) as usize,
                address,
                clamped,
            ) {
                return;
            }
        }
        shadow.refresh(list, address, len, ask);
    }

    #[inline]
    fn refresh_exact(
        &mut self,
        list: &HostList,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: u64,
        len: u64,
        ask: Ask,
    ) {
        if crate::perf_flags::draw_refresh_dedup() && !shadow.only_held() {
            let clamped = len.min(shadow.left(address));
            if self.hit_or_record(
                list.refresh_key(),
                std::sync::Arc::as_ptr(shadow) as usize,
                address,
                clamped | 1 << 63,
            ) {
                return;
            }
        }
        shadow.refresh_exact(list, address, len, ask);
    }
}

#[cfg(feature = "diagnostics")]
mod resolved_check {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use crate::descriptor::host::drawstat;
    use crate::shadow::Shadow;

    #[allow(clippy::too_many_arguments)]
    pub(super) fn compare(
        asker: &str,
        cache: &str,
        address: u64,
        len: u64,
        stamp: u64,
        range: Option<(u64, u64)>,
        kept: Option<(&Arc<Shadow>, u64, u64)>,
        fresh: Option<(&Arc<Shadow>, u64, u64)>,
    ) {
        drawstat::add(drawstat::CHECK_COMPARED, 1);
        let same = match (kept, fresh) {
            (Some(k), Some(f)) => Arc::ptr_eq(k.0, f.0) && k.1 == f.1 && k.2 == f.2,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        let now = crate::descriptor::stage::seq();
        let told = match range {
            Some(range) => crate::descriptor::stage::met_since(stamp, range),
            None => now != stamp,
        };
        drawstat::add(if told { drawstat::CHECK_DIFFERENT_TOLD } else { drawstat::CHECK_DIFFERENT }, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            let copy = |c: Option<(&Arc<Shadow>, u64, u64)>| match c {
                Some((s, a, l)) => {
                    let (start, bytes) = s.span();
                    format!("copy {} of {start:#x}+{bytes:#x} ({}), read {a:#x}+{l:#x}", s.id(), s.placement())
                }
                None => "none".into(),
            };
            tracing::warn!(
                address = format_args!("{address:#x}"),
                len,
                stamp,
                now,
                told,
                "bind path check: {cache} kept for {asker} another host copy than a find gives now: kept {}, found {} \
                 (the first 16 are said)",
                copy(kept),
                copy(fresh),
            );
        }
    }
}

#[derive(Default)]
struct Scratch {
    values: Vec<u32>,
    made: Vec<(u8, u32)>,
    addresses: Vec<u64>,
    constants: Vec<u32>,
    rtvs: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    gbuffer: Vec<(usize, u32)>,
    words: Vec<u32>,
    starts: Vec<Placed>,
    selected: Vec<u32>,
}

impl Scratch {
    fn clear(&mut self) {
        use crate::host::Reuse;
        let Scratch { values, made, addresses, constants, rtvs, gbuffer, words, starts, selected } = self;
        values.reuse();
        made.reuse();
        addresses.reuse();
        constants.reuse();
        rtvs.reuse();
        gbuffer.reuse();
        words.reuse();
        starts.reuse();
        selected.reuse();
    }
}

struct UploadBlock {
    start: u64,
    len: u64,
    copy: Option<(ID3D12Resource, u64, u64)>,
}

#[derive(Default)]
struct UploadBlocks {
    entries: Vec<UploadBlock>,
    lo: u64,
    hi: u64,
    recent: usize,
}

impl UploadBlocks {
    fn push(&mut self, start: u64, len: u64) {
        if len == 0 {
            return;
        }
        let last = start.saturating_add(len - 1);
        if self.entries.is_empty() {
            (self.lo, self.hi) = (start, last);
        } else {
            self.lo = self.lo.min(start);
            self.hi = self.hi.max(last);
        }
        self.recent = self.entries.len();
        self.entries.push(UploadBlock {
            start,
            len,
            copy: None,
        });
    }

    fn reuse(&mut self) {
        crate::host::Reuse::reuse(&mut self.entries);
        self.lo = 0;
        self.hi = 0;
        self.recent = 0;
    }

    #[inline]
    fn index(&self, address: u64) -> Option<usize> {
        if self.entries.is_empty() || address < self.lo || address > self.hi {
            return None;
        }
        let contains = |b: &UploadBlock| address.wrapping_sub(b.start) < b.len;
        if contains(&self.entries[self.recent]) {
            if let Some(i) = self.entries[..self.recent].iter().position(contains) {
                return Some(i);
            }
            return Some(self.recent);
        }
        self.entries.iter().position(contains)
    }

    fn get(&self, address: u64) -> Option<&UploadBlock> {
        self.index(address).map(|i| &self.entries[i])
    }

    fn get_mut(&mut self, address: u64) -> Option<&mut UploadBlock> {
        self.recent = self.index(address)?;
        Some(&mut self.entries[self.recent])
    }
}

impl UploadBlock {
    fn view(&mut self, list: &HostList, address: u64) -> Option<(u64, u64)> {
        if self.copy.is_none() {
            let (buffer, offset, gpu, to) = list.scratch_view(self.len)?;
            list.defer_fill(to, self.start as *const u8, self.len as usize, crate::host::StepFrom::FillUpload);
            self.copy = Some((buffer.to_owned(), offset, gpu));
        }
        let (_, offset, gpu) = self.copy.as_ref()?;
        let into = address - self.start;
        #[cfg(feature = "diagnostics")]
        {
            UPLOAD_VIEWS[0].fetch_add(1, Ordering::Relaxed);
            UPLOAD_VIEWS[1].fetch_add(self.len - into, Ordering::Relaxed);
        }
        Some((offset + into, gpu + into))
    }
}

#[cfg(feature = "diagnostics")]
static UPLOAD_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

impl Drop for State {
    fn drop(&mut self) {
        for &(heap, first, n) in &self.dynamic {
            crate::descriptor::release_dynamic(heap, first, n);
        }
    }
}

impl State {
    pub(crate) fn tables_done(&mut self) {
        self.mark_used();
        self.memo.clear();
        self.refreshes.clear();
        self.input_vertex = None;
        self.input_index = None;
        self.host_input.clear();
        self.input_copies.clear();
        self.live.end();
        if self.tables_gone && self.dynamic.is_empty() {
            return;
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("descriptor tables: a list ran again after they were given back"));
        }
        for (heap, first, n) in self.dynamic.drain(..) {
            crate::descriptor::release_dynamic(heap, first, n);
        }
        self.held.clear();
        self.root_uav_slots.clear();
        for s in self.table_slots.iter_mut().flatten().filter(|s| s.used) {
            s.empty();
        }
        for (_, mut b) in self.persistent.drain() {
            b.reuse();
            if self.built_pool.len() < BUILT_POOL_MOST {
                self.built_pool.push(b);
            }
        }
        crate::host::Reuse::reuse(&mut self.persistent);
        self.root_views.clear();
        self.singles.1.clear();
        self.list_views.clear();
        self.last_list_view = None;
        self.tables_gone = true;
    }
}

fn view_mru() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_VIEW_MRU").as_deref() == Ok("1"))
}

type TableSlot = u16;
const _: () = assert!(crate::tablefill::INDEX <= TableSlot::MAX as u32);

#[derive(Default)]
struct Built {
    made: bool,
    part: u64,
    list: u64,
    live: u64,
    heap: usize,
    writes: u64,
    counts: Counts,
    count: u32,
    entries: Vec<u32>,
    owed: u32,
    owing: Vec<u64>,
    at: Vec<u16>,
    words: Vec<u32>,
    bytes: Vec<TableSlot>,
    chunk: usize,
    offset: u64,
    prior: bool,
    layout: u64,
    records: Vec<Option<[u64; 4]>>,
    same: Option<u64>,
    told: bool,
    before: Vec<u32>,
    before_bytes: Vec<TableSlot>,
    found: Vec<u64>,
}

fn keeps_record_snapshots(layout: u64) -> bool {
    layout != 0
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Counts {
    moved: u64,
    buffers: u64,
    textures: u64,
    objects: u64,
}

#[derive(Clone, Copy)]
struct Reads<'a> {
    named: &'a [Option<ResourceType>],
    bits: &'a [u64],
    picks: &'a [u32],
}

impl Reads<'_> {
    fn names(&self, k: u32) -> bool {
        self.named.get(k as usize).is_some_and(Option::is_some)
    }

    fn has(&self, k: u32) -> bool {
        self.names(k) || self.picks.binary_search(&k).is_ok()
    }
}

#[derive(Default)]
struct SlotTable {
    table: u64,
    described: Described,
    built: Box<Built>,
    others: [Option<Box<Built>>; crate::nativedraws::WAYS],
    way: usize,
    used: bool,
}

const BUILT_KEEP_BYTES: usize = 4 << 10;
const BUILT_POOL_MOST: usize = 8;

fn reuse_built_vec<T>(v: &mut Vec<T>) {
    if v.capacity().saturating_mul(std::mem::size_of::<T>()) > BUILT_KEEP_BYTES {
        *v = Vec::new();
    } else {
        v.clear();
    }
}

impl Built {
    fn filled(&mut self, same: Option<u64>) {
        self.prior = self.made && (same.is_some() || !self.told);
        self.same = same.map(|bits| if self.told { bits } else { 0 });
        self.made = false;
    }

    fn by_told(&self) -> bool {
        self.same.is_some() && !crate::nativedraws::check()
    }

    fn built_of_fill(&mut self) {
        self.told = self.same.is_some();
        self.same = self.same.map(|_| 0);
    }

    fn prepare_snapshots(&mut self, layout: u64) {
        self.records.clear();
        if keeps_record_snapshots(layout) {
            self.records.resize(self.entries.len(), None);
        }
    }

    fn bytes_used(&self) -> usize {
        fn of<T>(v: &[T]) -> usize {
            size_of_val(v)
        }
        size_of::<Built>()
            + of(&self.entries)
            + of(&self.owing)
            + of(&self.at)
            + of(&self.words)
            + of(&self.bytes)
            + of(&self.records)
            + of(&self.before)
            + of(&self.before_bytes)
            + of(&self.found)
    }

    fn reuse(&mut self) {
        self.made = false;
        self.prior = false;
        (self.same, self.told) = (None, false);
        self.owed = 0;
        reuse_built_vec(&mut self.entries);
        reuse_built_vec(&mut self.owing);
        reuse_built_vec(&mut self.at);
        reuse_built_vec(&mut self.words);
        reuse_built_vec(&mut self.bytes);
        reuse_built_vec(&mut self.records);
        reuse_built_vec(&mut self.before);
        reuse_built_vec(&mut self.before_bytes);
        reuse_built_vec(&mut self.found);
    }
}

impl SlotTable {
    fn forget(&mut self) {
        self.table = 0;
        self.described = Described::None;
        self.empty();
        self.used = false;
    }

    fn empty(&mut self) {
        self.built.reuse();
        for b in self.others.iter_mut().flatten() {
            b.reuse();
        }
    }

    fn turn_to(&mut self, way: usize) {
        if way != self.way && way < self.others.len() {
            let next = self.others[way].take().unwrap_or_default();
            self.others[self.way] = Some(std::mem::replace(&mut self.built, next));
            self.way = way;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Own {
    None = 0,
    View = 1,
    Refused = 2,
    Place = 3,
}

const OWN_SHIFT: u32 = 30;
const OWED: u32 = 1 << 29;
const LASTS_SHIFT: u32 = 27;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Lasts {
    Counts = 0,
    Opening = 1,
    List = 2,
}

impl Lasts {
    fn of(entry: u32) -> Lasts {
        match entry >> LASTS_SHIFT & 3 {
            1 => Lasts::Opening,
            2 => Lasts::List,
            _ => Lasts::Counts,
        }
    }
}

impl Own {
    fn of(entry: u32) -> Own {
        match entry >> OWN_SHIFT {
            1 => Own::View,
            2 => Own::Refused,
            3 => Own::Place,
            _ => Own::None,
        }
    }
}

struct Entry {
    word: u32,
    owed: bool,
    lasts: Lasts,
    own: Own,
}

#[derive(Clone, Copy)]
enum At {
    Slot(u8),
    Persistent(u32),
}

struct Placed {
    slot: u8,
    source: Source,
    len: usize,
    chunk: usize,
    offset: u64,
}

fn record_direct(reason: usize) {
    use std::time::Instant;
    thread_local! {
        static COUNTS: std::cell::Cell<(Instant, [u64; 6])> =
            std::cell::Cell::new((Instant::now(), [0; 6]));
    }
    COUNTS.with(|cell| {
        let (start, mut n) = cell.get();
        n[reason] += 1;
        if start.elapsed().as_secs() >= 5 {
            tracing::info!("LEILA_BIND_DIRECT draws direct={} fallback={} heap={} placement={} word={} slot={} cbv={}",
                n[0], n[1..].iter().sum::<u64>(), n[1], n[2], n[3], n[4], n[5]);
            cell.set((Instant::now(), [0; 6]));
        } else {
            cell.set((start, n));
        }
    });
}

fn record_direct_miss(compute: bool, reason: usize, cbv: crate::root_srv::CbvMiss) {
    use crate::root_srv::CbvMiss;
    use std::sync::atomic::Ordering::Relaxed;
    use std::time::Instant;

    const N: usize = 4 + CbvMiss::Unknown as usize + 1;
    static COUNTS: [[AtomicU64; N]; 2] = [const { [const { AtomicU64::new(0) }; N] }; 2];
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    static NEXT: AtomicU64 = AtomicU64::new(5000);
    if reason != 0 {
        let bucket = if reason == 5 { 4 + cbv as usize } else { reason - 1 };
        COUNTS[usize::from(compute)][bucket].fetch_add(1, Relaxed);
    }
    let ms = START.elapsed().as_millis() as u64;
    let next = NEXT.load(Relaxed);
    if ms >= next && NEXT.compare_exchange(next, ms + 5000, Relaxed, Relaxed).is_ok() {
        let report = |counts: &[AtomicU64; N]| {
            let n = counts.each_ref().map(|v| v.swap(0, Relaxed));
            let sub = |cause: CbvMiss| n[4 + cause as usize];
            format!(
                "heap={} placement={} word={} slot={} cbv={} no_table={} overflow_or_no_word={} heap_missing={} heap_limit={} heap_bytes={} word_limit={} slot_cache={} alignment={} short={} unknown_footprint={}",
                n[0], n[1], n[2], n[3], n[4..].iter().sum::<u64>(),
                sub(CbvMiss::NoTable), sub(CbvMiss::NoWord), sub(CbvMiss::HeapMissing),
                sub(CbvMiss::HeapLimit), sub(CbvMiss::HeapBytes), sub(CbvMiss::WordLimit),
                sub(CbvMiss::SlotCache), sub(CbvMiss::Alignment), sub(CbvMiss::Short), sub(CbvMiss::Unknown),
            )
        };
        let graphics = report(&COUNTS[0]);
        let compute = report(&COUNTS[1]);
        tracing::info!("LEILA_DIRECT_MISS_STATS deltas graphics [{graphics}] compute [{compute}]");
    }
}

fn direct_base_of(word: u32, shift: bool, shift_at: impl FnOnce(u32) -> u32) -> u32 {
    if word & leila_shader::emit::CONSTANTS_IN_HEAP != 0 {
        word << 4
    } else if shift {
        shift_at(word.min(leila_shader::emit::SLOT_STRIDES_COUNT - 1))
    } else {
        0
    }
}

fn fill_draw_words(
    words: &mut [u32],
    user_data: &[leila_shader::emit::UserData],
    held: impl Fn(u8, u32) -> Option<u32>,
    base: impl Fn(u8, u32, bool) -> u32,
) -> Option<usize> {
    use leila_shader::emit::promote::wide_views::{Form, word};
    let mut len = 0;
    for u in user_data {
        let Some((n, form)) = word(u) else { continue };
        let held = held(u.slot, u.dword)?;
        *words.get_mut(n)? = match form {
            Form::Word => held,
            Form::Constants => base(u.slot, u.dword, false),
            Form::Buffer => base(u.slot, u.dword, true),
        };
        len = len.max(n + 1);
    }
    Some(len.next_multiple_of(4))
}

#[test]
fn draw_words_lie_at_their_dwords_and_a_missing_one_misses() {
    use leila_shader::emit::UserData;
    let u = |code: u32, dword| UserData { index: 0, slot: 2, dword, root: RootType::Other(code) };
    let user = [
        UserData { index: 3, slot: 2, dword: 0, root: RootType::Table },
        u(0x600, 8),
        u(0x704, 16),
        u(0x801, 8),
    ];
    let held = |slot, dword: u32| (slot == 2 && dword <= 16).then_some(100 + dword);
    let base = |_, dword, shift| dword * 10 + u32::from(shift);
    let mut words = [0; 8];
    assert_eq!(fill_draw_words(&mut words, &user, held, base), Some(8));
    assert_eq!(words, [108, 81, 0, 0, 160, 0, 0, 0]);
    assert_eq!(fill_draw_words(&mut words, &[u(0x600, 24)], held, base), None);
    assert_eq!(fill_draw_words(&mut words, &[u(0x608, 8)], held, base), None);
    assert_eq!(fill_draw_words(&mut words, &user[..1], held, base), Some(0));
}

#[test]
fn direct_base_is_what_the_shader_computes_from_the_word() {
    let table = |index: u32| if index == 7 { 12 } else if index == (1 << 21) - 1 { 8 } else { 0 };
    assert_eq!(direct_base_of(0x8000_0123, false, table), 0x1230);
    assert_eq!(direct_base_of(0x8000_0123, true, table), 0x1230);
    assert_eq!(direct_base_of(0x8FFF_FFFF, true, table), 0xFFFF_FFF0);
    assert_eq!(direct_base_of(7, false, table), 0);
    assert_eq!(direct_base_of(7, true, table), 12);
    assert_eq!(direct_base_of(8, true, table), 0);
    assert_eq!(direct_base_of(0x7FFF_FFFF, true, table), 8);
}

impl Placed {
    fn direct_address(&self, base: u32, dword: u32) -> bool {
        dword.is_multiple_of(8) && self.offset.checked_mul(8) == Some(u64::from(base))
            && dword.checked_mul(4).and_then(|delta| base.checked_add(delta)).is_some()
    }
}

#[test]
fn direct_placed_address_rejects_wrapped_or_unaligned_entries() {
    let mut p = Placed { slot: 2, source: Source::Own(0), len: 2, chunk: 0, offset: 4 };
    assert!(p.direct_address(32, 8));
    assert!(!p.direct_address(32, 7));
    assert!(!p.direct_address(64, 8));
    p.offset = (1 << 29) - 4;
    assert!(!p.direct_address(u32::MAX - 31, 8));
    p.offset = 1 << 29;
    assert!(!p.direct_address(0, 0));
}

#[derive(Clone, Copy)]
enum Source {
    Table(At),
    Own(usize),
}

#[derive(Default)]
struct Seen {
    live: u64,
    list: u64,
    refresh: u64,
    textures: u64,
    opened: u64,
    named: Bits,
    read: Bits,
    write: Bits,
    texture: Bits,
    owned_read: Bits,
    owned_write: Bits,
    object_read: Bits,
    buffers_emptied: u64,
    textures_emptied: u64,
    objects_emptied: u64,
}

#[derive(Clone, Copy)]
enum Steady {
    Read,
    Any,
    Held { writes: bool },
    Object,
    Texture,
}

impl Steady {
    fn lasts(self) -> Lasts {
        match self {
            Steady::Read | Steady::Any | Steady::Texture => Lasts::Counts,
            Steady::Held { .. } => Lasts::List,
            Steady::Object => Lasts::Opening,
        }
    }
}

impl Seen {
    fn clear(&mut self) {
        (self.live, self.list, self.refresh, self.textures) = (0, 0, 0, 0);
        self.named.clear();
        self.empty_list_bits();
    }

    fn bytes_used(&self) -> usize {
        let bits = [
            &self.named, &self.read, &self.write, &self.texture, &self.owned_read, &self.owned_write,
            &self.object_read,
        ];
        bits.iter().map(|b| 12 * b.set.len()).sum()
    }

    fn empty_list_bits(&mut self) {
        self.read.clear();
        self.write.clear();
        self.texture.clear();
        self.owned_read.clear();
        self.owned_write.clear();
        self.object_read.clear();
        self.buffers_emptied += 1;
        self.textures_emptied += 1;
        self.objects_emptied += 1;
    }

    fn begin(&mut self, list: &HostList, live: u64) {
        if self.live != live {
            self.clear();
            self.live = live;
        }
        let id = list.id();
        if self.list != id {
            self.list = id;
            self.empty_list_bits();
            self.refresh = list.refresh_key().1;
            self.textures = list.texture_writes();
        }
    }

    fn ready(&mut self, list: &HostList, n: usize, kind: ResourceType, texture: bool) -> Option<Lasts> {
        if texture {
            (kind == ResourceType::Srv && {
                self.textures_now(list);
                self.texture.test(n)
            })
            .then_some(Lasts::Counts)
        } else if kind == ResourceType::Uav {
            if self.owned_write.test(n) {
                return Some(Lasts::List);
            }
            self.refreshes_now(list);
            self.write.test(n).then_some(Lasts::Counts)
        } else {
            if self.owned_read.test(n) {
                return Some(Lasts::List);
            }
            if self.object_read.test(n) {
                return Some(Lasts::Opening);
            }
            self.refreshes_now(list);
            self.read.test(n).then_some(Lasts::Counts)
        }
    }

    fn made_ready(&mut self, list: &HostList, n: usize, steady: Steady) {
        match steady {
            Steady::Held { writes } => {
                self.owned_read.set(n);
                if writes {
                    self.owned_write.set(n);
                }
            }
            Steady::Object => self.object_read.set(n),
            Steady::Read | Steady::Any => {
                self.refreshes_now(list);
                self.read.set(n);
                if matches!(steady, Steady::Any) {
                    self.textures_now(list);
                    self.write.set(n);
                    self.texture.set(n);
                }
            }
            Steady::Texture => {
                self.textures_now(list);
                self.texture.set(n);
            }
        }
    }

    fn refreshes_now(&mut self, list: &HostList) {
        let epoch = list.refresh_key().1;
        if epoch != self.refresh {
            self.refresh = epoch;
            self.read.clear();
            self.write.clear();
            self.buffers_emptied += 1;
        }
    }

    fn textures_now(&mut self, list: &HostList) {
        let writes = list.texture_writes();
        if writes != self.textures {
            self.textures = writes;
            self.texture.clear();
            self.textures_emptied += 1;
        }
    }

    fn objects_now(&mut self) {
        let opened = crate::bufobj::opened();
        if opened != self.opened {
            self.opened = opened;
            self.object_read.clear();
            self.objects_emptied += 1;
        }
    }
}

#[derive(Clone, Copy)]
enum Sight {
    Table,
    Carried,
    Fallback,
    Made,
    First,
    Repeat,
}

#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
fn count_view(sight: Sight) {
    #[cfg(feature = "diagnostics")]
    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SIGHTS + sight as usize, 1);
}

#[derive(Default)]
struct Bits {
    words: Vec<u64>,
    set: Vec<u32>,
}

impl Bits {
    fn test(&self, n: usize) -> bool {
        self.words.get(n / 64).is_some_and(|w| w & 1 << (n % 64) != 0)
    }

    fn set(&mut self, n: usize) {
        let at = n / 64;
        if at >= self.words.len() {
            self.words.resize(at + 1, 0);
        }
        if self.words[at] == 0 {
            self.set.push(at as u32);
        }
        self.words[at] |= 1 << (n % 64);
    }

    fn clear(&mut self) {
        for at in self.set.drain(..) {
            self.words[at as usize] = 0;
        }
    }
}

const SINGLES_AT_ONCE: u32 = 16;

const LIST_MOST: u32 = 1 << 14;

fn entries_in(heap: &crate::descriptor::Heap, table: u64) -> u32 {
    u32::try_from(heap.end().saturating_sub(table).div_ceil(32)).unwrap_or(u32::MAX)
}

fn piece_constants(list: &HostList, address: u64, size: u32) -> Option<Constants> {
    let Some(from) = crate::pieces::readable_unwritten(address, u64::from(size), crate::pieces::Reader::Constants) else {
        count_card_constant(10);
        return None;
    };
    let Some((buffer, offset, _, to)) = list.scratch_view(u64::from(size)) else {
        count_card_constant(11);
        return None;
    };
    let into = unsafe { std::slice::from_raw_parts_mut(to, size as usize) };
    if !crate::host::read_title(from as *const u8, into) {
        return None;
    }
    Some(Constants::At(buffer.to_owned(), offset))
}

#[inline(always)]
fn count_card_constant(which: usize) {
    #[cfg(feature = "diagnostics")]
    crate::host::CARD_CONSTANTS[which].fetch_add(1, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = which;
}

#[inline(always)]
fn count_constants_in_place() {
    #[cfg(feature = "diagnostics")]
    crate::host::CONSTANTS_IN_PLACE.fetch_add(1, Ordering::Relaxed);
}

enum Constants {
    InHeap(u32),
    At(ID3D12Resource, u64),
}

fn table_constants(
    list: &HostList,
    host: &crate::descriptor::host::HostHeap,
    memo: &mut Memo,
    address: u64,
    size: u32,
) -> Option<Constants> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    if crate::heapfeed::holds(address, u64::from(size))
        && let Some(shadow) = memo.find(address, u64::from(size), Asker::Constants)
        && shadow.fed()
    {
        if let Some(units) = host.heap_view(address, size) {
            shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            count_constants_in_place();
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OFF_256, u64::from(!address.is_multiple_of(256)));
            return Some(Constants::InHeap(units));
        }
        if shadow.room(address) >= u64::from(size).next_multiple_of(256)
            && let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256))
        {
            shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            return Some(Constants::At(shadow.buffer.clone(), offset));
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::CONSTANTS_NOT_VIEWED, 1);
    }
    let on_card = |shadow: &std::sync::Arc<crate::shadow::Shadow>, which: usize| {
        shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
        let gpu = shadow.gpu(address);
        let reason = if !gpu.is_multiple_of(256) {
            if address.is_multiple_of(256) {
                count_card_constant(7);
            }
            if shadow.pieces_buffer() {
                count_card_constant(8);
                if let Some(at) = piece_constants(list, address, size) {
                    count_card_constant(9);
                    return Some(at);
                }
            }
            count_card_constant(which + 1);
            "not on 256 bytes of the host buffer"
        } else if shadow.room(address) < u64::from(size).next_multiple_of(256) {
            count_card_constant(which + 2);
            "no room for the view in the host buffer"
        } else if let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256)) {
            count_card_constant(which);
            return Some(Constants::At(shadow.buffer.clone(), offset));
        } else {
            "not on 256 bytes of the host buffer's own bytes"
        };
        #[cfg(feature = "diagnostics")]
        {
            static NAMED: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
            let (start, len) = shadow.span();
            let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
            if named.len() < 32 && !named.contains(&(address >> 16)) {
                named.push(address >> 16);
                tracing::debug!(
                    "constant view: copied on the card ({reason}): title {address:#x}, {size} bytes, {:#x} bytes into \
                     the copy of {start:#x}+{len:#x}",
                    address - start,
                );
            }
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = reason;
        list.card_constants_at(shadow, address, u64::from(size)).map(|(buffer, at)| Constants::At(buffer, at))
    };
    if crate::host::late()
        && crate::host::flights_write(address as usize, address as usize + size as usize)
        && let Some(shadow) = memo.find(address, u64::from(size), Asker::Constants)
        && !shadow.writes_stay()
        && crate::host::flights_write_only(&shadow, address as usize, address as usize + size as usize)
        && let Some(at) = on_card(&shadow, 0)
    {
        return Some(at);
    }
    if (crate::regions::owned(address as usize, size as usize) || crate::pieces::holds(address, u64::from(size)))
        && let Some(shadow) = memo.find(address, u64::from(size), Asker::Constants)
        && shadow.owned()
        && let Some(at) = on_card(&shadow, 3)
    {
        return Some(at);
    }
    if crate::regions::touches_owned(address as usize, size as usize) {
        crate::regions::refused(crate::regions::Refused::Constants, address as usize, size as usize);
    }
    let (buffer, offset, reused) = list.table_constants_once(address as *const u8, size as usize)?;
    #[cfg(feature = "diagnostics")]
    if !reused {
        drawstat::add(drawstat::CONSTANTS_FILLED, 1);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = reused;
    Some(Constants::At(buffer.to_owned(), offset))
}

#[cfg(feature = "diagnostics")]
fn program_of(pipeline: usize, t: &crate::pipeline::Translated) -> String {
    crate::pipeline::host_pipeline(pipeline as This)
        .and_then(|p| p.stages.iter().find(|s| std::ptr::eq(s.translated(), t)))
        .map_or_else(|| "?".to_owned(), |s| s.shader.hash.to_string())
}

static DRAWN: crate::tally::Tally = crate::tally::Tally::new();

pub(crate) fn drawn() -> u64 {
    DRAWN.sum()
}

#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    std::mem::take(&mut *FRAME.lock().unwrap_or_else(|e| e.into_inner()))
}

pub(crate) fn take_dropped() -> u64 {
    DROPPED.swap(0, Ordering::Relaxed)
}

pub(crate) fn dropped_now() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);

#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static INPUT_SETS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

#[cfg(feature = "diagnostics")]
pub(crate) fn input_report(frames: f64) {
    let n = |k: usize| INPUT_SETS[k].swap(0, Ordering::Relaxed) as f64 / frames;
    tracing::debug!(
        "vertex and index buffers per frame: draws that recorded them on their host list {:.0}, draws that found them as \
         recorded {:.0}",
        n(0),
        n(1)
    );
}
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_PASS_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
pub(crate) static HEAP_PASS_WHY: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SWEEP_FOUND: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
#[cfg(feature = "diagnostics")]
const SWEEP_PASSES: usize = 16;

struct Picked<T = crate::shadow::Shadow> {
    copy: Option<(std::sync::Arc<T>, u64, u64)>,
    watch: (u64, u64),
    entry: Option<u32>,
}

impl<T> Picked<T> {
    fn same(&self, other: &Self) -> bool {
        self.entry == other.entry
            && self.watch == other.watch
            && match (&self.copy, &other.copy) {
                (None, None) => true,
                (Some(a), Some(b)) => std::sync::Arc::ptr_eq(&a.0, &b.0) && a.1 == b.1 && a.2 == b.2,
                _ => false,
            }
    }
}

struct Picks<T = crate::shadow::Shadow> {
    passes: u64,
    seq: u64,
    ended: u64,
    #[cfg(feature = "diagnostics")]
    cursor: u32,
    slots: crate::host::FastMap<u32, Picked<T>>,
    by_entry: std::collections::BTreeSet<(u32, u32)>,
    by_watch: crate::host::FastMap<(u64, u64), std::collections::BTreeSet<u32>>,
    spans: crate::host::FastMap<usize, Span<T>>,
    views: u32,
    published: Option<std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]>>,
}

impl<T> Default for Picks<T> {
    fn default() -> Self {
        Self {
            passes: 0,
            seq: 0,
            ended: 0,
            #[cfg(feature = "diagnostics")]
            cursor: 0,
            slots: Default::default(),
            by_entry: Default::default(),
            by_watch: Default::default(),
            spans: Default::default(),
            views: 0,
            published: None,
        }
    }
}

struct Span<T = crate::shadow::Shadow> {
    shadow: std::sync::Arc<T>,
    from: std::collections::BTreeMap<u64, u32>,
    to: std::collections::BTreeMap<u64, u32>,
    min_from: u64,
    max_to: u64,
}

fn admit_heap_pass_frame(last_stamp: &AtomicU64, frame: u64) -> bool {
    let stamp = frame.saturating_add(1);
    last_stamp.fetch_max(stamp, Ordering::AcqRel) < stamp
}

static HEAP_PICKS: std::sync::Mutex<Option<std::collections::HashMap<usize, Picks>>> =
    std::sync::Mutex::new(None);

pub(crate) fn forget_heap(host: &crate::descriptor::host::HostHeap) {
    forget_heap_at(std::ptr::from_ref(host) as usize);
}

fn forget_heap_at(host_ptr: usize) {
    let gone = HEAP_PICKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|kept| kept.remove(&host_ptr));
    drop(gone);
}

impl<T> Picks<T> {
    fn take(&mut self, slot: u32) -> Option<Picked<T>> {
        let was = self.slots.remove(&slot)?;
        if let Some(entry) = was.entry {
            self.by_entry.remove(&(entry, slot));
        }
        if let Some((shadow, from, to)) = &was.copy {
            let key = std::sync::Arc::as_ptr(shadow) as usize;
            if let Some(span) = self.spans.get_mut(&key) {
                let mut from_removed = false;
                if let Some(n) = span.from.get_mut(from) {
                    *n -= 1;
                    if *n == 0 {
                        span.from.remove(from);
                        from_removed = true;
                    }
                }
                let mut to_removed = false;
                if let Some(n) = span.to.get_mut(to) {
                    *n -= 1;
                    if *n == 0 {
                        span.to.remove(to);
                        to_removed = true;
                    }
                }
                if span.from.is_empty() {
                    self.spans.remove(&key);
                    self.published = None;
                } else {
                    if from_removed && *from == span.min_from {
                        span.min_from = *span.from.keys().next().unwrap();
                        self.published = None;
                    }
                    if to_removed && *to == span.max_to {
                        span.max_to = *span.to.keys().next_back().unwrap();
                        self.published = None;
                    }
                }
                self.views -= 1;
            }
        }
        if let Some(at) = self.by_watch.get_mut(&was.watch) {
            at.remove(&slot);
            if at.is_empty() {
                self.by_watch.remove(&was.watch);
            }
        }
        Some(was)
    }

    fn put(&mut self, slot: u32, picked: Picked<T>) {
        if let Some(entry) = picked.entry {
            self.by_entry.insert((entry, slot));
        }
        if let Some((shadow, from, to)) = &picked.copy {
            let key = std::sync::Arc::as_ptr(shadow) as usize;
            if let Some(span) = self.spans.get_mut(&key) {
                *span.from.entry(*from).or_default() += 1;
                *span.to.entry(*to).or_default() += 1;
                if *from < span.min_from {
                    span.min_from = *from;
                    self.published = None;
                }
                if *to > span.max_to {
                    span.max_to = *to;
                    self.published = None;
                }
            } else {
                let mut from_map = std::collections::BTreeMap::new();
                from_map.insert(*from, 1);
                let mut to_map = std::collections::BTreeMap::new();
                to_map.insert(*to, 1);
                self.spans.insert(
                    key,
                    Span { shadow: shadow.clone(), from: from_map, to: to_map, min_from: *from, max_to: *to },
                );
                self.published = None;
            }
            self.views += 1;
        }
        self.by_watch.entry(picked.watch).or_default().insert(slot);
        self.slots.insert(slot, picked);
    }

    fn update(&mut self, slot: u32, now: Option<Picked<T>>) {
        match (self.slots.get(&slot), now.as_ref()) {
            (None, None) => return,
            (Some(was), Some(next)) if was.same(next) => return,
            _ => {}
        }
        self.take(slot);
        if let Some(now) = now {
            self.put(slot, now);
        }
    }

    fn published_spans(&mut self) -> std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]> {
        let snapshot = self.published.get_or_insert_with(|| {
            let built: Vec<_> =
                self.spans.values().map(|span| (span.shadow.clone(), span.min_from, span.max_to)).collect();
            std::sync::Arc::from(built)
        });
        snapshot.clone()
    }

    #[cfg(feature = "diagnostics")]
    fn unheard(before: Option<&Picked<T>>, alive: bool, now: Option<&Picked<T>>) -> Option<usize> {
        let had = before.and_then(|p| p.copy.as_ref());
        let has = now.and_then(|p| p.copy.as_ref());
        match (had, has) {
            (_, None) if before.is_some() && !alive => Some(0),
            (Some(_), None) => Some(1),
            (None, Some(_)) => Some(2),
            (Some(a), Some(b)) if !std::sync::Arc::ptr_eq(&a.0, &b.0) => Some(3),
            (Some(a), Some(b)) if (a.1, a.2) != (b.1, b.2) => Some(4),
            _ => None,
        }
    }
}

fn joined(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.sort_unstable();
    let mut write = 0;
    for read in 0..ranges.len() {
        let (start, end) = ranges[read];
        if write > 0 && start <= ranges[write - 1].1 {
            ranges[write - 1].1 = ranges[write - 1].1.max(end);
        } else {
            ranges[write] = (start, end);
            write += 1;
        }
    }
    ranges.truncate(write);
    ranges
}

#[cfg(test)]
mod joined_in_place_tests {
    use super::joined;

    #[test]
    fn joins_overlapping_adjacent_and_nested_ranges_in_place() {
        let mut ranges = Vec::with_capacity(16);
        ranges.extend([
            (20, 30),
            (10, 20),
            (12, 15),
            (35, 40),
            (35, 38),
            (50, 60),
        ]);
        let capacity = ranges.capacity();

        let joined = joined(ranges);

        assert_eq!(joined, [(10, 30), (35, 40), (50, 60)]);
        assert_eq!(joined.capacity(), capacity);
    }

    #[test]
    fn joins_empty_ranges_without_allocating() {
        let ranges = Vec::new();
        let joined = joined(ranges);
        assert!(joined.is_empty());
    }
}

fn meets(joined: &[(u64, u64)], (start, end): (u64, u64)) -> bool {
    let k = joined.partition_point(|r| r.1 <= start);
    joined.get(k).is_some_and(|r| r.0 < end)
}
static DROPPED: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

static DISPATCHED: crate::tally::Tally = crate::tally::Tally::new();

pub(crate) fn dispatched() -> u64 {
    DISPATCHED.sum()
}

fn root_view(list: &HostList, memo: &mut Memo, refreshes: &mut RefreshCache, address: u64, size: u64) -> Option<u64> {
    if crate::shadow::in_null_page(address) {
        return crate::shadow::zeros();
    }
    let shadow = memo.find(address, 1, Asker::RootCbv)?;
    let len = shadow.left(address).min(1 << 16);
    let gpu = shadow.gpu(address);
    let ask = if size != 0 { Ask::sized(Who::RootCbv, size) } else { Ask::sizeless(Who::RootCbv) };
    if gpu % 256 == 0 {
        refreshes.refresh(list, &shadow, address, len, ask);
        return Some(gpu);
    }
    if shadow.owned() {
        refreshes.refresh(list, &shadow, address, len, ask);
        if let Some(gpu) = list.card_constants(&shadow, address, len) {
            count_card_constant(6);
            return Some(gpu);
        }
        crate::regions::refused(crate::regions::Refused::Constants, address as usize, len as usize);
    }
    let (gpu, to) = list.scratch(len)?;
    list.defer_fill(to, address as *const u8, len as usize, crate::host::StepFrom::FillRoot);
    Some(gpu)
}

fn view_bias(
    roots: &[Root],
    blocks: &UploadBlocks,
    slot: u8,
    find: impl FnOnce(u64) -> Option<std::sync::Arc<crate::shadow::Shadow>>,
) -> u32 {
    let Some(&Root::View(address, _)) = roots.get(usize::from(slot)) else {
        return 0;
    };
    if blocks.get(address).is_some() {
        return (address & 15) as u32;
    }
    find(address).map_or(0, |s| (s.gpu_offset(address) & 15) as u32)
}

#[test]
fn upload_blocks_check_boundaries_gaps_and_list_reuse() {
    let mut blocks = UploadBlocks::default();
    blocks.push(0x4000, 0);
    assert!(blocks.get_mut(0x4000).is_none());
    blocks.push(0x4000, 32);
    blocks.push(0x1000, 16);
    blocks.push(0x1010, 16);
    for (at, start) in [
        (0x4000, 0x4000),
        (0x401f, 0x4000),
        (0x100f, 0x1000),
        (0x1010, 0x1010),
    ] {
        assert_eq!(blocks.get_mut(at).unwrap().start, start);
    }
    for at in [0, 0xfff, 0x1020, 0x3fff, 0x4020, u64::MAX] {
        assert!(blocks.get_mut(at).is_none());
    }
    assert_eq!(blocks.get(0x4001).unwrap().start, 0x4000);
    blocks.reuse();
    assert!(blocks.get_mut(0x1010).is_none());
    blocks.push(0x1000, 4);
    assert_eq!(blocks.get_mut(0x1000).unwrap().len, 4);
    assert!(blocks.get_mut(0x1004).is_none());
    blocks.push(u64::MAX - 15, 16);
    assert!(blocks.get(0x1001).is_some());
    assert!(blocks.get(0x1003).is_some());
    assert!(blocks.get(u64::MAX).is_some());
    assert!(blocks.get(0x1004).is_none());
    assert!(blocks.get(0xfff).is_none());
}

#[test]
fn root_upload_lookup_preserves_first_match_endpoints_and_bias() {
    let mut state = State::default();
    state.upload_block(0x1000, 0x40);
    state.upload_block(0x1020, 0x40);
    state.upload_block(u64::MAX - 15, 16);
    for (address, start) in [
        (0xfff, None),
        (0x1000, Some(0x1000)),
        (0x103f, Some(0x1000)),
        (0x1040, Some(0x1020)),
        (0x1060, None),
        (u64::MAX, Some(u64::MAX - 15)),
    ] {
        assert_eq!(state.upload_block_at(address).map(|b| b.start), start);
        let bias = view_bias(&[Root::View(address, 0)], &state.upload_blocks, 0, |a| {
            assert_eq!(start, None);
            assert_eq!(a, address);
            None
        });
        assert_eq!(bias, start.map_or(0, |_| (address & 15) as u32));
    }
}

fn refresh_root_srv(
    list: &HostList,
    refreshes: &mut RefreshCache,
    shadow: &std::sync::Arc<crate::shadow::Shadow>,
    address: u64,
    size: u64,
    len: u64,
) {
    let left = shadow.left(address);
    if size != 0 {
        let len = size.min(left);
        #[cfg(feature = "diagnostics")]
        {
            crate::rootsize::used(false, address, size, len, left);
            crate::finals::view_bound(address as usize, len as usize);
        }
        refreshes.refresh_exact(list, shadow, address, len, Ask::sized(Who::RootSrvSized, size));
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::rootsize::used(false, address, size, len, left);
    refreshes.refresh(list, shadow, address, len, Ask::sizeless(Who::RootSrv));
}

fn root_source(resolved: Option<u64>, zeros: impl FnOnce() -> Option<u64>) -> Option<u64> {
    resolved.or_else(zeros)
}

fn root_at(
    sent: &mut Sent,
    list: &HostList,
    kind: Arg,
    gpu: Option<u64>,
    param: u32,
    compute: bool,
) -> bool {
    let Some(gpu) = root_source(gpu, crate::shadow::zeros) else {
        return false;
    };
    unsafe { sent.set(list, compute, param, kind, gpu) };
    true
}

fn backed_view_size(size: u32, left: u64) -> u32 {
    u32::try_from(left).map_or(size, |left| size.min(left))
}

fn index_view_size(size: u32, left: u64) -> Option<u32> {
    if left == 0 {
        return None;
    }
    Some(backed_view_size(size, left))
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Arg {
    Srv = 1,
    Cbv,
    Uav,
    Table,
    Constants,
}

#[derive(Default)]
struct Had {
    kind: u8,
    value: u64,
    words: Vec<u32>,
}

struct Sent {
    had: [Vec<Had>; 2],
}

impl Default for Sent {
    fn default() -> Self {
        static CAP: std::sync::LazyLock<usize> = std::sync::LazyLock::new(|| {
            if std::env::var_os("LEILA_BIND_DIRECT").is_some_and(|v| v == "1") { 64 } else { 0 }
        });
        Self { had: std::array::from_fn(|_| Vec::with_capacity(*CAP)) }
    }
}

impl Sent {
    fn begin(&mut self, compute: bool) {
        self.had[usize::from(compute)].iter_mut().for_each(|h| h.kind = 0);
    }

    fn forget(&mut self, compute: bool, param: u32) {
        if let Some(h) = self.had[usize::from(compute)].get_mut(param as usize) {
            h.kind = 0;
        }
    }

    fn at(&mut self, compute: bool, param: u32) -> &mut Had {
        let had = &mut self.had[usize::from(compute)];
        if had.len() <= param as usize {
            had.resize_with(param as usize + 1, Had::default);
        }
        &mut had[param as usize]
    }

    unsafe fn set(&mut self, list: &HostList, compute: bool, param: u32, kind: Arg, value: u64) {
        use crate::tablefill::{N, add};
        let table = kind == Arg::Table;
        let had = self.at(compute, param);
        if (had.kind, had.value) == (kind as u8, value) {
            add(if table { N::RootTablesSame } else { N::RootViewsSame }, 1);
            return;
        }
        (had.kind, had.value) = (kind as u8, value);
        add(if table { N::RootTables } else { N::RootViews }, 1);
        let l = &list.list;
        crate::ablate::issue(move || unsafe {
            match (kind, compute) {
                (Arg::Srv, false) => l.SetGraphicsRootShaderResourceView(param, value),
                (Arg::Srv, true) => l.SetComputeRootShaderResourceView(param, value),
                (Arg::Cbv, false) => l.SetGraphicsRootConstantBufferView(param, value),
                (Arg::Cbv, true) => l.SetComputeRootConstantBufferView(param, value),
                (Arg::Uav, false) => l.SetGraphicsRootUnorderedAccessView(param, value),
                (Arg::Uav, true) => l.SetComputeRootUnorderedAccessView(param, value),
                (Arg::Table, false) => l.SetGraphicsRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Table, true) => l.SetComputeRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Constants, _) => unreachable!("constants use Sent::constants"),
            }
        });
    }

    fn update_constants(&mut self, compute: bool, param: u32, values: &[u32]) -> std::ops::Range<usize> {
        let had = self.at(compute, param);
        let previous = (had.kind == Arg::Constants as u8).then_some(had.words.as_slice());
        let range = constant_span(previous, values);
        if range.is_empty() {
            return range;
        }
        had.kind = Arg::Constants as u8;
        let changed = &values[range.clone()];
        if had.words.len() == values.len() {
            had.words[range.clone()].copy_from_slice(changed);
        } else {
            had.words.clear();
            had.words.extend_from_slice(values);
        }
        range
    }

    unsafe fn constants(&mut self, list: &HostList, compute: bool, param: u32, values: &[u32]) {
        use crate::tablefill::{N, add};
        let range = self.update_constants(compute, param, values);
        if range.is_empty() {
            add(N::RootConstantsSame, 1);
            return;
        }
        let changed = &values[range.clone()];
        add(N::RootConstants, 1);
        if compute && values.len() >= 51 && crate::rr::ready() {
            crate::rr::note_view(values);
        }
        let (l, count, offset) = (&list.list, changed.len() as u32, range.start as u32);
        crate::ablate::issue(move || unsafe {
            if compute {
                l.SetComputeRoot32BitConstants(param, count, changed.as_ptr().cast(), offset);
            } else {
                l.SetGraphicsRoot32BitConstants(param, count, changed.as_ptr().cast(), offset);
            }
        });
    }
}

fn constant_span(old: Option<&[u32]>, new: &[u32]) -> std::ops::Range<usize> {
    let Some(old) = old.filter(|v| v.len() == new.len()) else {
        return 0..new.len();
    };
    if old == new {
        return 0..0;
    }
    let first = old.iter().zip(new).position(|(a, b)| a != b).unwrap();
    let tail = old[first + 1..]
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    first..new.len() - tail
}
#[cfg(test)]
mod names_the_same_tests {
    use super::{OWED, keeps_record_snapshots, names_the_same, sized_for};
    use crate::tablefill::{CBV, CLASS_SHIFT, SRV, UAV};

    fn entry(k: u32, class: u32) -> u32 {
        k | class << CLASS_SHIFT
    }

    #[test]
    fn persistent_tables_keep_no_record_snapshots() {
        assert!(!keeps_record_snapshots(0));
        assert!(keeps_record_snapshots(1));
        assert!(keeps_record_snapshots(u64::MAX));
    }

    #[test]
    fn the_same_entries_with_a_record_each_carry() {
        let now = [entry(0, SRV), entry(1, SRV), entry(4, UAV), entry(7, CBV)];
        let before =
            [entry(0, SRV) | OWED, entry(1, SRV), entry(4, UAV) | 1 << 30, entry(7, CBV)];
        assert!(names_the_same(&now, &before, 4));
        assert!(names_the_same(&[], &[], 0));
    }

    #[test]
    fn another_index_class_or_length_does_not_carry() {
        let now = [entry(0, SRV), entry(1, SRV)];
        assert!(!names_the_same(&now, &[entry(0, SRV), entry(2, SRV)], 2));
        assert!(!names_the_same(&now, &[entry(0, SRV), entry(1, UAV)], 2));
        assert!(!names_the_same(&now, &[entry(0, SRV)], 2));
    }

    #[test]
    fn a_list_before_short_of_records_does_not_carry() {
        let now: Vec<u32> = (0..7).map(|k| entry(k, SRV)).collect();
        assert!(!names_the_same(&now, &now, 6));
        assert!(!names_the_same(&now, &now, 8));
        assert!(names_the_same(&now, &now, 7));
    }

    #[test]
    fn words_or_places_of_another_size_do_not_carry() {
        assert!(sized_for(7, 7, 7));
        assert!(sized_for(0, 1, 1));
        assert!(!sized_for(7, 6, 6));
        assert!(!sized_for(7, 8, 8));
        assert!(!sized_for(7, 7, 6));
        assert!(!sized_for(0, 0, 0));
    }
}

#[cfg(test)]
mod constant_span_tests {
    use super::{State, constant_span};

    #[test]
    fn root_changes_and_list_reset_invalidate_cached_words() {
        let mut state = State::default();
        let a = [1, 2, 3, 4];
        let b = [1, 9, 3, 4];
        state.bind_root_if_changed(false, 1, || {});
        state.bind_root_if_changed(true, 1, || {});
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..4);
        assert_eq!(state.sent.update_constants(false, 1, &a), 0..4);
        assert_eq!(state.sent.update_constants(true, 0, &a), 0..4);
        state.bind_root_if_changed(false, 1, || panic!("same signature rebound"));
        assert_eq!(state.sent.update_constants(false, 0, &b), 1..2);
        assert_eq!(state.sent.update_constants(false, 0, &b), 0..0);

        state.sent.forget(false, 0);
        assert_eq!(state.sent.update_constants(false, 0, &b), 0..4);
        assert_eq!(state.sent.update_constants(false, 1, &a), 0..0);

        state.bind_root_if_changed(false, 2, || {});
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..4);
        assert_eq!(state.sent.update_constants(false, 1, &a), 0..4);
        assert_eq!(state.sent.update_constants(true, 0, &b), 1..2);
        state.host_compute_lost();
        state.bind_root_if_changed(true, 1, || {});
        assert_eq!(state.sent.update_constants(true, 0, &b), 0..4);
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..0);

        state.reset(std::ptr::null());
        state.bind_root_if_changed(false, 2, || {});
        state.bind_root_if_changed(true, 1, || {});
        assert_eq!(state.sent.update_constants(false, 0, &a), 0..4);
        assert_eq!(state.sent.update_constants(true, 0, &b), 0..4);
    }

    #[test]
    fn root_invalidation_and_constant_span() {
        let a = [1, 2, 3, 4, 5, 6];
        let b = [1, 7, 3, 8, 5, 6];
        assert_eq!(constant_span(None, &a), 0..6);
        assert_eq!(constant_span(Some(&a[..3]), &a), 0..6);
        assert_eq!(constant_span(Some(&a), &a), 0..0);
        assert_eq!(constant_span(Some(&a), &b), 1..4);
    }
    #[test]
    fn changing_constants_reconstruct_every_word() {
        let mut seed = 23u64;
        for len in 1..=64 {
            let mut old = vec![0; len];
            for i in 0..500 {
                let mut new = old.clone();
                for _ in 0..i % 9 {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    new[(seed >> 32) as usize % len] = seed as u32;
                }
                let r = constant_span((i % 13 != 0).then_some(old.as_slice()), &new);
                if i % 13 == 0 {
                    assert_eq!(r, 0..len);
                }
                old[r.clone()].copy_from_slice(&new[r]);
                assert_eq!(old, new);
            }
        }
    }
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

struct SlotElements {
    inline: [(u32, u32); 4],
    len: u8,
    more: Vec<(u32, u32)>,
}

impl SlotElements {
    fn collect_from(iter: impl Iterator<Item = (u32, u32)>) -> Self {
        let mut out = Self { inline: [(0, 0); 4], len: 0, more: Vec::new() };
        for (i, e) in iter.enumerate() {
            if i < out.inline.len() {
                out.inline[i] = e;
                out.len = i as u8 + 1;
            } else {
                if out.more.is_empty() {
                    out.more.extend_from_slice(&out.inline[..usize::from(out.len)]);
                }
                out.more.push(e);
            }
        }
        out
    }

    fn as_slice(&self) -> &[(u32, u32)] {
        if self.more.is_empty() {
            &self.inline[..usize::from(self.len)]
        } else {
            &self.more
        }
    }
}

thread_local! {
    static RECT_SNAPSHOT: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn expand_rects_snapshot(from: usize, len: usize, dst: &mut [u8], stride: usize, elements: &[(u32, u32)]) {
    let copied = RECT_SNAPSHOT.with_borrow_mut(|src| {
        if src.len() < len {
            src.resize(len, 0);
        }
        if crate::safecopy::copy_known(from as *const u8, src.as_mut_ptr(), len) {
            crate::primitive::expand_rects(&src[..len], dst, stride, elements.iter().copied());
            true
        } else {
            false
        }
    });
    if !copied {
        dst.fill(0);
        crate::pieces::rects_gone();
    }
}

fn rects_scratch_len(rects: u64, factor: u64, stride: u64) -> Option<u64> {
    rects.checked_mul(factor)?.checked_mul(stride)
}

fn names_the_same(entries: &[u32], before: &[u32], records: usize) -> bool {
    const SHAPE: u32 = crate::tablefill::INDEX | 3 << crate::tablefill::CLASS_SHIFT;
    entries.len() == before.len()
        && records == entries.len()
        && entries.iter().zip(before).all(|(e, old)| (e ^ old) & SHAPE == 0)
}

fn sized_for(count: u32, words: usize, at: usize) -> bool {
    words == count.max(1) as usize && at == words
}

fn vertices_fit(first: u32, count: u32, stride: u64, size: u64) -> bool {
    let last = u64::from(first) + u64::from(count);
    match last.checked_mul(stride) {
        Some(len) => len <= size,
        None => false,
    }
}

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    roots[slot] = root;
}

impl State {
    pub(crate) fn borrow_worked(&mut self) {
        if !self.borrowed && crate::ownmem::state_on() && self.swap_worked() {
            self.borrowed = true;
            crate::ownmem::borrowed();
        }
        if !self.borrowed_bound && self.host_roots == [0; 2] && crate::listbinds::on() && self.swap_bound() {
            self.borrowed_bound = true;
            crate::listbinds::borrowed();
        }
    }

    fn swap_bound(&mut self) -> bool {
        BOUND
            .try_with(|bound| {
                let bound = &mut *bound.borrow_mut();
                std::mem::swap(&mut self.root_views, &mut bound.root_views);
                std::mem::swap(&mut self.sent, &mut bound.sent);
            })
            .is_ok()
    }

    pub(crate) fn closed(&mut self) {
        crate::ownmem::closed(|| self.worked_in());
        if std::mem::take(&mut self.borrowed_bound) {
            self.root_views.clear();
            self.host_roots = [0; 2];
            self.swap_bound();
        }
        if !std::mem::take(&mut self.borrowed) {
            return;
        }
        self.seen.clear();
        self.table_slots
            .iter_mut()
            .flatten()
            .filter(|s| s.used)
            .for_each(SlotTable::forget);
        for (_, mut b) in self.persistent.drain() {
            if self.built_pool.len() < WORKED_POOL_MOST {
                b.reuse();
                self.built_pool.push(b);
            }
        }
        self.entry_cache.invalidate();
        self.scratch.clear();
        self.kept_list = 0;
        self.kept_ptrs.clear();
        self.noted_pipelines.clear();
        self.swap_worked();
    }

    fn swap_worked(&mut self) -> bool {
        use std::mem::swap;
        WORKED
            .try_with(|worked| {
                let worked = &mut *worked.borrow_mut();
                swap(&mut self.seen, &mut worked.seen);
                swap(&mut self.table_slots, &mut worked.table_slots);
                swap(&mut self.persistent, &mut worked.persistent);
                swap(&mut self.built_pool, &mut worked.built_pool);
                swap(&mut self.entry_cache, &mut worked.entry_cache);
                swap(&mut self.scratch, &mut worked.scratch);
                swap(&mut self.kept_ptrs, &mut worked.kept_ptrs);
                swap(&mut self.noted_pipelines, &mut worked.noted_pipelines);
            })
            .is_ok()
    }

    fn worked_in(&self) -> Option<(usize, u64)> {
        let cache = self.entry_cache.slots.as_deref().map(|s| (s.as_ptr() as usize, size_of_val(s)));
        let slots = self.table_slots.iter().find(|s| !s.is_empty()).map(|s| (s.as_ptr() as usize, 0));
        let (at, cached) = cache.filter(|_| self.entry_cache.list_id != 0).or(slots)?;
        let used = self.table_slots.iter().flatten().filter(|s| s.used);
        let tables: usize = used
            .map(|s| {
                let others: usize = s.others.iter().flatten().map(|b| b.bytes_used()).sum();
                size_of::<SlotTable>() + s.built.bytes_used() + others
            })
            .chain(self.persistent.values().map(|b| b.bytes_used()))
            .sum();
        let sets = 8 * (self.kept_ptrs.len() + self.noted_pipelines.len());
        Some((at, (cached + tables + sets + self.seen.bytes_used()) as u64))
    }

    pub(crate) fn may_pass_over(&self, indirect: bool) -> bool {
        let Some(p) = crate::pipeline::peek_host_pipeline(self.pipeline as This) else { return false };
        if crate::flip::on(crate::ablate::ANY_DRAW) {
            return crate::ablate::out_unbound(p, self.depth != 0);
        }
        !indirect && crate::ablate::may_go(p)
    }

    fn bind_root_if_changed(&mut self, compute: bool, root: usize, set: impl FnOnce()) {
        if self.host_roots[usize::from(compute)] != root {
            set();
            self.host_roots[usize::from(compute)] = root;
            self.sent.begin(compute);
        }
    }

    pub(crate) fn bound_objects(&self) -> [This; 3] {
        [self.pipeline, self.heaps[0], self.heaps[1]].map(|o| o as This)
    }

    pub(crate) fn reset(&mut self, pipeline: This) {
        if !std::mem::take(&mut self.recycled_clean) {
            self.clear();
        }
        self.pipeline = pipeline as usize;
        self.cached_pipeline = None;
    }

    #[inline]
    fn cached_pipeline(&self) -> Option<&'static HostPipeline> {
        let ptr = self.cached_pipeline_id()?;
        Some(unsafe { &*(ptr as *const HostPipeline) })
    }

    #[inline]
    fn cached_pipeline_id(&self) -> Option<usize> {
        let (id, ptr) = self.cached_pipeline?;
        (self.pipeline != 0 && id == self.pipeline && ptr != 0).then_some(ptr)
    }

    #[inline]
    fn resolved_pipeline(&mut self) -> Option<&'static HostPipeline> {
        if let Some(p) = self.cached_pipeline() {
            return Some(p);
        }
        if self.pipeline == 0 {
            return None;
        }
        let p = crate::pipeline::host_pipeline(self.pipeline as This)?;
        self.cached_pipeline = Some((self.pipeline, std::ptr::from_ref(p) as usize));
        Some(p)
    }

    #[inline]
    pub(crate) fn mark_used(&mut self) {
        self.recycled_clean = false;
    }

    pub(crate) fn clear_for_recycle(&mut self) {
        self.clear();
        self.recycled_clean = true;
    }

    pub(crate) fn flush_kept(&mut self, list: &HostList) {
        if self.kept_list == list.id() && !self.kept_unk.is_empty() {
            list.keep_batch(&mut self.kept_unk);
        }
    }

    #[inline]
    fn keep_unk(&mut self, list: &HostList, id: usize, unk: Option<&windows::core::IUnknown>) {
        if self.kept_ptrs.insert(id)
            && let Some(unk) = unk
        {
            if self.kept_list == list.id() {
                self.kept_unk.push(KeptUnk(id, unk.clone()));
            } else {
                list.keep(unk);
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        use crate::host::Reuse;
        let State {
            hud_radar_group,
            pipeline,
            cached_pipeline,
            heaps,
            graphics,
            compute,
            vertex,
            index,
            targets,
            depth,
            targets_key,
            depth_state,
            targets_noted,
            topology,
            topology_set,
            target_handles,
            depth_handle,
            targets_set,
            foveated,
            target_views,
            depth_view,
            viewports,
            viewports_set,
            scissors,
            scissors_set,
            scissors_emptied,
            hud_scissors,
            blend,
            stencil,
            depth_bounds,
            quad_mask,
            quad_classed,
            quad_bits,
            #[cfg(feature = "diagnostics")]
            quad_unused,
            #[cfg(feature = "diagnostics")]
            views,
            raw_binding,
            host_pipeline,
            host_depth_bias,
            host_roots,
            sent: _,
            host_heaps,
            heap_tables,
            windows_waited,
            dynamic,
            held,
            live,
            seen,
            root_uav_slots,
            table_slots,
            persistent,
            built_pool,
            lent,
            singles,
            bundles,
            root_views,
            list_views,
            last_list_view,
            tables_gone,
            upload_blocks,
            part,
            scratch,
            memo,
            refreshes,
            input_vertex,
            input_index,
            entry_cache,
            input_copies,
            host_input,
            recycled_clean,
            kept_list,
            kept_ptrs,
            noted_pipelines,
            kept_unk,
            borrowed,
            borrowed_bound,
        } = self;
        for &(heap, first, n) in dynamic.iter() {
            crate::descriptor::release_dynamic(heap, first, n);
        }
        *hud_radar_group = 0;
        *pipeline = 0;
        *cached_pipeline = None;
        *heaps = [0; 2];
        graphics.reuse();
        compute.reuse();
        *vertex = [VertexView::default(); 32];
        *index = IndexView::default();
        targets.reuse();
        *depth = 0;
        *targets_key = 0;
        *depth_state = 0;
        *targets_noted = None;
        *topology = 0;
        *topology_set = false;
        target_handles.reuse();
        *depth_handle = 0;
        *targets_set = false;
        *foveated = crate::vrs::Fovea::default();
        target_views.reuse();
        *depth_view = None;
        viewports.reuse();
        *viewports_set = false;
        scissors.reuse();
        *scissors_set = false;
        *scissors_emptied = false;
        hud_scissors.reuse();
        *blend = None;
        *stencil = None;
        *depth_bounds = None;
        *quad_mask = None;
        *quad_classed = None;
        *quad_bits = 0;
        #[cfg(feature = "diagnostics")]
        {
            *quad_unused = false;
        }
        #[cfg(feature = "diagnostics")]
        views.reuse();
        *raw_binding = None;
        *host_pipeline = 0;
        *host_depth_bias = None;
        *host_roots = [0; 2];
        *host_heaps = [0; 2];
        *heap_tables = [(0, [0; 2], 0); 2];
        *windows_waited = 0;
        dynamic.reuse();
        held.reuse();
        live.end();
        seen.clear();
        root_uav_slots.reuse();
        table_slots
            .iter_mut()
            .flatten()
            .filter(|s| s.used)
            .for_each(SlotTable::forget);
        for (_, mut b) in persistent.drain() {
            b.reuse();
            if built_pool.len() < BUILT_POOL_MOST {
                built_pool.push(b);
            }
        }
        persistent.reuse();
        if let Some(b) = lent.as_mut() {
            b.reuse();
        }
        bundles.clear();
        singles.0 = 0;
        singles.1.reuse();
        root_views.clear();
        list_views.reuse();
        *last_list_view = None;
        *tables_gone = false;
        upload_blocks.reuse();
        *part = 0;
        scratch.clear();
        memo.clear();
        refreshes.clear();
        *input_vertex = None;
        *input_index = None;
        entry_cache.invalidate();
        host_input.clear();
        input_copies.reuse();
        *recycled_clean = false;
        *kept_list = 0;
        kept_ptrs.clear();
        noted_pipelines.clear();
        kept_unk.reuse();
        *borrowed = false;
        *borrowed_bound = false;
    }

    pub(crate) fn upload_block(&mut self, at: u64, len: u64) {
        self.upload_blocks.push(at, len);
    }

    fn upload_block_at(&mut self, address: u64) -> Option<&mut UploadBlock> {
        self.upload_blocks.get_mut(address)
    }

    fn cache_topology(&mut self, topology: u32) -> bool {
        if self.topology_set && self.topology == topology {
            return false;
        }
        self.topology = topology;
        self.topology_set = true;
        true
    }

    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        if self.cache_topology(topology) {
            emit_topology(list, topology);
        }
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        self.pipeline = pipeline as usize;
        self.cached_pipeline = None;
        #[cfg(feature = "diagnostics")]
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::ResetUnused, 1);
        }
        self.quad_mask = None;
        self.quad_classed = None;
    }

    pub(crate) fn set_quad_mask(&mut self, mask: u64) {
        self.quad_mask = Some(mask);
        self.quad_classed = None;
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Set, 1);
            if mask != u64::MAX {
                quad_count(QuadN::SetOther, 1);
                self.quad_unused = true;
            }
            quad_value_seen(mask);
        }
    }

    fn quad_class(&mut self, p: &HostPipeline) -> Quad {
        let Some(mask) = self.quad_mask else {
            return Quad::Whole;
        };
        let key = std::ptr::from_ref(p) as usize;
        if let Some((k, class)) = self.quad_classed
            && k == key
        {
            return class;
        }
        let class = Self::quad_class_of(mask, p);
        self.quad_classed = Some((key, class));
        class
    }

    fn quad_class_of(mask: u64, p: &HostPipeline) -> Quad {
        let all = if p.samples >= 16 { 0xffff } else { (1u32 << p.samples) - 1 };
        let fields = [0, 1, 2, 3].map(|i| (mask >> (16 * i)) as u32 & all);
        if fields.iter().all(|&f| f == p.sample_mask & all) {
            return Quad::Whole;
        }
        let pixels = fields.iter().enumerate().fold(0, |b, (i, &f)| b | u32::from(f != 0) << i);
        Quad::Pixels(pixels, fields.iter().any(|&f| f != 0 && f != all))
    }

    fn is_masked_out(&mut self, p: &HostPipeline) -> bool {
        if self.quad_mask.is_none() {
            return false;
        }
        let out = matches!(self.quad_class(p), Quad::Pixels(0, _))
            && !p.stages.first().is_some_and(|s| s.translated().stores || s.translated().stores_images);
        #[cfg(feature = "diagnostics")]
        if out {
            quad_count(QuadN::Skipped, 1);
            self.quad_used();
        }
        out
    }

    fn masked_out(&mut self) -> bool {
        if self.quad_mask.is_none() {
            return false;
        }
        let Some(p) = self
            .cached_pipeline()
            .or_else(|| crate::pipeline::peek_host_pipeline(self.pipeline as This))
        else {
            return false;
        };
        self.is_masked_out(p)
    }

    fn quad_pipeline<'p>(&mut self, p: &'p HostPipeline) -> &'p HostPipeline {
        #[cfg(feature = "diagnostics")]
        if self.quad_mask.is_some() {
            self.quad_used();
        }
        let Quad::Pixels(pixels, _partial) = self.quad_class(p) else {
            return p;
        };
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Pixels0 as usize + pixels.count_ones() as usize, 1);
            if _partial {
                quad_count(QuadN::Partial, 1);
            }
        }
        match crate::pipeline::quad_pipeline(self.pipeline as This) {
            Some(v) if v.rects == p.rects && v.mesh == p.mesh => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Variant, 1);
                self.quad_bits = pixels;
                v
            }
            _ => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Whole, 1);
                p
            }
        }
    }

    #[cfg(feature = "diagnostics")]
    fn quad_used(&mut self) {
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::UsedSets, 1);
        }
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        self.heaps = [0; 2];
        self.heap_tables = Default::default();
        for &h in heaps {
            if !h.is_null() {
                let samplers = crate::descriptor::heap(h).samplers();
                self.heaps[usize::from(samplers)] = h as usize;
            }
        }
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        self.set_table_noted(compute, slot, handle, crate::tablefill::noted(handle));
    }

    pub(crate) fn set_table_noted(&mut self, compute: bool, slot: u32, handle: u64, noted: Option<u64>) {
        let slots = &mut self.table_slots[usize::from(compute)];
        let s = slot as usize;
        if slots.len() <= s {
            slots.resize_with(s + 1, SlotTable::default);
        }
        let at = &mut slots[s];
        at.used = true;
        if let Some(layout) = noted {
            at.built.filled(None);
            (at.table, at.described) = (handle, Described::Transient(layout));
        } else if at.table != handle || at.described == Described::None {
            (at.table, at.described, at.built.made) = (handle, crate::tablefill::unfilled(handle), false);
        }
        set(self.roots(compute), slot, Root::Table(handle));
    }

    pub(crate) fn set_table_told(&mut self, compute: bool, slot: u32, handle: u64, layout: u64, way: usize, same: u64) {
        let slots = &mut self.table_slots[usize::from(compute)];
        let s = slot as usize;
        if slots.len() <= s {
            slots.resize_with(s + 1, SlotTable::default);
        }
        let at = &mut slots[s];
        at.used = true;
        at.turn_to(way);
        at.built.filled(Some(same));
        (at.table, at.described) = (handle, Described::Transient(layout));
        set(self.roots(compute), slot, Root::Table(handle));
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64, size: u64) {
        set(self.roots(compute), slot, Root::View(address, size));
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        let roots = self.roots(compute);
        let s = slot as usize;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            set(roots, slot, Root::Constants(Vec::new()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            let end = offset as usize + values.len();
            if c.len() < end {
                c.resize(end, 0);
            }
            c[offset as usize..end].copy_from_slice(values);
        }
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        let mut changed = !crate::perf_flags::draw_state_dedup();
        for (i, v) in views.iter().enumerate() {
            if let Some(slot) = self.vertex.get_mut(start as usize + i)
                && *slot != *v
            {
                *slot = *v;
                changed = true;
            }
        }
        if changed {
            self.input_vertex = None;
        }
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        let mut changed = !crate::perf_flags::draw_state_dedup();
        for slot in self.vertex.iter_mut().skip(start as usize).take(count as usize) {
            if *slot != VertexView::default() {
                *slot = VertexView::default();
                changed = true;
            }
        }
        if changed {
            self.input_vertex = None;
        }
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        let next = view.copied().unwrap_or_default();
        if !crate::perf_flags::draw_state_dedup() || self.index != next {
            self.input_index = None;
        }
        self.index = next;
    }

    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        if crate::host::host().is_none() {
            return;
        }
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.target_views.clear();
        for &h in handles {
            match crate::descriptor::rtv_record(h) {
                Some(record) => self.target_views.push(record),
                None => once!(
                    handle = format_args!("{h:#x}"),
                    "render target: no recorded view"
                ),
            }
        }
        self.depth_view = crate::descriptor::dsv_record(depth);
        if self.depth_view.is_some_and(|record| crate::resource::depth_and_unordered(record.resource)) {
            crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
        }
        self.targets_viewed(list);
        crate::ray_regen::targets_set(&self.target_views, self.depth_view.map(|record| record.resource));
    }

    fn targets_viewed(&mut self, list: &HostList) {
        let Some(host) = crate::host::host() else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        self.targets_noted = None;
        self.targets.clear();
        let mut rtvs = std::mem::take(&mut self.scratch.rtvs);
        rtvs.clear();
        for record in &self.target_views {
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    rtvs.push(host.rtv(rtvs.len() as u32, None, Some(&desc)));
                }
                continue;
            };
            self.targets.push(record.resource as usize);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            rtvs.push(host.rtv(rtvs.len() as u32, Some(texture), record.desc().as_ref()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let dsv = self.depth_view.and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            self.depth = record.resource as usize;
            self.depth_state = depth_state(texture, record.depth_desc().as_ref());
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some(host.dsv(texture, record.depth_desc().as_ref()))
        });
        self.targets_key = self.targets.iter().fold(self.depth as u64, |key, &t| key.rotate_left(17) ^ t as u64) << 2 | 2;
        let (views, depth) = (rtvs.as_slice(), dsv.as_ref());
        crate::ablate::issue(move || unsafe {
            list.list.OMSetRenderTargets(
                views.len() as u32,
                (!views.is_empty()).then_some(views.as_ptr()),
                false,
                depth.map(std::ptr::from_ref),
            )
        });
        if crate::vrs::on() || self.foveated.bound {
            let first = self.targets.first().and_then(|&t| crate::resource::host_resource(t as crate::object::This));
            crate::vrs::targets(list, &mut self.foveated, first, &self.target_views);
        }
        self.scratch.rtvs = rtvs;
        if crate::rr::gbuffer::active(self.target_views.len(), self.depth != 0) {
            let mut slots = std::mem::take(&mut self.scratch.gbuffer);
            slots.clear();
            slots.extend(self.target_views.iter().map(|record| {
                let format = record.desc().map_or(0, |d| d.Format.0 as u32);
                (record.resource as usize, format)
            }));
            crate::rr::gbuffer::bound(&slots, self.depth);
            self.scratch.gbuffer = slots;
        }
    }

    fn targets_name(&self) -> std::borrow::Cow<'static, str> {
        let first = self.targets.first().copied().or((self.depth != 0).then_some(self.depth));
        let Some(texture) = first.and_then(|t| crate::resource::host_resource(t as crate::object::This)) else {
            return "draws, no target".into();
        };
        let desc = unsafe { texture.GetDesc() };
        let depth = if self.depth != 0 { " and depth" } else { "" };
        match self.targets.len() {
            0 => format!("draws {}x{}, depth only", desc.Width, desc.Height).into(),
            1 => format!("draws {}x{}, 1 target{depth}", desc.Width, desc.Height).into(),
            n => format!("draws {}x{}, {n} targets{depth}", desc.Width, desc.Height).into(),
        }
    }

    fn cache_viewports(&mut self, viewports: &[D3D12_VIEWPORT]) -> bool {
        if !self.viewports.is_empty() && viewports_eq(&self.viewports, viewports) {
            return false;
        }
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        self.viewports_set = true;
        true
    }

    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        if self.cache_viewports(viewports) {
            crate::draw::viewports(list, viewports);
        }
    }

    fn cache_scissors(&mut self, rects: &[RECT]) -> bool {
        if !self.scissors.is_empty() && rects_eq(&self.scissors, rects) {
            return false;
        }
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        self.scissors_set = true;
        true
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        if self.cache_scissors(rects) {
            self.scissors_emptied = false;
            crate::draw::scissors(list, rects);
        }
    }

    fn cache_blend_factor(&mut self, factor: Option<&[f32; 4]>) -> bool {
        if let (Some(prev), Some(next)) = (self.blend, factor)
            && f32_array_eq(&prev, next)
        {
            return false;
        }
        self.blend = factor.copied();
        true
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        if self.cache_blend_factor(factor) {
            crate::draw::blend_factor(list, factor);
        }
    }

    fn cache_stencil_ref(&mut self, reference: u32) -> bool {
        if self.stencil == Some(reference) {
            return false;
        }
        self.stencil = Some(reference);
        true
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        if self.cache_stencil_ref(reference) {
            crate::draw::stencil_ref(list, reference);
        }
    }

    fn cache_depth_bounds(&mut self, min: f32, max: f32) -> bool {
        if let Some(prev) = self.depth_bounds
            && f32_array_eq(&prev, &[min, max])
        {
            return false;
        }
        self.depth_bounds = Some([min, max]);
        true
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        if self.cache_depth_bounds(min, max) {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    pub(crate) fn host_compute_lost(&mut self) {
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
    }

    pub(crate) fn replay(&mut self, list: &HostList) {
        self.mark_used();
        crate::cardzones::own(list, crate::cardzones::START);
        self.part += 1;
        for block in &mut self.upload_blocks.entries {
            block.copy = None;
        }
        self.set_again(list);
    }

    pub(crate) fn after_foreign(&mut self, list: &HostList) {
        list.note_gpu_work();
        self.set_again(list);
    }

    fn viewports_to_replay(&self) -> Option<&[D3D12_VIEWPORT]> {
        self.viewports_set.then_some(self.viewports.as_slice())
    }

    fn scissors_to_replay(&self) -> Option<&[RECT]> {
        self.scissors_set.then_some(self.scissors.as_slice())
    }

    fn set_again(&mut self, list: &HostList) {
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        self.input_vertex = None;
        self.input_index = None;
        self.host_input.clear();
        self.scissors_emptied = false;
        if list.compute {
            return;
        }
        if self.targets_set {
            self.targets_viewed(list);
        } else {
            unsafe { list.list.OMSetRenderTargets(0, None, false, None) };
        }
        if self.topology_set {
            emit_topology(list, self.topology);
        }
        if let Some(viewports) = self.viewports_to_replay() {
            crate::draw::viewports(list, viewports);
        }
        if let Some(scissors) = self.scissors_to_replay() {
            crate::draw::scissors(list, scissors);
        }
        if let Some(factor) = self.blend {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some(reference) = self.stencil {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some([min, max]) = self.depth_bounds {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            (Some(Root::Table(handle)), RootType::Table) => match self.heap_of(*handle) {
                Some(heap) => (handle - heap.start) as u32,
                None => {
                    once!(
                        handle = format_args!("{handle:#x}"),
                        "descriptor table: outside the bound heaps, read as 0"
                    );
                    0
                }
            },
            (Some(Root::Constants(c)), RootType::Constants) => {
                c.get(dword as usize).copied().unwrap_or(0)
            }
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    "root argument: a shader reads one the title did not set, it reads 0"
                );
                0
            }
        }
    }

    fn bundle_handle(
        &mut self,
        compute: bool,
        bundle: &crate::pipeline::host::Bundle,
    ) -> Option<u64> {
        use leila_shader::emit::promote::Class;
        let &(class, table, dword) = bundle.entries.first()?;
        if class.is_sampler() {
            if self.heaps[1] == 0 { return None }
            let host = crate::descriptor::heap(self.heaps[1] as This).host()?;
            let base = if class == Class::HeapSampler {
                0
            } else {
                self.scratch.made.iter().find(|m| m.0 == table).map(|m| m.1)
                    .unwrap_or_else(|| self.user_value(compute, table, RootType::Table, 0))
            };
            return Some(host.gpu_handle((base.wrapping_add(dword * 4) >> 4).min(2047)).ptr);
        }
        if self.heaps[0] == 0 { return None }
        let heap = crate::descriptor::heap(self.heaps[0] as This);
        let host = heap.host()?;
        let mut slots = [0; 64];
        let slots = slots.get_mut(..bundle.entries.len())?;
        let limit = leila_shader::emit::view_heap_limit();
        for (out, &(class, table, dword)) in slots.iter_mut().zip(&bundle.entries) {
            let base = self.scratch.made.iter().find(|m| m.0 == table)?.1;
            let placed = self.scratch.starts.iter().find(|p| p.slot == table)?;
            if placed.offset.checked_mul(8) != Some(u64::from(base)) { return None }
            base.checked_add(dword * 4)?;
            let word = self.placed_word(compute, table, dword)?;
            let slot = if class == Class::Raw && word & leila_shader::emit::CONSTANTS_IN_HEAP != 0 {
                leila_shader::emit::heap_view_slot()
            } else {
                word
            };
            *out = if limit != 0 { slot.min(limit) } else { slot };
        }
        if slots.iter().enumerate().all(|(i, &s)| s == slots[0].wrapping_add(i as u32)) {
            return Some(host.gpu_handle(slots[0]).ptr);
        }
        let run = host.copy_table(slots)?;
        let handle = host.gpu_handle(run.first).ptr;
        self.bundles.0.push(run);
        Some(handle)
    }

    fn fixed_texture(&self, compute: bool, table: u8, dword: u32) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        let heap = crate::descriptor::heap(self.heaps[0] as This);
        let views = heap.host()?;
        let word = self.placed_word(compute, table, dword).unwrap_or_else(|| views.title_null());
        let limit = leila_shader::emit::view_heap_limit();
        Some(views.gpu_handle(if limit == 0 { word } else { word.min(limit) }))
    }

    fn gi_view(&self, compute: bool, slot: u8, dword: u32) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        let heap = crate::descriptor::heap(self.heaps[0] as This);
        let host = heap.host()?;
        let index = self.placed_word(compute, slot, dword).unwrap_or_else(|| host.title_null());
        Some(host.gpu_handle(index.min(999_999)))
    }

    fn placed_word(&self, compute: bool, slot: u8, dword: u32) -> Option<u32> {
        let p = self.scratch.starts.iter().find(|p| p.slot == slot)?;
        self.word_at(compute, p, dword)
    }

    fn direct_base(&self, compute: bool, slot: u8, dword: u32, shift: bool) -> u32 {
        let Some(word) = self.placed_word(compute, slot, dword) else { return 0 };
        direct_base_of(word, shift, |index| {
            if self.heaps[0] == 0 {
                return 0;
            }
            crate::descriptor::heap(self.heaps[0] as This).host().map_or(0, |heap| heap.shift_held(index))
        })
    }

    fn draw_words(&self, list: &HostList, t: &crate::pipeline::Translated, compute: bool) -> Option<u64> {
        let mut words = [0u32; leila_shader::emit::promote::wide_views::MOST];
        let len = fill_draw_words(&mut words, &t.host.user_data, |slot, dword| {
            let (placed, &(_, base)) = self.scratch.starts.iter().zip(&self.scratch.made).find(|(p, _)| p.slot == slot)?;
            placed.direct_address(base, dword).then(|| self.word_at(compute, placed, dword))?
        }, |slot, dword, shift| self.direct_base(compute, slot, dword, shift))?;
        let (_, _, gpu, data) = list.scratch_view(len as u64 * 4)?;
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), data.cast::<u32>(), len) };
        Some(gpu)
    }

    fn word_at(&self, compute: bool, p: &Placed, dword: u32) -> Option<u32> {
        let k = (dword / 8) as usize;
        if k >= p.len {
            return None;
        }
        match p.source {
            Source::Table(at) => self.built_ref(compute, at).words.get(k).copied(),
            Source::Own(start) => self.scratch.words.get(start + k).copied(),
        }
    }

    fn structure_view_address(&self, compute: bool, slot: u8, dword: u32) -> Option<u64> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return None;
        };
        crate::descriptor::view(table + u64::from(dword) * 4).as_ref().and_then(crate::bvh::structure_view)
    }

    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use leila_shader::emit::{
            USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK, USER_VIEW_ADDRESS, USER_VIEW_BIAS,
            USER_ZERO,
        };
        if let Some(k) = leila_shader::emit::root_srv::size_slot(kind) {
            return self.root_views.get(k).bytes;
        }
        if kind == USER_GROUP_BASE {
            return 0;
        }
        if kind == USER_ZERO {
            return 0;
        }
        if kind == USER_QUAD_MASK {
            return self.quad_bits;
        }
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        if kind == USER_VIEW_BIAS {
            return view_bias(self.roots_ref(compute), &self.upload_blocks, slot, |a| {
                crate::descriptor::host::find_in_list(a, 1)
            });
        }
        if kind.wrapping_sub(leila_shader::emit::sites::USER_RTAS) < u32::from(leila_shader::emit::sites::RTAS_VIEWS) {
            return 0;
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, "host value: a shader reads one this build does not know, it reads 0");
            return 0;
        }
        let view = match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        let address = view
            .as_ref()
            .and_then(|view| {
                crate::descriptor::host::buffer_range(view)
                    .map(|range| range.0)
                    .or_else(|| crate::bvh::structure_view(view))
            })
            .unwrap_or(0);
        if address == 0 {
            once!(slot, dword, view = ?view, "buffer view address: a shader takes it of a view that is not there, it reads 0");
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    fn memory_ready(
        &mut self,
        list: &HostList,
        compute: bool,
        writes: bool,
    ) -> Option<crate::memory::Ready> {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        let mut addresses = std::mem::take(&mut self.scratch.addresses);
        let mut constants = std::mem::take(&mut self.scratch.constants);
        addresses.clear();
        constants.clear();
        for root in self.roots_ref(compute) {
            match root {
                Root::View(address, _) => addresses.push(*address),
                Root::Constants(values) => constants.extend_from_slice(values),
                _ => {}
            }
        }
        let ready = crate::memory::ready(list, heap, &addresses, &constants, writes);
        self.scratch.addresses = addresses;
        self.scratch.constants = constants;
        ready
    }

    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    fn note_hair_tables(&self, p: &HostPipeline) {
        if !p.stages.first().is_some_and(|s| crate::hairtables::resolves(&s.shader.hash)) {
            return;
        }
        if let Some(&Root::Table(first)) = self.compute.first() {
            crate::hairtables::note(crate::hairtables::VIEWS_AT.map(|at| {
                self.heap_of(first + at).and_then(|_| crate::descriptor::view(first + at))
            }));
        }
    }

    fn prepare(&mut self, list: &HostList, indexed: bool) -> Prepare {
        self.prepare_for(list, indexed, false)
    }

    fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> Prepare {
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return Prepare::Dropped;
        }
        let Some(p) = self.resolved_pipeline() else {
            return Prepare::Dropped;
        };
        if self.is_masked_out(p) {
            return Prepare::MaskedOut;
        }
        self.prepare_with(list, p, indexed, mesh)
    }

    fn prepare_with(&mut self, list: &HostList, p: &HostPipeline, indexed: bool, mesh: bool) -> Prepare {
        if p.compute || p.mesh != mesh {
            once!(mesh, "draw: a draw or mesh dispatch with another kind of pipeline is dropped");
            return Prepare::Dropped;
        }
        if indexed && !mesh && self.topology == RECTANGLES && !p.rects {
            once!("rectangles: indexed ones not drawn");
            return Prepare::Dropped;
        }
        if p.rects && self.topology != RECTANGLES {
            once!("rectangle pipeline: drawn with another topology");
        }
        let p = self.quad_pipeline(p);
        if !self.bind(list, p, false) {
            return Prepare::Dropped;
        }
        if !self.input_buffers(list, p.slots, indexed) {
            return Prepare::Dropped;
        }
        self.targets_used(list);
        if crate::vrs::on() || self.foveated.bound {
            crate::vrs::draw(list, &mut self.foveated, p, self.depth != 0, &self.viewports);
        }
        #[cfg(feature = "diagnostics")]
        {
            use std::hash::{Hash, Hasher};
            let mut key = std::collections::hash_map::DefaultHasher::new();
            (&self.target_handles, self.depth_handle).hash(&mut key);
            crate::barriers::drawn(list, key.finish());
        }
        Prepare::Ready
    }

    fn input_buffers(&mut self, list: &HostList, slots: u32, indexed: bool) -> bool {
        let l = &list.list;
        let at = (list.refresh_key(), crate::descriptor::stage::seq(), crate::frame::current());
        let vertex_key = (at.0, at.1, at.2, slots);
        let index_key = (at.0, at.1, at.2, 0);
        let vertex_stands = self.input_vertex == Some(vertex_key);
        let index_stands = !indexed || self.input_index == Some(index_key);
        for (index, shadow, address, len) in &self.input_copies {
            let (stands, who) = if *index { (indexed && index_stands, Who::Index) } else { (vertex_stands, Who::Vertex) };
            if stands {
                shadow.used_by(list, *address, *len, Ask::sized(who, *len));
            }
        }
        #[cfg(feature = "diagnostics")]
        INPUT_SETS[usize::from(vertex_stands && index_stands)].fetch_add(1, Ordering::Relaxed);
        if !vertex_stands {
            self.input_vertex = None;
            self.input_copies.retain(|c| c.0);
            let mut whole = true;
            let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
            let mut count = 0;
            for (slot, (view, &v)) in views.iter_mut().zip(&self.vertex).enumerate() {
                if slots & 1 << slot == 0 {
                    continue;
                }
                count = slot + 1;
                if v.address == 0 || v.size == 0 {
                    continue;
                }
                let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Vertex) else {
                    whole = false;
                    continue;
                };
                let size = backed_view_size(v.size, shadow.left(v.address));
                if size == 0 {
                    once!(
                        "vertex buffer view: left unbound, its host copy has no bytes at the view's address"
                    );
                    whole = false;
                    continue;
                }
                if size < v.size {
                    once!("vertex buffer view: cut to the bytes its host copy has");
                }
                self.refreshes
                    .refresh(list, &shadow, v.address, u64::from(size), Ask::sized(Who::Vertex, u64::from(size)));
                *view = D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: shadow.gpu(v.address),
                    SizeInBytes: size,
                    StrideInBytes: v.stride,
                };
                self.input_copies
                    .push((false, shadow, v.address, u64::from(size)));
            }
            let dedup = crate::perf_flags::draw_state_dedup();
            if count > 0 && !(dedup && vertex_views_match(&self.host_input.vertex, self.host_input.vertex_count, &views[..count])) {
                let views = &views[..count];
                crate::ablate::issue(move || unsafe { l.IASetVertexBuffers(0, Some(views)) });
                if dedup {
                    self.host_input.vertex[..count].copy_from_slice(&views[..count]);
                    self.host_input.vertex_count = count as u8;
                }
            }
            if whole {
                self.input_vertex = Some(vertex_key);
            }
        }
        if !index_stands {
            self.input_index = None;
            self.input_copies.retain(|c| !c.0);
            let v = self.index;
            let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Index) else {
                return false;
            };
            let Some(size) = index_view_size(v.size, shadow.left(v.address)) else {
                once!(
                    "index buffer view: dropped the draw, its host copy has no bytes at the view's address"
                );
                return false;
            };
            if size < v.size {
                once!("index buffer view: cut to the bytes its host copy has");
            }
            self.refreshes
                .refresh(list, &shadow, v.address, u64::from(size), Ask::sized(Who::Index, u64::from(size)));
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: size,
                Format: DXGI_FORMAT(v.format as i32),
            };
            let dedup = crate::perf_flags::draw_state_dedup();
            if !(dedup && index_view_match(self.host_input.index, view)) {
                crate::ablate::issue(|| unsafe { l.IASetIndexBuffer(Some(&view)) });
                if dedup {
                    self.host_input.index = Some(view);
                }
            }
            self.input_copies.push((true, shadow, v.address, u64::from(size)));
            self.input_index = Some(index_key);
        }
        true
    }

    fn targets_used(&mut self, list: &HostList) {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        const RENDER_TARGET: u32 = 0x4;
        let depth_state = if self.depth == 0 { 0 } else { self.depth_state };
        if self.targets_noted == Some((list.uses_key(), depth_state)) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::TARGETS_SKIPPED, 1);
                self.check_targets(list, RENDER_TARGET, depth_state);
            }
            return;
        }
        for &t in &self.targets {
            crate::list::uses(list, t as This, RENDER_TARGET);
        }
        if self.depth != 0 {
            crate::list::uses(list, self.depth as This, depth_state);
        }
        self.targets_noted = Some((list.uses_key(), depth_state));
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::TARGETS_NOTED, 1);
    }

    #[cfg(feature = "diagnostics")]
    fn check_targets(&self, list: &HostList, target_state: u32, depth_state: u32) {
        use crate::descriptor::host::drawstat;
        let wanted = self
            .targets
            .iter()
            .map(|&t| (t, target_state))
            .chain((self.depth != 0).then_some((self.depth, depth_state)));
        for (t, state) in wanted {
            let Some(copy) = crate::resource::host_copy_made(t as This) else { continue };
            drawstat::add(drawstat::TARGETS_COMPARED, 1);
            let want = crate::host::use_class(crate::host::legal_for(copy.flags(), state));
            let found = list.last_use(&copy);
            if found == Some(want) {
                continue;
            }
            drawstat::add(drawstat::TARGETS_DIFFERENT, 1);
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
                tracing::warn!(
                    texture = format_args!("{t:#x}"),
                    wanted = format_args!("{want:#x}"),
                    found = ?found,
                    key = ?list.uses_key(),
                    "bind path check: a draw skipped the note of its targets with a target last used otherwise (the \
                     first 16 are said)"
                );
            }
        }
    }

    pub(crate) fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        let Some((fallback, stock)) = p.table_fallback.as_ref()
            .and_then(|f| f.stock.as_ref().map(|stock| (f, stock))) else {
            return self.bind_variant(list, p, compute);
        };
        crate::descriptor::host::bind_or_wait(p, stock, |variant| {
            if !self.bind_variant(list, variant, compute) {
                self.bundles.clear();
                self.sent.begin(compute);
                return false;
            }
            if !self.bundles.0.is_empty() {
                let held = list.bundles.get_or_init(Default::default);
                held.lock().unwrap_or_else(|e| e.into_inner()).commit(&mut self.bundles);
            }
            true
        }, || fallback.prepare_stock(p))
    }

    fn bind_variant(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        let _zone = leila_tracy::zone_fine!("draw: bind (pipeline, roots, tables)");
        let _memo = crate::descriptor::host::copy_memo()
            .then(|| crate::descriptor::host::memo_scope(std::ptr::from_ref(list) as usize));
        if list.pass_state_left() {
            self.set_again(list);
        }
        if compute || crate::cardzones::draws_by_pipeline() {
            crate::cardzones::mark(list, p.pso.as_raw() as u64, || crate::cardzones::pipeline(p));
        } else {
            crate::cardzones::mark(list, self.targets_key | 2, || self.targets_name());
        }
        let l = &list.list;
        let together = crate::listbinds::on();
        CAST_USE.with_borrow_mut(CastUse::clear);
        #[cfg(feature = "diagnostics")]
        self.watch_picks(p, compute);
        if self.host_heaps != self.heaps {
            let mut heaps: [Option<ID3D12DescriptorHeap>; 2] = [None, None];
            let mut n = 0usize;
            for &h in &self.heaps {
                if h != 0
                    && let Some(host_heap) = crate::descriptor::heap(h as This).host()
                {
                    list.keep(&host_heap.heap);
                    if n < heaps.len() {
                        heaps[n] = Some(host_heap.heap.clone());
                        n += 1;
                    }
                }
            }
            let heaps = &heaps[..n];
            crate::ablate::issue(move || unsafe { l.SetDescriptorHeaps(heaps) });
            self.host_heaps = self.heaps;
            self.host_roots = [0; 2];
        }
        let root = p.root.as_raw() as usize;
        let root_changed = self.host_roots[usize::from(compute)] != root;
        self.bind_root_if_changed(compute, root, || {
            crate::ablate::issue(move || unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                }
            });
        });
        let list_id = list.id();
        if self.kept_list != list_id {
            self.kept_list = list_id;
            self.kept_ptrs.clear();
            self.noted_pipelines.clear();
            self.kept_unk.clear();
        }
        if p.table_fallback.is_none() {
            self.bind_stage_pso(list, p, None);
        } else if root_changed {
            self.keep_unk(list, root, p.root_unk.as_ref());
        }
        let mut use_tables = false;
        let mut eligible = false;
        let mut miss = 5;
        let mut cbv_miss = crate::root_srv::CbvMiss::NoTable;
        for stage in &p.stages {
            let t = stage.translated();
            let plan = stage.plan_now(together);
            let users = plan.users.as_deref().unwrap_or(&t.host.user_data);
            #[cfg(feature = "diagnostics")]
            let _fed = crate::heapfeed::Binding::stage(stage.shader.stage, &stage.shader.hash);
            #[cfg(feature = "diagnostics")]
            if plan.memory || plan.structures {
                crate::bvh::walker_bound(&stage.shader.hash);
            }
            if stage.walks_listed {
                crate::rt::walks_bound(&stage.shader.hash);
            }
            if stage.heap_structures && !crate::rt::heap_structures(list, &stage.shader.hash) {
                return false;
            }
            if plan.memory && !plan.structures && !crate::rt::walks_unbuilt(&stage.shader.hash) {
                return false;
            }
            STORES.set(t.stores);
            #[cfg(feature = "diagnostics")]
            crate::nullviews::begin();
            let mut made = std::mem::take(&mut self.scratch.made);
            made.clear();
            let list_view = if plan.lists {
                match self.table_lists(list, t, plan, compute, &mut made) {
                    Some(view) => Some(view),
                    None => {
                        made.clear();
                        made.push((0, u32::MAX));
                        None
                    }
                }
            } else {
                #[cfg(feature = "diagnostics")]
                if !plan.table_used.is_empty() {
                    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_NONE, 1);
                }
                self.sampler_tables(list, &plan.table_used, compute);
                None
            };
            #[cfg(feature = "diagnostics")]
            crate::nullviews::end(stage.shader.stage, &stage.shader.hash);
            STORES.set(true);
            if made.iter().any(|m| m.1 == u32::MAX) {
                once!(
                    "draw: its tables' lists could not be made (a table nothing described, no scratch memory or \
                     no free slot)"
                );
                return false;
            }
            let writes = t.stores;
            let memory = if plan.memory {
                let writes = writes && t.stores_by_address;
                let Some(ready) = self.memory_ready(list, compute, writes) else {
                    once!("draw: dropped, its shader reads title memory by address and no view heap holds its views");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            if let Some((param, dwords)) = stage.user_data {
                let dwords = dwords as usize;
                let mut stack_values = [0u32; 64];
                let mut heap_values = if dwords > stack_values.len() {
                    let mut v = std::mem::take(&mut self.scratch.values);
                    v.clear();
                    v.resize(dwords, 0);
                    Some(v)
                } else {
                    None
                };
                let values: &mut [u32] = match heap_values.as_mut() {
                    Some(v) => v.as_mut_slice(),
                    None => &mut stack_values[..dwords],
                };
                for u in users {
                    if leila_shader::emit::promote::bundle(u).is_some()
                        || leila_shader::emit::promote::direct(u).is_some()
                        || leila_shader::emit::promote::wide_views::word(u).is_some() { continue }
                    if let Some(k) = leila_shader::emit::promote::cbv_index(u) {
                        values[u.index as usize] = self.root_views.get(k).cbv_row();
                        continue;
                    }
                    if leila_shader::emit::promote::view(u).is_some()
                        || u.root == RootType::Other(crate::shader_replace::gi::WORD)
                    {
                        values[u.index as usize] = self.placed_word(compute, u.slot, u.dword).unwrap_or(0);
                        continue;
                    }
                    if let Some((_, shift)) = leila_shader::emit::promote::direct_base(u) {
                        values[u.index as usize] = self.direct_base(compute, u.slot, u.dword, shift);
                        continue;
                    }
                    if leila_shader::emit::promote::sampler(u) {
                        let base = made.iter().find(|m| m.0 == u.slot).map(|m| m.1)
                            .unwrap_or_else(|| self.user_value(compute, u.slot, RootType::Table, 0));
                        values[u.index as usize] = base.wrapping_add(u.dword * 4) >> 4;
                        continue;
                    }
                    if u.root == RootType::Other(leila_shader::emit::USER_VIEW_BIAS) {
                        let roots = if compute { &self.compute } else { &self.graphics };
                        values[u.index as usize] = view_bias(roots, &self.upload_blocks, u.slot, |a| {
                            self.memo.find(a, 1, Asker::ViewBias)
                        });
                        continue;
                    }
                    if let RootType::Other(kind) = u.root {
                        values[u.index as usize] =
                            self.host_word(compute, kind, u.slot, u.dword, memory.as_ref());
                        continue;
                    }
                    let listed = if u.root == RootType::Table {
                        made.iter().find(|m| m.0 == u.slot)
                    } else {
                        None
                    };
                    values[u.index as usize] = match listed {
                        Some(&(_, offset)) => offset,
                        None => self.user_value(compute, u.slot, u.root, u.dword),
                    };
                }
                unsafe { self.sent.constants(list, compute, param, values) };
                if let Some(v) = heap_values {
                    self.scratch.values = v;
                }
            }
            self.scratch.made = made;
            eligible |= !stage.direct_views.is_empty();
            if !stage.direct_views.is_empty() && !use_tables {
                miss = 1;
                let host = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This))
                    .and_then(|heap| heap.host());
                for view in &stage.direct_views {
                    let ptr = host.and_then(|heap| {
                        miss = 2;
                        let (placed, &(_, base)) = self.scratch.starts.iter().zip(&self.scratch.made)
                            .find(|(p, _)| p.slot == view.table)?;
                        if !placed.direct_address(base, view.dword) { return None }
                        miss = 3;
                        let word = self.word_at(compute, placed, view.dword)?;
                        miss = 4;
                        heap.direct_handle(word, view.raw).or_else(|| view.null.then(|| heap.null_handle(word))?)
                    });
                    let Some(ptr) = ptr else {
                        use_tables = true;
                        break;
                    };
                    miss = 5;
                    unsafe { self.sent.set(list, compute, view.param, Arg::Table, ptr) };
                }
            }
            for bundle in &stage.bundles {
                let Some(ptr) = self.bundle_handle(compute, bundle).filter(|&ptr| ptr != 0) else {
                    return false;
                };
                unsafe { self.sent.set(list, compute, bundle.param, Arg::Table, ptr) };
            }
            let mut arrays = [None; leila_shader::emit::sites::RTAS_VIEWS as usize];
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &(slot, param) in views {
                    if !srv && slot == leila_shader::emit::promote::wide_views::SLOT {
                        let gpu = if use_tables { None } else { self.draw_words(list, t, compute) };
                        if gpu.is_none() && !use_tables {
                            miss = 3;
                            use_tables = true;
                        }
                        if !root_at(&mut self.sent, list, Arg::Cbv, gpu, param, compute) {
                            return false;
                        }
                        continue;
                    }
                    if !srv && plan.cbvs && let Some(k) = leila_shader::emit::root_srv::index(slot) {
                        let gpu = self.root_views.get(k).cbv_base();
                        if gpu.is_none() && !use_tables {
                            cbv_miss = self.root_views.cbv_miss(k);
                            use_tables = true;
                        }
                        if !root_at(&mut self.sent, list, Arg::Cbv, gpu, param, compute) {
                            return false;
                        }
                        continue;
                    }
                    if srv && leila_shader::emit::promote::sampler_register(slot) {
                        let Some((table, dword)) = stage.fixed[param as usize] else { return false };
                        if self.heaps[1] != 0 {
                            let heap = crate::descriptor::heap(self.heaps[1] as This);
                            let Some(host) = heap.host() else { return false };
                            let base = self.scratch.made.iter().find(|m| m.0 == table).map(|m| m.1)
                                .unwrap_or_else(|| self.user_value(compute, table, RootType::Table, 0));
                            let index = (base.wrapping_add(dword * 4) >> 4).min(2047);
                            unsafe { self.sent.set(list, compute, param, Arg::Table, host.gpu_handle(index).ptr) };
                        }
                        continue;
                    }
                    if srv && crate::shader_replace::gi::register(slot) {
                        let Some((table, dword)) = stage.fixed[param as usize] else { return false };
                        let Some(handle) = self.gi_view(compute, table, dword) else { return false };
                        unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
                        continue;
                    }
                    if srv && leila_shader::emit::promote::typed(slot) {
                        let Some((table, dword)) = stage.fixed[param as usize] else { return false };
                        let Some(view) = self.fixed_texture(compute, table, dword) else { return false };
                        unsafe { self.sent.set(list, compute, param, Arg::Table, view.ptr) };
                        continue;
                    }
                    if srv && leila_shader::emit::promote::register(slot) {
                        let Some((table, dword)) = stage.fixed[param as usize] else { return false };
                        let heap = crate::descriptor::heap(self.heaps[0] as This);
                        let Some(host) = heap.host() else { return false };
                        let word = self.placed_word(compute, table, dword).unwrap_or_else(|| host.title_null());
                        let index = if word & leila_shader::emit::CONSTANTS_IN_HEAP != 0 {
                            leila_shader::emit::heap_view_slot()
                        } else {
                            word
                        };
                        let limit = leila_shader::emit::view_heap_limit();
                        let index = if limit == 0 { index } else { index.min(limit) };
                        unsafe { self.sent.set(list, compute, param, Arg::Table, host.gpu_handle(index).ptr) };
                        continue;
                    }
                    if srv && let Some(k) = leila_shader::emit::root_srv::index(slot) {
                        let raw = self.root_views.get(k);
                        let gpu = (raw.bytes != 0).then_some(raw.gpu);
                        if !root_at(&mut self.sent, list, Arg::Srv, gpu, param, compute) {
                            return false;
                        }
                        continue;
                    }
                    if srv && slot == leila_shader::emit::SLOT_MEMORY {
                        if let Some(m) = &memory {
                            unsafe { self.sent.set(list, compute, param, Arg::Srv, m.directory) };
                        }
                        continue;
                    }
                    if srv && leila_shader::emit::sites::is_rtas_slot(slot) {
                        let k = u32::from(slot - leila_shader::emit::sites::SLOT_RTAS);
                        let title = plan.structure_user[k as usize]
                            .and_then(|(slot, dword)| self.structure_view_address(compute, slot, dword));
                        let Some((gpu, array)) = crate::rt::structure(list, title, &stage.shader.hash, k) else {
                            return false;
                        };
                        arrays[k as usize] = Some(array);
                        unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
                        continue;
                    }
                    if srv && slot == leila_shader::emit::SLOT_TABLES {
                        if let Some(handle) = list_view {
                            unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
                        }
                        continue;
                    }
                    if srv && slot == leila_shader::emit::SLOT_STRIDES {
                        match self.heap_buffers(list) {
                            Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                            None => {
                                once!("view heap: a shader picks buffers from one that is not set");
                                if !self.bind_heap_table_zeros(list, param, compute) {
                                    return false;
                                }
                            }
                        }
                        continue;
                    }
                    if srv && slot == leila_shader::emit::SLOT_SHIFTS {
                        match self.view_shifts(list) {
                            Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                            None => {
                                once!(
                                    "view heap: a shader reads buffers through one that is not set"
                                );
                                if !self.bind_heap_table_zeros(list, param, compute) {
                                    return false;
                                }
                            }
                        }
                        continue;
                    }
                    let Some(&Root::View(address, size)) = self.roots_ref(compute).get(usize::from(slot))
                    else {
                        once!(slot, "root view: a shader reads one the title did not set");
                        let kind = if srv { Arg::Srv } else { Arg::Cbv };
                        if !root_at(&mut self.sent, list, kind, None, param, compute) {
                            return false;
                        }
                        continue;
                    };
                    if srv {
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::clear();
                        let gpu = self.root_srv(list, address, size, plan.biased(slot));
                        if !root_at(&mut self.sent, list, Arg::Srv, gpu, param, compute) {
                            return false;
                        }
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
                        continue;
                    }
                    let block = self
                        .upload_block_at(address)
                        .and_then(|b| b.view(list, address))
                        .map(|(_, gpu)| gpu)
                        .filter(|gpu| gpu % 256 == 0);
                    let gpu = block.or_else(|| root_view(list, &mut self.memo, &mut self.refreshes, address, size));
                    if gpu.is_none() {
                        once!(
                            slot,
                            "root view: a constant buffer view reads memory with no host copy"
                        );
                    }
                    if !root_at(&mut self.sent, list, Arg::Cbv, gpu, param, compute) {
                        return false;
                    }
                }
            }
            for &(slot, param) in &stage.root_uavs {
                if leila_shader::emit::promote::typed(slot) {
                    let Some((table, dword)) = stage.fixed[param as usize] else { return false };
                    let Some(view) = self.fixed_texture(compute, table, dword) else { return false };
                    unsafe { self.sent.set(list, compute, param, Arg::Table, view.ptr) };
                    continue;
                }
                if crate::shader_replace::gi::register(slot) {
                    let Some((table, dword)) = stage.fixed[param as usize] else { return false };
                    let Some(handle) = self.gi_view(compute, table, dword) else { return false };
                    unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
                    continue;
                }
                if crate::rt::is_positions_slot(slot) {
                    let gpu = match crate::rt::instances_view(slot) {
                        Some(k) => arrays[k],
                        None => crate::rt::pool(),
                    };
                    let Some(gpu) = gpu else {
                        once!(slot, "dispatch: dropped, its shader reads positions the host side does not have (or its structure view is not bound)");
                        return false;
                    };
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    continue;
                }
                if slot == leila_shader::emit::sites::SLOT_RT_COUNTS {
                    let Some(gpu) = crate::rt::counters() else { return false };
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    continue;
                }
                if slot == leila_shader::emit::SLOT_FAULTS {
                    if let Some(m) = &memory {
                        unsafe { self.sent.set(list, compute, param, Arg::Uav, m.faults) };
                    }
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address, _)) => Some(address),
                    _ => {
                        once!(slot, "root view: a shader writes through one the title did not set");
                        None
                    }
                };
                #[cfg(feature = "diagnostics")]
                crate::nullviews::clear();
                if !self.root_uav(list, address, param, compute, writes) {
                    return false;
                }
                #[cfg(feature = "diagnostics")]
                crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
            }
        }
        let stats = p.table_fallback.is_some() && crate::perf_flags::direct_miss_stats();
        if stats {
            record_direct_miss(compute, if use_tables { miss } else { 0 }, cbv_miss);
        }
        if p.table_fallback.as_ref().is_some_and(|f| f.stock.is_some()) {
            if use_tables {
                return false;
            }
            self.bind_stage_pso(list, p, None);
        } else if let Some(fallback) = &p.table_fallback {
            let Ok(raw) = fallback.select(p, use_tables) else { return false };
            self.bind_stage_pso(list, p, raw);
            if stats && eligible && !compute {
                record_direct(if use_tables { miss } else { 0 });
            }
        }
        #[cfg(feature = "diagnostics")]
        if CAST_USE.with_borrow(|c| c.both) {
            crate::formatviews::both_ways(&p.name);
        }
        true
    }

    fn bind_stage_pso(&mut self, list: &HostList, p: &HostPipeline, raw: Option<&crate::pipeline::host::TablePso>) {
        let (pso, unk, first) = match raw {
            Some(raw) => (&raw.pso, raw.unk.as_ref(), &raw.first_bind),
            None => (&p.pso, p.pso_unk.as_ref(), &p.first_bind),
        };
        let own = if p.compute && crate::rrraw::armed() {
            let token = self.raw_bind_token(p);
            p.raw_bound(token)
        } else {
            None
        };
        if let Some(own) = own {
            return self.bind_pso(list, p, own, None, &crate::pipeline::host::FirstBind::default(), true);
        }
        if p.lab.is_some() {
            return self.bind_lab_pso(list, p, raw.is_none(), pso, unk, first);
        }
        if raw.is_none()
            && let Some(other) = p.lean.as_ref().and_then(crate::meshlean::turn)
        {
            return self.bind_pso(list, p, &other.pso, other.unk.as_ref(), &other.first_bind, false);
        }
        self.bind_pso(list, p, pso, unk, first, false);
    }

    #[cold]
    #[inline(never)]
    fn bind_lab_pso(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        own: bool,
        pso: &ID3D12PipelineState,
        unk: Option<&windows::core::IUnknown>,
        first: &crate::pipeline::host::FirstBind,
    ) {
        let turn = p.lab.as_ref().filter(|_| own).and_then(crate::lab::turn);
        crate::cardzones::lab(list, p, turn.as_ref().and_then(crate::lab::Turn::tags));
        match turn.as_ref().and_then(crate::lab::Turn::other) {
            Some(other) => self.bind_pso(list, p, &other.pso, other.unk.as_ref(), &other.first_bind, false),
            None => self.bind_pso(list, p, pso, unk, first, false),
        }
    }

    #[inline(always)]
    fn bind_pso(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        pso: &ID3D12PipelineState,
        unk: Option<&windows::core::IUnknown>,
        first: &crate::pipeline::host::FirstBind,
        own: bool,
    ) {
        let l = &list.list;
        let root = p.root.as_raw() as usize;
        let changed_pipeline = self.host_pipeline != pso.as_raw() as usize;
        if changed_pipeline {
            first.run(pso.as_raw() as usize, || unsafe { l.SetPipelineState(pso) });
            crate::ablate::once_more(move || unsafe { l.SetPipelineState(pso) });
            self.host_pipeline = pso.as_raw() as usize;
            if self.noted_pipelines.insert(self.host_pipeline) {
                if crate::perf_flags::opt_shared_names() {
                    list.used_shared_pipeline(p.shared_name.get_or_init(|| p.name.as_str().into()));
                } else {
                    list.used_pipeline(&p.name);
                }
            }
            if own {
                list.keep(pso);
            } else {
                self.keep_unk(list, self.host_pipeline, unk);
            }
            self.keep_unk(list, root, p.root_unk.as_ref());
        }
        if let Some(bias) = p.depth_bias
            && (changed_pipeline || self.host_depth_bias != Some(bias))
            && let Some(list9) = list.list9.as_ref()
        {
            crate::ablate::issue(move || unsafe { list9.RSSetDepthBias(bias[0], bias[1], bias[2]) });
            self.host_depth_bias = Some(bias);
        }
    }

    fn root_uav(&mut self, list: &HostList, address: Option<u64>, param: u32, compute: bool, writes: bool) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        let find = |a: u64| {
            let s = crate::descriptor::host::find_in_list(a, 1)?;
            let flags = s.host_shape().1;
            if flags.0 & UNORDERED == 0 {
                once!("root UAV: of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        let refreshes = &mut self.refreshes;
        let mut ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            let len = s.left(a);
            #[cfg(feature = "diagnostics")]
            crate::rootsize::used(true, a, 0, len, s.left(a));
            refreshes.refresh(list, s, a, len, Ask::sizeless(Who::RootUav));
            if writes {
                s.gpu_writes(list, a, len);
            }
        };
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("draw: dropped, a root UAV without a bound view heap");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0), 0);
        let index = if let Some((index, shadow)) = self.root_uav_slots.get(&key) {
            if let (Some(a), Some(s)) = (address, shadow) {
                ready(a, s);
            }
            *index
        } else {
            let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
            let Some(index) = host.dynamic(1) else {
                return false;
            };
            #[cfg(feature = "diagnostics")]
            crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SLOTS_ROOT_UAVS, 1);
            self.dynamic.push((key.0, index, 1));
            if let Some((a, s)) = &shadow {
                let offset = s.gpu_offset(*a);
                let bias = offset & 15;
                let len = s.left(*a);
                host.raw_uav_at(index, &s.buffer, offset - bias, len + bias);
                ready(*a, s);
            }
            if shadow.is_none() {
                host.null_raw_uav_at(index);
                #[cfg(feature = "diagnostics")]
                if let Some(a) = address {
                    use crate::descriptor::host::buffer_null as w;
                    crate::nullviews::path(crate::nullviews::PATH_ROOT);
                    crate::nullviews::made_null(if crate::shadow::find(a, 1).is_some() { w::NOT_WRITABLE } else { w::NO_COPY });
                }
            }
            self.root_uav_slots
                .insert(key, (index, shadow.map(|(_, s)| s)));
            index
        };
        let handle = host.gpu_handle(index);
        unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
        true
    }

    fn root_srv(&mut self, list: &HostList, address: u64, size: u64, biased: bool) -> Option<u64> {
        #[cfg(feature = "diagnostics")]
        let null = |why: u8| {
            crate::nullviews::path(crate::nullviews::PATH_ROOT);
            crate::nullviews::made_null(why);
        };
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::buffer_null;
        if crate::shadow::in_null_page(address) {
            return None;
        }
        let (gpu, offset) = if let Some(block) = self.upload_block_at(address) {
            let Some((offset, gpu)) = block.view(list, address) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return None;
            };
            (gpu, offset)
        } else {
            let Some(s) = self.memo.find(address, 1, Asker::RootSrv) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return None;
            };
            refresh_root_srv(list, &mut self.refreshes, &s, address, size, s.left(address));
            (s.gpu(address), s.gpu_offset(address))
        };
        match (biased, offset & 15) {
            (true, bias) => Some(gpu - bias),
            (false, 0) => Some(gpu),
            (false, _) => {
                once!(address = format_args!("{address:#x}"), "root SRV: not on 16 bytes, it reads zeros");
                #[cfg(feature = "diagnostics")]
                null(buffer_null::ROOT_OFF_16);
                None
            }
        }
    }

    #[inline]
    fn fast_heap_tables() -> bool {
        crate::perf_flags::fast_heap_tables()
    }

    fn view_shifts(&mut self, list: &HostList) -> Option<u64> {
        let id = list.id();
        if Self::fast_heap_tables()
            && self.heap_tables[1].0 == id
            && self.heap_tables[1].1 == self.heaps
            && self.heap_tables[1].2 != 0
        {
            return Some(self.heap_tables[1].2);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.shifts_gpu()?;
        let asked = (id, self.heaps, gpu);
        if self.heap_tables[1] == asked {
            return Some(gpu);
        }
        self.heap_tables[1] = asked;
        if let Some(buffer) = host.shifts_buffer()
            && list.first_use(buffer.as_raw() as usize)
        {
            list.keep(buffer);
        }
        Some(gpu)
    }

    fn bind_heap_table_zeros(&mut self, list: &HostList, param: u32, compute: bool) -> bool {
        let Some(gpu) = crate::shadow::heap_table_zeros() else {
            return false;
        };
        unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
        true
    }

    fn heap_buffers(&mut self, list: &HostList) -> Option<u64> {
        let _zone = leila_tracy::zone_fine!("draw: heap buffer views pass");
        let id = list.id();
        if Self::fast_heap_tables()
            && self.heap_tables[0].0 == id
            && self.heap_tables[0].1 == self.heaps
            && self.heap_tables[0].2 != 0
        {
            return Some(self.heap_tables[0].2);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        let asked = (id, self.heaps, gpu);
        if self.heap_tables[0] == asked {
            return Some(gpu);
        }
        self.heap_tables[0] = asked;
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        const ONCE: usize = usize::MAX - 0x5e;
        if !list.first_use(ONCE) {
            return Some(gpu);
        }
        static FRAME: AtomicU64 = AtomicU64::new(0);
        static WHOLE_PASS: Mutex<()> = Mutex::new(());
        let frame = crate::frame::current();
        if FRAME.load(Ordering::Acquire) >= frame.saturating_add(1) {
            return Some(gpu);
        }
        let _pass = WHOLE_PASS.lock().unwrap_or_else(|e| e.into_inner());
        if !admit_heap_pass_frame(&FRAME, frame) {
            return Some(gpu);
        }
        let started = std::time::Instant::now();
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::HeapPass);
        let mut kept = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = kept
            .get_or_insert_with(Default::default)
            .entry(std::ptr::from_ref(host) as usize)
            .or_default();
        let seq = crate::descriptor::stage::seq();
        let ended = crate::descriptor::ended_count();
        let changes = crate::descriptor::stage::changes_in(picks.seq, seq);
        let entries = crate::descriptor::ended_in(picks.ended, ended);
        let mut slots = host.buffer_changes();
        let mut why = [0u64; 5];
        let all = match (picks.passes, changes, entries) {
            (1.., Some(changes), Some(entries)) => {
                let written = slots.len();
                for entry in entries {
                    slots.extend(picks.by_entry.range((entry, 0)..=(entry, u32::MAX)).map(|&(_, slot)| slot));
                }
                let released = slots.len();
                if !changes.is_empty() {
                    let changes = joined(changes);
                    for (watch, at) in &picks.by_watch {
                        if meets(&changes, *watch) {
                            slots.extend(at.iter().copied());
                        }
                    }
                }
                why[0] = written as u64;
                why[1] = (released - written) as u64;
                why[2] = (slots.len() - released) as u64;
                false
            }
            _ => {
                slots.extend(host.buffer_slots());
                slots.extend(picks.slots.keys().copied());
                true
            }
        };
        slots.sort_unstable();
        slots.dedup();
        if all {
            why[3] = slots.len() as u64;
        }
        picks.seq = seq;
        picks.ended = ended;
        picks.passes += 1;
        #[cfg(feature = "diagnostics")]
        let named = slots.len();
        #[cfg(feature = "diagnostics")]
        if !all {
            let share = host.buffer_slot_count().div_ceil(SWEEP_PASSES);
            let swept = host.buffer_slots_from(picks.cursor, share);
            picks.cursor = match swept.last() {
                Some(&last) if swept.len() == share => last.saturating_add(1),
                _ => 0,
            };
            for slot in swept {
                if slots[..named].binary_search(&slot).is_err() {
                    slots.push(slot);
                }
            }
            why[4] = (slots.len() - named) as u64;
        }
        for (count, n) in HEAP_PASS_WHY.iter().zip(why) {
            count.fetch_add(n, Ordering::Relaxed);
        }
        static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let mut alive = !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none();
        for (n, &index) in slots.iter().enumerate() {
            if host.buffer_slot_held(index) {
                continue;
            }
            #[cfg(feature = "diagnostics")]
            let swept = (n >= named)
                .then(|| (host.buffer_changed(index), crate::descriptor::stage::seq(), crate::descriptor::ended_count()));
            let handle = heap.handle(index);
            let view = {
                let _walk = crate::descriptor::host::HeapPassWalk::enter();
                handle.and_then(|handle| host.mirror(index, handle, true))
            };
            if view.is_none() && host.buffer_slot_held(index) {
                continue;
            }
            let now = match (&view, handle) {
                (Some(view), Some(handle)) => {
                    if alive
                        && n % 64 == 63
                        && let Some(why) = crate::descriptor::host::device_removed()
                    {
                        alive = false;
                        GONE.store(true, Ordering::Relaxed);
                        let last: Vec<String> = slots[n - 63..=n]
                            .iter()
                            .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                            .map(|s| s.chars().take(200).collect())
                            .collect();
                        tracing::error!(why, slot = index, "host device: removed while buffer views of the heap were made; one of: {last:#?}");
                        crate::host::log_removal_context();
                    }
                    crate::descriptor::host::buffer_copy_watched(view).map(|(found, watch)| {
                        let copy = found.map(|((shadow, address, len), _)| {
                            #[cfg(feature = "diagnostics")]
                            if host.shows(index, &shadow.buffer) == Some(false) {
                                HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
                            }
                            (shadow.shared(), address, address + len)
                        });
                        Picked { copy, watch, entry: crate::descriptor::entry_at(handle) }
                    })
                }
                _ => None,
            };
            #[cfg(feature = "diagnostics")]
            if let Some((written, seq_then, ended_then)) = swept
                && let before = picks.slots.get(&index)
                && let Some(what) = Picks::unheard(before, view.is_some(), now.as_ref())
                && !written
            {
                let watches = [before.map(|p| p.watch), now.as_ref().map(|p| p.watch)];
                let changed = crate::descriptor::stage::changes_in(seq, seq_then).is_none_or(|told| {
                    let told = joined(told);
                    watches.iter().flatten().any(|watch| meets(&told, *watch))
                });
                let released = crate::descriptor::ended_in(ended, ended_then)
                    .is_none_or(|gone| before.and_then(|p| p.entry).is_some_and(|entry| gone.contains(&entry)));
                if !changed && !released {
                    HEAP_SWEEP_FOUND[what].fetch_add(1, Ordering::Relaxed);
                    static SAID: AtomicU64 = AtomicU64::new(0);
                    if SAID.fetch_add(1, Ordering::Relaxed) < 32 {
                        const WHAT: [&str; 5] = [
                            "its view had ended",
                            "its memory has no copy any more",
                            "its memory has a copy where it had none",
                            "its memory has another copy",
                            "its view reads another range of the same copy",
                        ];
                        let text: String =
                            view.as_ref().map(|v| format!("{v:?}")).unwrap_or_default().chars().take(200).collect();
                        tracing::warn!(
                            slot = index,
                            found = WHAT[what],
                            watched = ?before.map(|p| format!("{:#x}..{:#x}", p.watch.0, p.watch.1)),
                            entry = ?before.and_then(|p| p.entry),
                            view = %text,
                            "buffer views picked by index: the sweep found a slot changed that no event had named (the \
                             first 32 are said)"
                        );
                    }
                }
            }
            picks.update(index, now);
        }
        let views = picks.views;
        let spans = picks.published_spans();
        drop(kept);
        for (shadow, from, to) in spans.iter() {
            if shadow.unwatched() && !shadow.whole_due(frame) {
                continue;
            }
            shadow.refresh(list, *from, to - from, Ask::sized(Who::HeapViews, to - from));
        }
        drop(_pass);
        HEAP_PASS_VIEWS[0].fetch_add(slots.len() as u64, Ordering::Relaxed);
        HEAP_PASS_VIEWS[1].fetch_add(spans.len() as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        HEAP_BUFFER_MICROS.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        static LOGGED: AtomicU64 = AtomicU64::new(0);
        let seen = LOGGED.load(Ordering::Relaxed);
        if u64::from(views) > seen + seen / 2 {
            LOGGED.store(u64::from(views), Ordering::Relaxed);
            tracing::debug!(
                slots = slots.len(),
                views,
                copies = spans.len(),
                mb = spans.iter().map(|s| s.2 - s.1).sum::<u64>() >> 20,
                ms = started.elapsed().as_millis(),
                "buffer views picked by index: those of the heap made ready"
            );
        }
        Some(gpu)
    }

    #[cfg(feature = "diagnostics")]
    fn list_dropped_roots(&self, groups: [u32; 3]) {
        crate::capture::op(0, || {
            use std::fmt::Write;
            let [x, y, z] = groups;
            let mut text = format!("  its roots ({x}x{y}x{z}):");
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(v) => {
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a, size) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        if *size != 0 {
                            let _ = write!(text, " of {size} bytes");
                        }
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    #[cfg(feature = "diagnostics")]
    fn note_views(&mut self, list: &HostList, compute: bool, indirect: Option<Option<(u64, u64)>>) {
        let (calls, ordering) = crate::barriers::epochs(list);
        let id = list.id();
        let mut views = std::mem::take(&mut self.views);
        if views.list != id {
            views.bound.clear();
            views.indirect = false;
            views.list = id;
        }
        views.keys.clear();
        let stores = self.view_keys(compute, &mut views.keys);
        if let Some(record) = indirect {
            use crate::barriers::Execution;
            let first = !std::mem::replace(&mut views.indirect, true);
            let e = match record {
                None => Execution::Clamped,
                Some((at, len)) => {
                    let r = ViewKey::Range(at, at.saturating_add(len.max(1)));
                    match views.bound.iter().filter(|b| b.key.meets(&r)).map(|b| b.ordering).max() {
                        Some(last) => Execution::Bound(last < ordering),
                        None => Execution::Elsewhere,
                    }
                }
            };
            crate::barriers::execution(e, first);
        }
        if views.keys.iter().any(|k| views.bound.iter().any(|b| b.stored == Some(calls) && b.key.meets(k))) {
            crate::barriers::unordered(indirect.is_some());
        }
        let Views { bound, keys, .. } = &mut views;
        for k in keys.iter() {
            match bound.iter_mut().find(|b| b.key == *k) {
                Some(b) => {
                    b.ordering = ordering;
                    if stores {
                        b.stored = Some(calls);
                    }
                }
                None => bound.push(BoundView { key: *k, ordering, stored: stores.then_some(calls) }),
            }
        }
        self.views = views;
    }

    #[cfg(feature = "diagnostics")]
    fn view_keys(&self, compute: bool, keys: &mut Vec<ViewKey>) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let roots = self.roots_ref(compute);
        let mut stores = false;
        for stage in &p.stages {
            let t = stage.translated();
            stores |= t.stores || t.stores_images;
            for &(slot, _) in &stage.root_uavs {
                if slot >= leila_shader::emit::sites::SLOT_RTAS {
                    continue;
                }
                if let Some(&Root::View(address, size)) = roots.get(usize::from(slot)) {
                    keys.push(ViewKey::Range(address, address.saturating_add(size.max(4))));
                }
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Uav) {
                let Some(&Root::Table(table)) = roots.get(usize::from(u.slot)) else {
                    continue;
                };
                let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) else {
                    continue;
                };
                let key = match (crate::descriptor::host::buffer_range(&view), &view) {
                    (Some((at, len)), _) => ViewKey::Range(at, at.saturating_add(len.max(1))),
                    (None, View::Unordered(r, _, desc)) => match crate::resource::buffer_bytes(*r as This) {
                        Some((base, size)) if desc.is_none() => {
                            ViewKey::Range(base as u64, (base as u64).saturating_add(size.max(1)))
                        }
                        _ => ViewKey::Texture(*r),
                    },
                    (None, View::Placed(true, _, desc)) => {
                        ViewKey::Texture((u64::from(desc[10]) | u64::from(desc[11]) << 32) as usize)
                    }
                    _ => continue,
                };
                keys.push(key);
            }
        }
        stores
    }

    #[cold]
    pub(crate) fn light_left_out(&self) {
        crate::lightwaits::dropped(crate::pipeline::first_hash(self.pipeline as This).and_then(crate::lightwaits::of));
    }

    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, threads: bool) {
        if crate::pipeline::is_skipped(self.pipeline as This) {
            self.light_left_out();
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return;
        }
        if crate::pipeline::is_builder(self.pipeline as This) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            once!("ray-tracing structure builder: a stage of the console's is dispatched (its calls are not hooked), not run");
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_why_of(
                self.pipeline as This,
                "a stage of the console's ray-tracing structure builder, which never runs".to_owned(),
            );
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            crate::pipeline::tell_dropped("dispatch", self.pipeline as This);
            self.light_left_out();
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                self.list_dropped_roots([x, y, z]);
            }
            return;
        };
        if !p.compute {
            once!("dispatch: dropped, with a graphics pipeline");
            return;
        }
        if p.no_rt_skip {
            crate::lightwaits::dropped(p.light);
            return;
        }
        self.note_hair_tables(p);
        self.windows_waited = 0;
        list.flush_before_dispatch(p);
        list.note_work();
        self.before_reflections(list, p);
        if !self.bind(list, p, true) {
            crate::lightwaits::dropped(p.light);
            DROPPED.fetch_add(1, Ordering::Relaxed);
            return;
        }
        for stage in &p.stages {
            crate::barriers::exposure_wait(list, &stage.shader.hash);
        }
        let asked = [x, y, z];
        let [x, y, z] = if threads { groups_of(p, asked) } else { asked };
        #[cfg(feature = "diagnostics")]
        if threads {
            let all = |n: [u32; 3]| n.iter().map(|n| u64::from(*n)).product();
            crate::list::note_dispatch_x(all(asked), all([x, y, z]));
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("dispatch"));
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, true, || format!("dispatch {x}x{y}x{z}"));
        self.observe_rr_dispatch(p);
        crate::dispatch_log::note(p);
        if list.twin_sync_active() {
            let preserves = p.stages.first().is_some_and(|stage| {
                let shader = stage.translated();
                !(shader.replaced || shader.stores_images)
            });
            list.note_gpu_work_preserving(preserves);
        }
        crate::lightwaits::ran(p.light, Some([x, y, z]));
        let light_waits = p.no_rt_barrier || crate::lightwaits::waits(p.light);
        if light_waits {
            crate::lightwaits::order(list);
        }
        match group_base(p) {
            _ if crate::ablate::dispatch(p) => {}
            Some((param, dword)) if x > crate::indirect::PART => {
                unsafe {
                    let mut base = 0;
                    while base < x {
                        list.list.SetComputeRoot32BitConstant(param, base, dword);
                        list.list.Dispatch((x - base).min(crate::indirect::PART), y, z);
                        base += crate::indirect::PART;
                    }
                    list.list.SetComputeRoot32BitConstant(param, 0, dword);
                }
                self.sent.forget(true, param);
            }
            _ => unsafe { list.list.Dispatch(x, y, z) },
        }
        if crate::feed::clock_log_all() {
            crate::gapcount::dispatched(list, p);
            self.count_bake(p, [x, y, z]);
        }
        list.note_work();
        if light_waits {
            crate::lightwaits::order(list);
        }
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, true, None);
        DISPATCHED.add(1);
        if crate::rrraw::armed() && x != 0 && y != 0 && z != 0 {
            self.raw_dispatched(list, p);
        }
    }

    fn raw_title_view(&self, compute: bool, slot: usize, dwords: u64) -> Option<View> {
        let &Root::Table(base) = self.roots_ref(compute).get(slot)? else { return None };
        let handle = base.checked_add(dwords.checked_mul(4)?)?;
        self.heap_of(handle)?;
        let view = crate::descriptor::view(handle)?;
        Some(crate::descriptor::host::placed_texture(&view).unwrap_or(view))
    }

    #[cold]
    fn raw_bind_token(&mut self, p: &HostPipeline) -> crate::rrraw::state::Token {
        use crate::rrraw::state::{self, Token};
        let Some(program) = p.raw_program().filter(|&program| state::role_of(program).is_some()) else {
            self.raw_binding = None;
            return Token::STOCK;
        };
        let boot = state::boot_frame();
        let token = if state::program_bit(program) == 0 {
            Token::STOCK
        } else {
            boot.map_or_else(
                || crate::rrraw::bind_token(program, &|slot, dwords| self.raw_title_view(true, slot, dwords)),
                |frame| frame.token,
            )
        };
        if let Some(raw) = &p.raw
            && program == state::CULL
            && let Some(keep) = state::keep_asked()
        {
            raw.make(&p.stages[0], &p.root, keep);
        }
        self.raw_binding = Some(Box::new((token, boot)));
        token
    }

    #[cold]
    fn raw_dispatched(&mut self, list: &HostList, p: &HostPipeline) {
        let (Some(program), Some(binding)) = (p.raw_program(), self.raw_binding.take()) else { return };
        let (token, boot) = *binding;
        if crate::rrraw::state::program_bit(program) != 0 {
            p.raw_executed(list, program, token, boot, self.host_pipeline);
        }
        if crate::rrraw::dispatched(list, program, &|slot, dwords| self.raw_title_view(true, slot, dwords), boot) {
            self.after_foreign(list);
        }
    }

    #[cold]
    fn raw_trace_drawn(&self, list: &HostList) {
        let Some(p) = crate::pipeline::peek_host_pipeline(self.pipeline as This) else { return };
        if crate::rrraw::trace_stages(p.raw_programs()) {
            let viewport = self.viewports.first().map(|v| [v.TopLeftX, v.TopLeftY, v.Width, v.Height]);
            crate::rrraw::trace_drawn(list, viewport, &|slot, dwords| self.raw_title_view(false, slot, dwords));
        }
    }

    fn count_bake(&self, p: &HostPipeline, groups: [u32; 3]) {
        let Some(stage) = p.stages.first() else { return };
        let bake = crate::gapcount::bake(&stage.shader.hash);
        if bake.is_none() && !crate::gapcount::has_targets() {
            return;
        }
        let used = &stage.translated().used;
        let in_table = |kind: ResourceType| used.iter().filter(move |u| u.root == RootType::Table && u.kind == kind);
        let targets: Vec<usize> = in_table(ResourceType::Uav)
            .filter_map(|u| self.resolve_table_resource(true, u.slot, u.table_offset_dwords))
            .collect();
        let Some(bake) = bake else {
            return crate::gapcount::wrote(&targets);
        };
        let mut constants = crate::gapcount::Digest::default();
        for n in groups {
            constants.words(&[n]);
        }
        for root in &self.compute {
            if let Root::Constants(words) = root {
                constants.words(words);
            }
        }
        let root_view = |slot: u8| match self.compute.get(usize::from(slot)) {
            Some(&Root::View(address, size)) => Some((address, if size == 0 { 256 } else { size })),
            _ => None,
        };
        let in_view = |u: &UsedResource| {
            let Some(&Root::Table(table)) = self.compute.get(usize::from(u.slot)) else { return None };
            match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4)? {
                View::Constant(address, size) => Some((address, u64::from(size))),
                view => crate::descriptor::host::buffer_range(&view),
            }
        };
        let of_title = |slot: u8| slot < 64;
        let mut blocks = crate::gapcount::Digest::default();
        for &(slot, _) in stage.root_cbvs.iter().filter(|v| of_title(v.0)) {
            blocks.memory(root_view(slot));
        }
        for u in in_table(ResourceType::Cbv) {
            blocks.memory(in_view(u));
        }
        let mut buffers = crate::gapcount::Digest::default();
        for &(slot, _) in stage.root_srvs.iter().filter(|v| of_title(v.0)) {
            buffers.memory(root_view(slot));
        }
        for u in in_table(ResourceType::Srv) {
            buffers.memory(in_view(u));
        }
        crate::gapcount::baked(bake, [constants.done(), blocks.done(), buffers.done()], targets);
    }

    fn before_reflections(&mut self, list: &HostList, p: &HostPipeline) {
        use crate::reflection::{Pass, TABLE};

        let rr = crate::rr::quality().hit_distance
            && !crate::rr::raw_reflections()
            && !crate::rrraw::armed()
            && crate::rr::ready();
        let amd = crate::ray_regen::active();
        let smooth = !amd && crate::smooth_reflections::active();
        if !(rr || amd || smooth) {
            return;
        }
        let rays = smooth && p.stages.iter().any(|s| crate::smooth_reflections::rays_step(&s.shader.hash));
        let pass = p.stages.iter().find_map(|s| Pass::of(&s.shader.hash));
        if pass.is_none() && !rays {
            return;
        }
        let Some(&Root::Table(table)) = self.roots_ref(true).get(TABLE) else { return };
        if rays {
            crate::smooth_reflections::rays(table);
        }
        let Some(pass) = pass else { return };
        if rr {
            let words = self.probe_view_words(true, TABLE as u8, pass.camera(), 0, 51);
            crate::rr::note_view(&words);
            if crate::rr::reflections::capture(list, pass, table, &words) {
                self.after_foreign(list);
            }
        }
        if amd && pass == Pass::Spatial && crate::ray_regen::before(list, table) {
            self.after_foreign(list);
        }
        if smooth && pass == Pass::Spatial && crate::smooth_reflections::before(list, table) {
            self.after_foreign(list);
        }
    }

    #[cfg(feature = "diagnostics")]
    fn record_before(&self, list: &HostList, compute: bool, what: impl FnOnce() -> String) -> Option<crate::passrec::Token> {
        if !crate::passrec::on() {
            return None;
        }
        let p = crate::pipeline::host_pipeline(self.pipeline as This)?;
        let (targets, depth): (&[usize], _) =
            if compute { (&[], None) } else { (&self.targets, Some((self.depth, self.depth_state != DEPTH_READ))) };
        crate::passrec::before(list, p, what, || self.record_views(p, compute), targets, depth)
    }

    #[cfg(feature = "diagnostics")]
    fn record_views(&self, p: &HostPipeline, compute: bool) -> Vec<crate::passrec::Named> {
        let roots = self.roots_ref(compute);
        let mut out = Vec::new();
        for stage in &p.stages {
            for table_plan in &stage.plan.tables {
                let Some(&Root::Table(table)) = roots.get(usize::from(table_plan.slot)) else {
                    continue;
                };
                let mut entries: Vec<u32> = table_plan
                    .named
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| n.is_some())
                    .map(|(k, _)| k as u32)
                    .collect();
                for index in &table_plan.indexed {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    entries.push(index.byte_offset.wrapping_add(constant << index.shift) / 32);
                }
                entries.sort_unstable();
                entries.dedup();
                for k in entries.into_iter().filter(|&k| k < LIST_MOST) {
                    if let Some(view) = crate::descriptor::view(table + u64::from(k) * 32) {
                        out.push(crate::passrec::Named { stage: stage.shader.stage, slot: table_plan.slot, entry: k, view });
                    }
                }
            }
        }
        out
    }

    #[cfg(feature = "diagnostics")]
    fn cells_before(&self, list: &HostList) -> Option<(u64, usize, u64)> {
        let target = *self.targets.first()?;
        let texture = crate::resource::host_made(target as This)?;
        let (on, of, slot) = CELLS_READ.with(std::cell::Cell::get);
        let before = if on == std::ptr::from_ref(list) as usize && of == target {
            slot
        } else {
            crate::capture::probe_cells(&list.list, texture)?
        };
        Some((crate::capture::last_op(), target, before))
    }

    #[cfg(feature = "diagnostics")]
    fn cells_after(&self, list: &HostList, before: Option<(u64, usize, u64)>) {
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        let Some((op, target, before)) = before else { return };
        let Some(texture) = crate::resource::host_made(target as This) else { return };
        let Some(after) = crate::capture::probe_cells(&list.list, texture) else { return };
        crate::capture::cells_of_draw(op, target, before, after);
        CELLS_READ.with(|c| c.set((std::ptr::from_ref(list) as usize, target, after)));
    }

    #[cfg(feature = "diagnostics")]
    fn draw_bytes(&self, list: &HostList, arguments: Option<crate::capture::ByteView>) {
        let Some(wanted) = crate::capture::bytes_wanted() else { return };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else { return };
        let mut arguments = arguments;
        let op = crate::capture::last_op();
        for stage in &p.stages {
            let hash = stage.shader.hash.to_ascii_lowercase();
            let mut entries = wanted.iter().filter(|w| hash.starts_with(w.hash.as_str())).peekable();
            if entries.peek().is_none() {
                continue;
            }
            let follows: Vec<&crate::capture::Follow> = entries.flat_map(|w| &w.follows).collect();
            let (notes, mut views) = if p.compute {
                (vec!["a dispatch: only its arguments are read".to_owned()], Vec::new())
            } else {
                self.bytes_of(stage, &follows)
            };
            if let Some(arguments) = arguments.take() {
                views.insert(0, arguments);
            }
            crate::capture::draw_bytes(list, op, stage.shader.hash.clone(), notes, views);
        }
    }

    #[cfg(feature = "diagnostics")]
    fn bytes_of(
        &self,
        stage: &crate::pipeline::host::Stage,
        follows: &[&crate::capture::Follow],
    ) -> (Vec<String>, Vec<crate::capture::ByteView>) {
        use crate::capture::ByteView;
        type Host = Result<(ID3D12Resource, u64, String, u64), String>;
        let t = stage.translated();
        let mut notes = Vec::new();
        if t.host.root_srvs.contains(&leila_shader::emit::SLOT_MEMORY) {
            notes.push("reads title memory by address too: those reads are not listed".to_owned());
        }
        if t.host.root_srvs.contains(&leila_shader::emit::SLOT_STRIDES) {
            notes.push("picks buffers from the view heap by index too: only those user data names are listed".to_owned());
        }
        let copy_at = |s: &crate::shadow::Shadow, address: u64| -> (ID3D12Resource, u64, String, u64) {
            let what = format!("copy {} {}", s.id(), s.placement());
            (s.buffer.clone(), s.gpu_offset(address), what, s.left(address))
        };
        let buffer_view = |view: &View| -> Option<(u64, u64, Host)> {
            let (address, len) = crate::descriptor::host::buffer_range(view)?;
            let host = match crate::descriptor::host::buffer_copy(view) {
                Some((s, a, _)) => Ok(copy_at(&s, a)),
                None if len == 0 => Err("an empty view".to_owned()),
                None => Err("no host copy".to_owned()),
            };
            Some((address, len, host))
        };
        let mut base: Vec<(String, u64, Option<u64>, Host)> = Vec::new();
        for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav")] {
            for &(slot, _) in views {
                if slot >= leila_shader::emit::sites::SLOT_RTAS || leila_shader::emit::root_srv::index(slot).is_some() {
                    continue;
                }
                let name = format!("root{slot} {what}");
                let Some(&Root::View(address, size)) = self.roots_ref(false).get(usize::from(slot)) else {
                    notes.push(format!("{name}: not set"));
                    continue;
                };
                if crate::shadow::in_null_page(address) {
                    notes.push(format!("{name} {address:#x}: a null address (a buffer of zeros)"));
                    continue;
                }
                let block = self.upload_blocks.get(address);
                let host: Host = match block {
                    Some(UploadBlock { start, len, copy: Some((buffer, offset, gpu)) })
                        if what != "uav" && (what == "srv" || (gpu + address - start) % 256 == 0) =>
                    {
                        let into = address - start;
                        Ok((buffer.clone(), offset + into, "list upload block".to_owned(), len - into))
                    }
                    Some(UploadBlock { copy: None, .. }) if what != "uav" => {
                        Err("in a list upload block not yet copied".to_owned())
                    }
                    _ => match crate::shadow::find(address, 1) {
                        None => Err("no host copy".to_owned()),
                        Some(s) if what == "cbv" && s.gpu(address) % 256 != 0 && !s.owned() => Err(
                            "constants not on 256 bytes of their copy: filled from title memory into list scratch at \
                             submission"
                                .to_owned(),
                        ),
                        Some(s) => Ok(copy_at(&s, address)),
                    },
                };
                base.push((name, address, (size != 0).then_some(size), host));
            }
        }
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let kind = format!("{:?}", u.kind).to_ascii_lowercase();
            let name = format!("s{}+{} {kind}", u.slot, u.table_offset_dwords);
            let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                notes.push(format!("{name}: table not set"));
                continue;
            };
            match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                None => notes.push(format!("{name}: no view in the title's slot")),
                Some(View::Constant(address, size)) => {
                    let len = u64::from(size);
                    let on_card = crate::shadow::find(address, len).filter(|s| {
                        let (a, end) = (address as usize, (address + len) as usize);
                        (crate::host::late()
                            && crate::host::flights_write(a, end)
                            && !s.writes_stay()
                            && crate::host::flights_write_only(s, a, end))
                            || ((crate::regions::owned(a, size as usize) || crate::pieces::holds(address, len))
                                && s.owned())
                    });
                    let host = match on_card {
                        Some(s) => Ok(copy_at(&s, address)),
                        None => Err("constants: filled from title memory into list scratch at submission".to_owned()),
                    };
                    base.push((name, address, Some(len), host));
                }
                Some(view) => {
                    if let Some((address, len, host)) = buffer_view(&view) {
                        base.push((name, address, Some(len), host));
                    }
                }
            }
        }
        let heap = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This));
        for u in &t.host.user_data {
            if let RootType::Other(_) = u.root {
                continue;
            }
            let v = self.user_value(false, u.slot, u.root, u.dword);
            let index = if u.root == RootType::Table { v / 32 } else { v };
            let Some(view) = heap.and_then(|h| h.handle(index)).and_then(crate::descriptor::view) else {
                continue;
            };
            if let Some((address, len, host)) = buffer_view(&view) {
                base.push((format!("u{} heap slot {index}", u.index), address, Some(len), host));
            }
        }
        let shift = |host: &Host, by: u64| -> Host {
            match host.clone()? {
                (_, _, what, left) if by >= left => Err(format!("{what}: {by:#x} is past the bytes it holds ({left:#x})")),
                (buffer, offset, what, left) => Ok((buffer, offset + by, what, left - by)),
            }
        };
        let mut views: Vec<ByteView> = base
            .iter()
            .map(|(name, address, len, host)| ByteView {
                label: name.clone(),
                address: *address,
                len: len.unwrap_or(128).min(crate::capture::BYTES_SLOT),
                note: len.map(|l| format!("view {l:#x}")).unwrap_or_default(),
                host: host.clone(),
            })
            .collect();
        let named = |n: &str| base.iter().find(|b| b.0.split(' ').next() == Some(n));
        let pieces = |views: &mut Vec<ByteView>, label: &str, note: String, address: u64, host: &Host, by: u64, len: u64| {
            const PIECE: u64 = 128;
            for at in (0..len).step_by(PIECE as usize) {
                views.push(ByteView {
                    label: if at == 0 { label.to_owned() } else { format!("{label} +{at:#x}") },
                    address: address.wrapping_add(by + at),
                    len: (len - at).min(PIECE),
                    note: if at == 0 { note.clone() } else { String::new() },
                    host: shift(host, by + at),
                });
            }
        };
        for f in follows {
            if let Some(pick) = &f.pick {
                let spec = format!("heap@{}", f.source);
                let Some(u) = t
                    .host
                    .user_data
                    .iter()
                    .find(|u| u.index == pick.user && !matches!(u.root, RootType::Other(_)))
                else {
                    notes.push(format!("{spec}: the program has no such user data"));
                    continue;
                };
                let v = u64::from(self.user_value(false, u.slot, u.root, u.dword));
                let slot = v & pick.slot_mask;
                let picked = heap
                    .and_then(|h| h.handle(slot as u32))
                    .and_then(crate::descriptor::view)
                    .and_then(|view| buffer_view(&view));
                let Some((address, len, host)) = picked else {
                    notes.push(format!("{spec}: value {v:#x}, heap slot {slot} holds no buffer view"));
                    continue;
                };
                let by = ((v >> pick.shift) & pick.element_mask).wrapping_mul(f.scale);
                let note = format!(
                    "value {v:#x}: heap slot {slot}, view {address:#x} of {len:#x} bytes, from byte {by:#x}{}",
                    if by >= len { ", past its end" } else { "" }
                );
                pieces(&mut views, &spec, note, address, &host, by, f.len);
                continue;
            }
            let mut spec = format!("{}@{}.{}", f.target, f.source, f.word);
            if f.shift != 0 {
                spec.push_str(&format!(">>{}", f.shift));
            }
            if f.mask != u64::from(u32::MAX) {
                spec.push_str(&format!("&{}", f.mask));
            }
            spec.push_str(&format!("*{}", f.scale));
            if f.count != 1 {
                spec.push_str(&format!("^{}/{}", f.count, f.stride));
            }
            let Some(source) = named(&f.source) else {
                notes.push(format!("{spec}: the program reads no such view"));
                continue;
            };
            let target = if f.target == "slot" {
                None
            } else {
                let Some(target) = named(&f.target) else {
                    notes.push(format!("{spec}: the program reads no such view"));
                    continue;
                };
                Some(target)
            };
            let mut slots: std::collections::BTreeMap<u64, Vec<u64>> = std::collections::BTreeMap::new();
            let (mut spent, mut unreadable) = (0u64, 0u64);
            for e in 0..f.count {
                let at = e * f.stride + f.word * 4;
                let past = source.2.is_some_and(|l| at + 4 > l);
                if past && f.count > 1 {
                    notes.push(format!("{spec}: element {e} on is past the source view's end"));
                    break;
                }
                if f.count == 1 && target.is_some() {
                    views.push(ByteView {
                        label: format!("{} word {}", f.source, f.word),
                        address: source.1 + at,
                        len: 4,
                        note: if past { "past the view's end".to_owned() } else { String::new() },
                        host: shift(&source.3, at),
                    });
                }
                let mut word = [0u8; 4];
                if !crate::host::read_title((source.1 + at) as *const u8, &mut word) {
                    unreadable += 1;
                    continue;
                }
                let word = u64::from(u32::from_le_bytes(word));
                let by = ((word >> f.shift) & f.mask).wrapping_mul(f.scale);
                let Some(target) = target else {
                    slots.entry(by).or_default().push(e);
                    continue;
                };
                if spent + f.len > crate::capture::FOLLOW_MOST {
                    notes.push(format!("{spec}: elements from {e} on not read (more than the bytes one follow reads)"));
                    break;
                }
                spent += f.len;
                let note = format!(
                    "word {word:#x} -> {by:#x} into the view{}",
                    if target.2.is_some_and(|l| by >= l) { ", past its end" } else { "" }
                );
                let label = if f.count == 1 {
                    format!("{}@{}.{}", f.target, f.source, f.word)
                } else {
                    format!("{}@{}.{}[{e}]", f.target, f.source, f.word)
                };
                pieces(&mut views, &label, note, target.1, &target.3, by, f.len);
            }
            if unreadable > 0 {
                notes.push(format!("{spec}: the source's word is unreadable in {unreadable} element(s)"));
            }
            let view_heap = self
                .heaps
                .iter()
                .filter(|&&h| h != 0)
                .map(|&h| crate::descriptor::heap(h as This))
                .find(|h| !h.samplers());
            for (index, elements) in &slots {
                let mut named_by: Vec<String> = elements.iter().take(8).map(u64::to_string).collect();
                if elements.len() > 8 {
                    named_by.push(format!("and {} more", elements.len() - 8));
                }
                let what = match (u32::try_from(*index), view_heap) {
                    (Err(_), _) => "past any heap".to_owned(),
                    (_, None) => "no view heap set".to_owned(),
                    (Ok(index), Some(h)) => match h.host() {
                        Some(host) => host.describe_pick(index, h.handle(index)),
                        None => "the view heap has no host heap".to_owned(),
                    },
                };
                notes.push(format!(
                    "{spec}: heap slot {index} (named by {} element(s): {}): {what}",
                    elements.len(),
                    named_by.join(" ")
                ));
            }
        }
        (notes, views)
    }

    #[cfg(not(feature = "diagnostics"))]
    fn program_text(&self, kind: &str) -> String {
        match crate::pipeline::host_pipeline(self.pipeline as This) {
            Some(p) => format!("{kind} {}", p.name),
            None => kind.to_owned(),
        }
    }

    #[cfg(feature = "diagnostics")]
    fn op_text(&self, kind: String, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return kind;
        };
        let mut text = format!("{kind} {}", p.name);
        if !compute {
            let described = |t: usize| {
                crate::resource::host_made(t as This).map(|r| {
                    let d = unsafe { r.GetDesc() };
                    format!("{t:#x} {}x{} f{}", d.Width, d.Height, d.Format.0)
                })
            };
            let targets: Vec<String> = self.targets.iter().filter_map(|&t| described(t)).collect();
            let _ = write!(text, " targets {targets:?} depth {:?} state [{}]", described(self.depth), p.state);
            if let Some(r) = self.scissors.first() {
                let _ = write!(text, " scissor [{} {} {} {}]", r.left, r.top, r.right, r.bottom);
            }
            if let Some(v) = self.viewports.first() {
                let _ = write!(
                    text,
                    " viewport [{} {} {} {} depth {}..{}]",
                    v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth
                );
            }
        }
        let views = (self.heaps[0] != 0)
            .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
            .flatten();
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}:", stage.shader.hash);
            for u in &t.host.user_data {
                let v = match u.root {
                    RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                    _ => self.user_value(compute, u.slot, u.root, u.dword),
                };
                let _ = write!(text, " u{}={v:#x}", u.index);
                let index = if u.root == RootType::Table { v / 32 } else { v };
                if let Some(slot) = views.and_then(|h| h.describe_slot(index)) {
                    let _ = write!(text, " [heap {index}: {slot}]");
                }
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = crate::shadow::find(*address, 1)
                        .map(|s| (s.gpu(*address), s.left(*address)));
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        let _ = write!(text, " {{mem {}}}", self.placements(&kind, compute).join(","));
        if crate::host::timing_run()
            && let Some(key) = crate::copystat::where_wanted(&text)
        {
            crate::copystat::where_note(key, self.where_text(&kind, compute));
        }
        text
    }

    #[cfg(feature = "diagnostics")]
    fn watch_picks(&self, p: &HostPipeline, compute: bool) {
        use crate::pickwatch;
        let Some(w) = pickwatch::wanted() else { return };
        if self.heaps[0] == 0 {
            return;
        }
        let heap = crate::descriptor::heap(self.heaps[0] as This);
        let Some(host) = heap.host() else { return };
        let named = |(slot, dword): pickwatch::Named| match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        for stage in &p.stages {
            let program = stage.shader.hash.to_string();
            if !program.starts_with(&w.hash) {
                continue;
            }
            let t = stage.translated();
            let Some(u) = t.host.user_data.iter().find(|u| u.index == w.user) else { continue };
            let offset = match u.root {
                RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                _ => self.user_value(compute, u.slot, u.root, u.dword),
            };
            let Some(View::Placed(_, _, desc)) = named(w.heap_view) else { continue };
            let table = (u64::from(desc[10]) | u64::from(desc[11]) << 32) + u64::from(offset);
            for &at in &w.offsets {
                let Some(slot) = pickwatch::peek::<u32>(table + u64::from(at)) else { continue };
                let handle = heap.handle(slot);
                if pickwatch::pick_changed(table, at, slot, host.pick_key(slot, handle)) {
                    pickwatch::say_pick(&program, table, at, slot, &host.describe_pick(slot, handle));
                }
            }
            let floats_at = w.constants.and_then(|(view, byte)| {
                let address = match named(view)? {
                    View::Constant(address, _) => address,
                    view => crate::descriptor::host::buffer_range(&view)?.0,
                };
                Some(address + u64::from(byte))
            });
            if let Some(at) = floats_at
                && let Some(values) = pickwatch::peek::<[f32; 4]>(at)
            {
                pickwatch::floats(&program, table, values);
            }
        }
    }

    #[cfg(feature = "diagnostics")]
    fn strides_heap(&self) -> Option<String> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        Some(crate::host::heap_kind(heap.host()?.strides_buffer()?))
    }

    #[cfg(feature = "diagnostics")]
    fn where_text(&self, kind: &str, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return format!("{kind}: no host pipeline");
        };
        let copy = |s: &crate::shadow::Shadow| {
            let (start, len) = s.span();
            format!(
                "copy {start:#x}+{len:#x} {} {}{}",
                s.placement(),
                crate::host::heap_kind(&s.buffer),
                if s.writes_pending() { " (shader writes pending)" } else { "" }
            )
        };
        let texture = |r: This| {
            crate::resource::host_made(r).map(|t| {
                let d = unsafe { t.GetDesc() };
                format!(
                    "texture dim {} {}x{}x{} mips {} f{} {}",
                    d.Dimension.0,
                    d.Width,
                    d.Height,
                    d.DepthOrArraySize,
                    d.MipLevels,
                    d.Format.0,
                    crate::host::heap_kind(t)
                )
            })
        };
        let mut text = format!("{kind} {}", p.name);
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}: stores {} stores-by-address {}", stage.shader.hash, t.stores, t.stores_by_address);
            if t.host.root_srvs.contains(&leila_shader::emit::SLOT_MEMORY) {
                let _ = write!(text, "; reads title memory by address: {}", crate::memory::where_text());
            }
            if t.host.root_srvs.contains(&leila_shader::emit::SLOT_STRIDES) {
                let _ = write!(
                    text,
                    "; picks buffers from the view heap by index (any buffer view of the heap; not listed), stride table {}",
                    self.strides_heap().unwrap_or_else(|| "none".into())
                );
            }
            for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav (written)")] {
                for &(slot, _) in views {
                    if slot >= leila_shader::emit::sites::SLOT_RTAS || leila_shader::emit::root_srv::index(slot).is_some() {
                        continue;
                    }
                    match self.roots_ref(compute).get(usize::from(slot)) {
                        Some(&Root::View(address, size)) => {
                            let host = crate::shadow::find(address, 1).map(|s| copy(&s)).unwrap_or_else(|| "no copy".into());
                            let _ = write!(text, "; root {slot} {what} {address:#x} size {size:#x}: {host}");
                        }
                        _ => {
                            let _ = write!(text, "; root {slot} {what} not set");
                        }
                    }
                }
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    let _ = write!(text, "; table {}+{} {:?} not set", u.slot, u.table_offset_dwords, u.kind);
                    continue;
                };
                let view = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4);
                let what = match &view {
                    None => "no view".to_owned(),
                    Some(View::Constant(address, size)) => format!("constants {address:#x} size {size:#x} (scratch: up)"),
                    Some(v) => match crate::descriptor::host::buffer_copy(v) {
                        Some((s, address, len)) => format!("buffer {address:#x} size {len:#x}: {}", copy(&s)),
                        None => match v {
                            View::Shader(r, _) | View::Unordered(r, ..) => {
                                texture(*r as This).unwrap_or_else(|| describe(Some(v)))
                            }
                            _ => describe(Some(v)),
                        },
                    },
                };
                let written = matches!(view, Some(View::Unordered(..)) | Some(View::Placed(true, ..)));
                let _ = write!(
                    text,
                    "; table {}+{} {:?}{}: {what}",
                    u.slot,
                    u.table_offset_dwords,
                    u.kind,
                    if written { " (written)" } else { "" }
                );
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0 && v.address != 0 {
                    let host = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                        .map(|s| copy(&s))
                        .unwrap_or_else(|| "no copy".into());
                    let _ = write!(text, "; vertex {slot} {:#x} size {:#x}: {host}", v.address, v.size);
                }
            }
            if kind.starts_with("indexed") {
                let host = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
                    .map(|s| copy(&s))
                    .unwrap_or_else(|| "no copy".into());
                let _ = write!(text, "; index {:#x} size {:#x}: {host}", self.index.address, self.index.size);
            }
            for &t in &self.targets {
                if let Some(d) = texture(t as This) {
                    let _ = write!(text, "; target {d}");
                }
            }
            if let Some(d) = texture(self.depth as This) {
                let _ = write!(text, "; depth {d}");
            }
        }
        text
    }

    #[cfg(feature = "diagnostics")]
    fn placements(&self, kind: &str, compute: bool) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        let mut add = |what: &'static str| {
            if !out.contains(&what) {
                out.push(what);
            }
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return Vec::new();
        };
        for stage in &p.stages {
            let host = &stage.translated().host;
            if host.root_srvs.contains(&leila_shader::emit::SLOT_MEMORY) {
                match crate::memory::directory_in_pc() {
                    Some(true) => add("dir-pc"),
                    Some(false) => add("dir-card"),
                    None => {}
                }
            }
            if host.root_uavs.contains(&leila_shader::emit::SLOT_FAULTS) {
                add("faults-pc");
            }
            if host.root_srvs.contains(&leila_shader::emit::SLOT_STRIDES)
                && self.strides_heap().is_some_and(|h| h.contains("PC memory"))
            {
                add("strides-pc");
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot))
                    && let Some(s) = crate::shadow::find(*address, 1)
                {
                    add(s.placement());
                }
            }
            for u in stage.translated().used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    continue;
                };
                match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                    Some(View::Constant(..)) => add("up"),
                    Some(view) => {
                        if let Some((s, _, _)) = crate::descriptor::host::buffer_copy(&view) {
                            add(s.placement());
                        }
                    }
                    None => {}
                }
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0
                    && v.address != 0
                    && let Some(s) = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                {
                    add(s.placement());
                }
            }
            if kind.starts_with("indexed")
                && let Some(s) = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
            {
                add(s.placement());
            }
        }
        out
    }

    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, x: u32) {
        if self.masked_out() {
            return;
        }
        let x = if x > 65_535 {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(groups = x, "a mesh dispatch over 65,535 groups is cut to 65,535"));
            65_535
        } else {
            x
        };
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        list.flush_pending_barriers();
        list.note_work();
        list.note_gpu_work();
        let prepared = self.prepare_for(list, false, true);
        if prepared == Prepare::MaskedOut {
            return;
        }
        let ran = if prepared == Prepare::Ready {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("mesh {x}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("mesh"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded = self.record_before(list, false, || format!("mesh {x}"));
            let left_out = self.draw_left_out(list);
            if !left_out {
                crate::drawstat::around(list, crate::pipeline::peek_host_pipeline(self.pipeline as This), true, self.depth != 0, list.queries().open(), || unsafe {
                    list.list7.DispatchMesh(x, 1, 1)
                });
                list.note_work();
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            DRAWN.add(u64::from(!left_out));
            true
        } else {
            false
        };
        self.queried(list, ran);
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            crate::pipeline::tell_dropped("draw", self.pipeline as This);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    fn probe_view_words(
        &self,
        compute: bool,
        slot: u8,
        table_offset_dwords: u32,
        byte_offset: u64,
        count: usize,
    ) -> Vec<u32> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return Vec::new();
        };
        let Some(view) = crate::descriptor::view(table + u64::from(table_offset_dwords) * 4) else {
            return Vec::new();
        };
        let want = (count * 4) as u64;
        let addr = match view {
            View::Constant(addr, size) => {
                if byte_offset + want > u64::from(size) {
                    return Vec::new();
                }
                addr
            }
            View::Placed(_, resource, desc) => {
                const BUFFER: u32 = 1;
                let size = u64::from(resource[4]) | (u64::from(resource[5]) << 32);
                if resource[0] != BUFFER || byte_offset + want > size {
                    return Vec::new();
                }
                u64::from(desc[10]) | (u64::from(desc[11]) << 32)
            }
            _ => match crate::descriptor::host::buffer_range(&view) {
                Some((addr, size)) if byte_offset + want <= size => addr,
                _ => return Vec::new(),
            },
        };
        let mut bytes = vec![0u8; count * 4];
        if !addr.checked_add(byte_offset).is_some_and(|at| crate::host::read_into(at as *const u8, &mut bytes)) {
            return Vec::new();
        }
        bytes
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }

    fn resolve_table_resource(&self, compute: bool, slot: u8, offset_dwords: u32) -> Option<usize> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return None;
        };
        let view = crate::descriptor::view(table + u64::from(offset_dwords) * 4)?;
        let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
        match view {
            View::Shader(r, _) | View::Unordered(r, ..) => Some(r),
            _ => None,
        }
    }

    fn observe_rr_dispatch(&self, p: &HostPipeline) {
        if !crate::rr::ready() || crate::rr::quality().hit_distance {
            return;
        }
        if p.stages.iter().any(|s| s.shader.hash == "71883e40620a567a") {
            let words = self.probe_view_words(true, 1, 152, 0, 120);
            if !words.is_empty() {
                crate::rr::note_view(&words);
            }
        }
        if p.stages.iter().any(|s| s.shader.hash == "63381c3250b287fa")
            && let Some(resource) = self.resolve_table_resource(true, 1, 56)
        {
            crate::rr::note_hit_distance(resource);
        }
    }

    pub(crate) fn before_foreign(&mut self, list: &HostList) {
        if self.foveated.bound {
            crate::vrs::targets(list, &mut self.foveated, None, &[]);
        }
    }

    fn table_entry(&self, list: &HostList, u: &UsedResource, compute: bool) {
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(handle) else {
            return;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        if let Some(view) = host.mirror(index, handle, true) {
            #[cfg(feature = "diagnostics")]
            {
                let now = crate::nullviews::last();
                let why = if now != 0 { now } else { host.null_why(index) };
                crate::nullviews::note(why, u.slot, u.table_offset_dwords, &view);
            }
            readable(list, u.kind, &view, None);
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::is_texture_view(&view) {
                crate::texlevels::bind(std::ptr::from_ref(list) as usize, handle);
            }
        }
    }

    fn past_host(&self, u: &UsedResource, compute: bool) -> bool {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return false;
        };
        let end = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(table) else {
            return false;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(end)) else {
            return false;
        };
        index >= host.count()
    }

    fn sampler_tables(&self, list: &HostList, used: &[UsedResource], compute: bool) {
        #[cfg(feature = "diagnostics")]
        let _whole = {
            use crate::descriptor::host::drawstat;
            drawstat::span(drawstat::TABLES, drawstat::TABLES_T)
        };
        for u in used {
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                continue;
            };
            if self.heap_of(table).is_some_and(|h| h.samplers()) && !self.past_host(u, compute) {
                self.table_entry(list, u, compute);
            }
        }
    }

    fn table_lists(
        &mut self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        made: &mut Vec<(u8, u32)>,
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(feature = "diagnostics")]
        let _whole = (drawstat::span(drawstat::TABLES, drawstat::TABLES_T), drawstat::span(drawstat::LIST_BINDS, drawstat::LIST_T));
        let mut words = std::mem::take(&mut self.scratch.words);
        let mut starts = std::mem::take(&mut self.scratch.starts);
        let mut selected = std::mem::take(&mut self.scratch.selected);
        words.clear();
        starts.clear();
        let lists = (&mut words, &mut starts, &mut selected);
        let handle = self.stage_lists(list, t, plan, compute, made, lists);
        self.scratch.words = words;
        self.scratch.starts = starts;
        self.scratch.selected = selected;
        #[cfg(feature = "diagnostics")]
        if handle.is_none() {
            drawstat::add(drawstat::LIST_DROPPED, 1);
        }
        handle
    }

    fn stage_lists(
        &mut self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        made: &mut Vec<(u8, u32)>,
        (words, starts, selected): (&mut Vec<u32>, &mut Vec<Placed>, &mut Vec<u32>),
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let Some(heap) = (match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        }) else {
            once!("draw: dropped, a stage reads its tables through lists without a bound view heap");
            return None;
        };
        let host = heap.host()?;
        let heap_key = std::ptr::from_ref(heap) as usize;
        let staged_here = crate::descriptor::stage::region_in(&host.heap);
        let live = self.live.begin();
        self.seen.begin(list, live);
        let now = {
            let moved = crate::descriptor::stage::moved();
            self.seen.refreshes_now(list);
            self.seen.textures_now(list);
            self.seen.objects_now();
            Counts {
                moved,
                buffers: self.seen.buffers_emptied,
                textures: self.seen.textures_emptied,
                objects: self.seen.objects_emptied,
            }
        };
        if !t.host.half_views.is_empty() {
            crate::halves::add(crate::halves::N::Binds, 1);
        }
        for table_plan in &plan.tables {
            let slot = table_plan.slot;
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            let Some(first) = heap.index(table) else {
                for u in &table_plan.used {
                    if !self.past_host(u, compute) {
                        self.table_entry(list, u, compute);
                    }
                }
                continue;
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::LIST_TABLES, 1);
            let described = self.table_slots[usize::from(compute)]
                .get(usize::from(slot))
                .filter(|s| s.table == table)
                .map_or(Described::None, |s| s.described);
            let _table = match described {
                Described::Persistent(i) => crate::list::table_reading(i),
                _ => None,
            };
            let at = match described {
                Described::None => {
                    once!(
                        slot,
                        table = format_args!("{table:#x}"),
                        "descriptor table: a draw or dispatch reads one nothing described (not the table of its \
                         thread's last fill, not a persistent table), it is dropped"
                    );
                    crate::tablefill::add(crate::tablefill::N::Dropped, 1);
                    return None;
                }
                Described::Transient(_) => At::Slot(slot),
                Described::Persistent(i) => At::Persistent(i),
            };
            let picks: &[u32] = if table_plan.indexed.is_empty() && table_plan.halves.last().is_none_or(|&k| k < LIST_MOST) {
                &table_plan.halves
            } else {
                selected.clear();
                selected.extend(table_plan.indexed.iter().map(|index| {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    index.byte_offset.wrapping_add(constant << index.shift) / 32
                }));
                selected.extend_from_slice(&table_plan.halves);
                selected.sort_unstable();
                selected.dedup();
                if selected.last().is_some_and(|&k| k >= LIST_MOST) {
                    once!(slot, "table entry: one selected past the most a list holds is not written");
                    selected.retain(|&k| k < LIST_MOST);
                }
                &selected[..]
            };
            let reads = Reads { named: &table_plan.named, bits: &table_plan.named_bits, picks };
            let lent = self.lent.take().unwrap_or_default();
            let mut built = std::mem::replace(self.built_mut(compute, at), lent);
            if let At::Slot(slot) = at
                && let Some(slot) = self.table_slots[usize::from(compute)].get_mut(usize::from(slot))
            {
                slot.used = true;
            }
            let stood = self.stand(list, host, heap, heap_key, staged_here, (table, first, described), now, reads, &mut built);
            self.lent = Some(std::mem::replace(self.built_mut(compute, at), built));
            stood?;
            let reach = (table_plan.named.len() as u32).max(picks.last().map_or(0, |&k| k + 1));
            let twins = if table_plan.half_dwords.is_empty() {
                Vec::new()
            } else {
                half_twins(heap, &self.live, table, &table_plan.half_dwords)
            };
            let built = self.built_ref(compute, at);
            let len = built.words.len();
            let viewed: Vec<(u32, ResourceType)> =
                if built.bytes.is_empty() || (!table_plan.every_slot && table_plan.slot_bits.is_empty()) {
                    Vec::new()
                } else {
                    built
                        .bytes
                        .iter()
                        .filter(|&&k| {
                            let slot = table_plan.slot_bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
                            (table_plan.every_slot || slot) && reads.has(u32::from(k))
                        })
                        .filter_map(|&k| Some((u32::from(k), entry_kind(*built.entries.get(usize::from(*built.at.get(k as usize)?).checked_sub(1)?)?))))
                        .collect()
                };
            if twins.is_empty() && viewed.is_empty() && reach as usize <= len {
                starts.push(Placed { slot, source: Source::Table(at), len, chunk: built.chunk, offset: built.offset });
            } else {
                if reach > built.count {
                    once!(
                        slot,
                        reach,
                        count = built.count,
                        "table entry: a stage names or selects one at or past the table's size, it reads the null \
                         slot"
                    );
                }
                let start = words.len();
                words.extend_from_slice(&built.words);
                words.resize(start + len.max(reach as usize), host.title_null());
                let kinds: Vec<Option<ResourceType>> = twins
                    .iter()
                    .map(|(k, ..)| built.entries.iter().find(|&&e| e & crate::tablefill::INDEX == *k).map(|&e| entry_kind(e)))
                    .collect();
                if !twins.is_empty() {
                    crate::halves::add(crate::halves::N::Fresh, 1);
                }
                for ((k, view, twin), kind) in twins.iter().zip(kinds) {
                    let Some(kind) = kind else {
                        continue;
                    };
                    let word = self.twin_entry(list, host, heap_key, view, twin, kind)?;
                    if let Some(w) = words.get_mut(start + *k as usize) {
                        *w = word;
                    }
                }
                if table_plan.every_slot {
                    crate::tablefill::add(crate::tablefill::N::ByteViewsEvery, viewed.len() as u64);
                }
                for (k, kind) in viewed {
                    let word = self.view_entry(list, host, heap_key, table + u64::from(k) * 32, kind)?;
                    if let Some(w) = words.get_mut(start + k as usize) {
                        *w = word;
                    }
                }
                starts.push(Placed { slot, source: Source::Own(start), len: words.len() - start, chunk: 0, offset: 0 });
            }
            #[cfg(feature = "diagnostics")]
            if let Some(placed) = starts.last() {
                for &(dword, end, computed) in &table_plan.constant_reads {
                    let k = (dword / 8) as usize;
                    let word = match placed.source {
                        Source::Table(at) => self.built_ref(compute, at).words.get(k).copied(),
                        Source::Own(start) => words[start..start + placed.len].get(k).copied(),
                    };
                    if word.is_some_and(|w| w & leila_shader::emit::CONSTANTS_IN_HEAP != 0)
                        && let Some(View::Constant(address, size)) = crate::descriptor::view(table + k as u64 * 32)
                    {
                        let place = (std::ptr::from_ref(t) as usize, slot, dword);
                        crate::constcheck::read_past(place, address, size, end, computed, || program_of(self.pipeline, t));
                    }
                }
            }
        }
        let lone = starts.is_empty();
        if lone {
            words.push(host.title_null());
            starts.push(Placed { slot: 0, source: Source::Own(0), len: 1, chunk: 0, offset: 0 });
        }
        if !words.is_empty() {
            let (chunk, offset) = self.put(list, heap_key, host, words)?;
            for p in starts.iter_mut() {
                if let Source::Own(start) = p.source {
                    (p.chunk, p.offset) = (chunk, offset + start as u64 * 4);
                }
            }
        }
        let mut target = starts.iter().find(|p| matches!(p.source, Source::Own(_))).unwrap_or(&starts[0]).chunk;
        for _ in 0..3 {
            let away: usize = starts.iter().filter(|p| p.chunk != target).map(|p| p.len).sum();
            if away == 0 {
                break;
            }
            let (chunk, offset, to) = self.place(list, heap_key, host, away)?;
            let mut at = 0;
            for p in starts.iter_mut().filter(|p| p.chunk != target) {
                {
                    let from: &[u32] = match p.source {
                        Source::Table(table) => &self.built_ref(compute, table).words,
                        Source::Own(start) => &words[start..start + p.len],
                    };
                    unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to.add(at), p.len) };
                }
                (p.chunk, p.offset) = (chunk, offset + at as u64 * 4);
                if let Source::Table(table) = p.source {
                    let built = self.built_mut(compute, table);
                    (built.chunk, built.offset) = (p.chunk, p.offset);
                    crate::tablefill::add(crate::tablefill::N::Copied, 1);
                }
                at += p.len;
            }
            target = chunk;
        }
        #[cfg(feature = "diagnostics")]
        if crate::shows::stale_any() {
            for p in starts.iter() {
                let list_words: &[u32] = match p.source {
                    Source::Table(table) => &self.built_ref(compute, table).words,
                    Source::Own(start) => &words[start..start + p.len],
                };
                crate::shows::listed(list_words, |slot| host.cpu(slot).ptr, || program_of(self.pipeline, t));
            }
        }
        let view = match self.scratch_slot((heap_key, target), view_mru()) {
            Some(view) if starts.iter().all(|p| p.chunk == target) => view,
            _ => {
                once!("draw: dropped, a stage's table lists could not be put in one scratch chunk");
                return None;
            }
        };
        if !plan.direct.is_empty() {
            let mut views = std::mem::take(&mut self.root_views);
            views.bind(heap_key, host.root_heap.get().copied(), &plan.direct, plan.cbvs, |slot| {
                let p = starts.iter().find(|p| p.slot == slot && !lone)?;
                let data = match p.source {
                    Source::Table(at) => &self.built_ref(compute, at).words[..],
                    Source::Own(start) => &words[start..start + p.len],
                };
                Some((p.offset, data))
            });
            self.root_views = views;
        }
        if !lone {
            made.extend(starts.iter().map(|p| (p.slot, (p.offset * 8) as u32)));
        }
        Some(host.gpu_handle(view))
    }

    #[allow(clippy::too_many_arguments)]
    fn stand(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap: &crate::descriptor::Heap,
        heap_key: usize,
        staged_here: bool,
        (table, first, described): (u64, u32, Described),
        now: Counts,
        reads: Reads<'_>,
        built: &mut Built,
    ) -> Option<()> {
        use crate::tablefill::{self, N};
        let writes = match described {
            Described::Persistent(i) => tablefill::writes(i),
            _ => 0,
        };
        let stands = built.made
            && built.part == self.part
            && built.list == list.id()
            && built.live == self.live.serial()
            && built.heap == heap_key
            && built.writes == writes;
        let in_heap = entries_in(heap, table);
        let title = |k: u32| (k < in_heap).then_some(first + k);
        let handle = |k: u32| table + u64::from(k) * 32;
        if !stands {
            let layout = match described {
                Described::Transient(layout) => layout,
                _ => 0,
            };
            let whole = if !std::mem::take(&mut built.prior) || layout == 0 {
                Some(N::WholeNone)
            } else if built.layout != layout {
                Some(N::WholeLayout)
            } else if built.part != self.part
                || built.list != list.id()
                || built.live != self.live.serial()
                || built.heap != heap_key
            {
                Some(N::WholeList)
            } else if built.counts.moved != now.moved {
                Some(N::WholeMoved)
            } else {
                None
            };
            let from_before = whole.is_none();
            let by_told = built.by_told();
            built.made = false;
            std::mem::swap(&mut built.entries, &mut built.before);
            std::mem::swap(&mut built.bytes, &mut built.before_bytes);
            built.entries.clear();
            built.bytes.clear();
            let count = tablefill::entries(described, &mut built.entries)?;
            let held = if by_told { built.before.len() } else { built.records.len() };
            if from_before
                && built.entries.len() == built.before.len()
                && (held != built.entries.len()
                    || !sized_for(count, built.words.len(), built.at.len()))
            {
                once!(
                    entries = built.entries.len(),
                    records = held,
                    words = built.words.len(),
                    at = built.at.len(),
                    count,
                    "descriptor tables: the list before is short of a record, a word or a place for some entry; built whole (said once)"
                );
            }
            let from_before = from_before
                && count == built.count
                && names_the_same(&built.entries, &built.before, held)
                && sized_for(count, built.words.len(), built.at.len());
            if !from_before {
                if layout != 0 {
                    tablefill::add(whole.unwrap_or(N::WholeNames), 1);
                }
                built.words.clear();
                built.words.resize(count.max(1) as usize, host.title_null());
                built.at.clear();
                built.at.resize(built.words.len(), 0);
                built.prepare_snapshots(if by_told { 0 } else { layout });
            }
            let emptied = (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures);
            let opened = built.counts.objects != now.objects;
            let mut changed = !from_before;
            let (mut carried, mut next_bytes) = (0u64, 0);
            built.found.clear();
            if from_before {
                built.found.resize(built.words.len().div_ceil(64), 0);
            }
            let entry_cache_on = crate::perf_flags::entry_cache();
            if entry_cache_on {
                self.entry_cache.sync(list.id(), self.live.serial(), heap_key, now.moved);
            }
            let (mut stat_total, mut stat_carried, mut stat_c61_hits, mut stat_bytes, mut stat_list_entry) = (0u64, 0u64, 0u64, 0u64, 0u64);
            let told = built.same;
            let (mut compared, mut missed) = (0u64, 0u64);
            built.rebuild_entries(|built, i, e| {
                stat_total += 1;
                let k = e & tablefill::INDEX;
                let slot = k as TableSlot;
                let snapshots = keeps_record_snapshots(layout) && !by_told;
                let read = || {
                    title(k).map(|_| unsafe { (handle(k) as *const [u64; 4]).read_unaligned() })
                };
                let same = from_before && told.is_some_and(|bits| k < 64 && bits >> k & 1 != 0) && title(k).is_some();
                let mut record = if snapshots || (entry_cache_on && !same) { read() } else { None };
                let before = if snapshots {
                    built.records.get_mut(i).and_then(|saved| {
                        if from_before && record.is_some() && *saved == record {
                            Some(built.before[i])
                        } else {
                            *saved = record;
                            None
                        }
                    })
                } else if same {
                    Some(built.before[i])
                } else {
                    None
                };
                if snapshots && from_before && told.is_some() {
                    compared += 1;
                    missed += u64::from(before.is_some() && !same);
                    if same && before.is_none() {
                        crate::nativedraws::failed(handle(k), k);
                    }
                }
                let was_bytes = from_before && built.before_bytes.get(next_bytes) == Some(&slot);
                next_bytes += usize::from(was_bytes);
                let carries = |old: u32| match Own::of(old) {
                    Own::None => true,
                    Own::Place => was_bytes || built.words[k as usize] & leila_shader::emit::CONSTANTS_IN_HEAP != 0,
                    Own::View | Own::Refused => false,
                };
                let kept = match before {
                    Some(old) if carries(old) => {
                        #[cfg(feature = "diagnostics")]
                        self.carry_checked(list, title(k), host, heap_key, staged_here, handle(k), old, built.words[k as usize], was_bytes);
                        let carried_entry = match Lasts::of(old) {
                            Lasts::Counts if emptied => old | OWED,
                            Lasts::Opening if opened => old | OWED,
                            _ => old,
                        };
                        if was_bytes {
                            built.bytes.push(slot);
                        }
                        carried += 1;
                        stat_carried += 1;
                        return Some(carried_entry);
                    }
                    Some(old) if Own::of(old) != Own::Place => Some((Own::of(old), built.words[k as usize])),
                    _ => None,
                };
                let kind_bits = ((e >> tablefill::CLASS_SHIFT) & 3) as u8;
                if entry_cache_on && same && record.is_none() {
                    record = read();
                }
                if entry_cache_on
                    && let Some(rec) = record
                    && let Some((entry, cached_bytes)) = self.entry_cache.lookup(rec, kind_bits, now, reads.has(k))
                {
                    stat_c61_hits += 1;
                    if cached_bytes {
                        built.bytes.push(slot);
                    }
                    if from_before && !entry.owed {
                        built.found[k as usize / 64] |= 1 << (k % 64);
                    }
                    changed |= entry.word != built.words[k as usize];
                    built.words[k as usize] = entry.word;
                    built.at[k as usize] = i as u16 + 1;
                    if snapshots {
                        built.records[i] = record;
                    }
                    return Some(walked(e, &entry));
                }
                if from_before {
                    built.found[k as usize / 64] |= 1 << (k % 64);
                }
                let (entry, resolved_bytes) = match title(k).and_then(|_| bytes_word(list, host, handle(k))) {
                    Some(word) => {
                        stat_bytes += 1;
                        built.bytes.push(slot);
                        (Entry { word, owed: false, lasts: Lasts::List, own: Own::Place }, true)
                    }
                    None => {
                        stat_list_entry += 1;
                        (
                            self.list_entry(list, title(k), host, heap_key, staged_here, handle(k), entry_kind(e), reads.has(k), kept)?,
                            false,
                        )
                    }
                };
                if entry_cache_on
                    && let Some(rec) = record
                    && (entry.own == Own::None
                        || (entry.own == Own::Place
                            && (resolved_bytes || entry.word & leila_shader::emit::CONSTANTS_IN_HEAP != 0)))
                {
                    self.entry_cache.insert(rec, kind_bits, &entry, resolved_bytes, now);
                }
                changed |= entry.word != built.words[k as usize];
                built.words[k as usize] = entry.word;
                built.at[k as usize] = i as u16 + 1;
                if snapshots {
                    built.records[i] = record;
                }
                Some(walked(e, &entry))
            })?;
            if stat_total != 0 && entry_cache_counted() {
                ENTRY_CACHE_STATS[0].fetch_add(stat_total, Ordering::Relaxed);
                ENTRY_CACHE_STATS[1].fetch_add(stat_carried, Ordering::Relaxed);
                ENTRY_CACHE_STATS[2].fetch_add(stat_c61_hits, Ordering::Relaxed);
                ENTRY_CACHE_STATS[3].fetch_add(stat_bytes, Ordering::Relaxed);
                ENTRY_CACHE_STATS[4].fetch_add(stat_list_entry, Ordering::Relaxed);
            }
            if changed {
                (built.chunk, built.offset) = self.put(list, heap_key, host, &built.words)?;
            }
            (built.part, built.list, built.live, built.heap, built.writes) =
                (self.part, list.id(), self.live.serial(), heap_key, writes);
            (built.counts, built.count, built.layout, built.made) = (now, count, layout, true);
            built.built_of_fill();
            if compared != 0 {
                crate::nativedraws::compared(compared, missed);
            }
            tablefill::add(if matches!(described, Described::Persistent(_)) { N::BuiltPersistent } else { N::BuiltTransient }, 1);
            tablefill::add(N::Entries, built.entries.len() as u64);
            tablefill::add(N::Bytes, built.bytes.len() as u64);
            if !from_before {
                return Some(());
            }
            tablefill::add(N::Carries, 1);
            tablefill::add(N::Carried, carried);
            tablefill::add(N::CarriesInPlace, u64::from(!changed));
        }
        if built.counts.moved != now.moved {
            tablefill::add(N::Retaken, 1);
            let mut changed = false;
            for e in &mut built.entries {
                let k = *e & tablefill::INDEX;
                if built.bytes.contains(&(k as TableSlot)) {
                    continue;
                }
                let word = &mut built.words[k as usize];
                let kept = match Own::of(*e) {
                    Own::None => None,
                    own => Some((own, *word)),
                };
                let entry =
                    self.list_entry(list, title(k), host, heap_key, staged_here, handle(k), entry_kind(*e), reads.has(k), kept);
                let Some(entry) = entry else {
                    built.made = false;
                    return None;
                };
                changed |= entry.word != *word;
                *word = entry.word;
                *e = walked(*e, &entry);
            }
            built.owe();
            if changed {
                let Some(place) = self.put(list, heap_key, host, &built.words) else {
                    built.made = false;
                    return None;
                };
                (built.chunk, built.offset) = place;
            }
            built.counts = now;
            return Some(());
        }
        if built.counts != now {
            let emptied = (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures);
            let opened = built.counts.objects != now.objects;
            if emptied {
                tablefill::add(N::Emptied, 1);
            }
            if opened {
                tablefill::add(N::Opened, 1);
            }
            for e in &mut built.entries {
                match Lasts::of(*e) {
                    Lasts::Counts if emptied => *e |= OWED,
                    Lasts::Opening if opened => *e |= OWED,
                    _ => {}
                }
            }
            built.owe();
            built.counts = now;
        }
        if built.owed == 0 {
            built.found.clear();
            if stands {
                tablefill::add(N::Found, 1);
                tablefill::add(N::Skipped, 1);
            }
            return Some(());
        }
        let mut worked = 0;
        let mut work = |state: &mut Self, built: &mut Built, k: u32| {
            let i = usize::from(built.at[k as usize]) - 1;
            let e = built.entries[i];
            worked += 1;
            if let Some(lasts) = state.read_entry(list, title(k), built.words[k as usize], handle(k), entry_kind(e)) {
                built.entries[i] = e & !(OWED | 3 << LASTS_SHIFT) | (lasts as u32) << LASTS_SHIFT;
                built.owed -= 1;
                built.owing[k as usize / 64] &= !(1 << (k % 64));
            }
        };
        for at in 0..built.owing.len().min(reads.bits.len()) {
            let mut both = built.owing[at] & reads.bits[at] & !built.found.get(at).copied().unwrap_or(0);
            while both != 0 {
                work(self, built, at as u32 * 64 + both.trailing_zeros());
                both &= both - 1;
            }
        }
        for &k in reads.picks {
            if !reads.names(k) && built.owes(k) && !built.found.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0) {
                work(self, built, k);
            }
        }
        built.found.clear();
        if !stands {
        } else if worked == 0 {
            tablefill::add(N::Found, 1);
        } else {
            tablefill::add(N::Worked, 1);
            tablefill::add(N::WorkedEntries, worked);
        }
        Some(())
    }

    #[cfg(feature = "diagnostics")]
    #[allow(clippy::too_many_arguments)]
    fn carry_checked(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        old: u32,
        word: u32,
        was_bytes: bool,
    ) {
        use crate::tablefill::{self, N};
        let found = if was_bytes {
            bytes_word(list, host, handle)
        } else {
            self.list_entry(list, title, host, heap_key, staged_here, handle, entry_kind(old), false, None)
                .filter(|e| e.own == Own::of(old))
                .map(|e| e.word)
        };
        tablefill::add(N::CarryCompared, 1);
        if found == Some(word) {
            return;
        }
        let record = crate::descriptor::staged_record(handle);
        if !was_bytes && Own::of(old) == Own::None && crate::descriptor::stage::of_ended_set(word) {
            tablefill::add(N::CarrySetEnded, 1);
            return;
        }
        tablefill::add(N::CarryDifferent, 1);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                handle = format_args!("{handle:#x}"),
                word = format_args!("{word:#x}"),
                found = ?found.map(|w| format!("{w:#x}")),
                was_bytes,
                own = Own::of(old) as u32,
                record = ?record.map(|r| format!("i {:#x} generation {:#x} carried {:x?}", r.i, r.generation, r.carried)),
                quick = ?record.as_ref().and_then(crate::descriptor::stage::quick).map(|q| format!("{:#x} carried {}", q.index, q.carried)),
                "table lists: a list carries for a record another word than a build finds (the first 8 are said)"
            );
        }
    }

    fn read_entry(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        word: u32,
        handle: u64,
        kind: ResourceType,
    ) -> Option<Lasts> {
        use crate::descriptor::stage;
        if title.is_none() {
            return Some(Lasts::List);
        }
        if let Some(r) = crate::descriptor::staged_record(handle)
            && let Some(q) = stage::quick(&r)
            && q.index == word
            && let Some(n) = stage::numbered(word)
        {
            if self.seen.named.test(n)
                && let Some(lasts) = self.seen.ready(list, n, kind, q.texture)
            {
                #[cfg(feature = "diagnostics")]
                self.repeat_checked(list, &r, !q.texture);
                count_view(Sight::Repeat);
                return Some(lasts);
            }
            if let Some(taken) = stage::find(&r, &self.live)
                && taken.index() == word
            {
                return match readable(list, kind, taken.view(), Some(&taken)) {
                    Some(steady) if self.seen.named.test(n) => {
                        self.seen.made_ready(list, n, steady);
                        Some(steady.lasts())
                    }
                    _ => None,
                };
            }
        }
        match crate::descriptor::view(handle) {
            Some(View::Constant(..)) | None => Some(Lasts::List),
            Some(view) => readable(list, kind, &view, None).map(Steady::lasts),
        }
    }

    fn built_mut(&mut self, compute: bool, at: At) -> &mut Box<Built> {
        match at {
            At::Slot(slot) => &mut self.table_slots[usize::from(compute)][usize::from(slot)].built,
            At::Persistent(i) => {
                let pool = &mut self.built_pool;
                self.persistent.entry(i).or_insert_with(|| pool.pop().unwrap_or_default())
            }
        }
    }

    fn built_ref(&self, compute: bool, at: At) -> &Built {
        match at {
            At::Slot(slot) => &self.table_slots[usize::from(compute)][usize::from(slot)].built,
            At::Persistent(i) => &self.persistent[&i],
        }
    }

    fn place(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        n: usize,
    ) -> Option<(usize, u64, *mut u32)> {
        let Some((buffer, offset, to)) = list.scratch_words(n) else {
            once!("draw: dropped, no scratch memory for a stage's table lists");
            return None;
        };
        let chunk = buffer.as_raw() as usize;
        let cache = view_mru();
        if self.scratch_slot((heap_key, chunk), cache).is_none() {
            let view = self.single(heap_key, host)?;
            let width = unsafe { buffer.GetDesc() }.Width;
            let _ = host.raw_at(view, &buffer, 0, width);
            self.list_views.insert((heap_key, chunk), view);
            if cache {
                self.last_list_view = Some(((heap_key, chunk), view));
            }
        }
        Some((chunk, offset, to))
    }

    fn put(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        words: &[u32],
    ) -> Option<(usize, u64)> {
        let (chunk, offset, to) = self.place(list, heap_key, host, words.len())?;
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len()) };
        Some((chunk, offset))
    }

    #[allow(clippy::too_many_arguments)]
    fn list_entry(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        kind: ResourceType,
        read: bool,
        kept: Option<(Own, u32)>,
    ) -> Option<Entry> {
        use crate::descriptor::stage::{self, Found, Got};
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let count = |_what: usize| {
            #[cfg(feature = "diagnostics")]
            drawstat::add(_what, 1);
        };
        #[cfg(feature = "diagnostics")]
        let (staged_kind, constant_kind, single_kind, null_kind, elsewhere_kind) =
            (drawstat::LIST_STAGED, drawstat::LIST_CONSTANT, drawstat::LIST_SINGLE, drawstat::LIST_NULL, drawstat::LIST_ELSEWHERE);
        #[cfg(feature = "diagnostics")]
        let constant_made_kind = drawstat::CONSTANTS_MADE;
        #[cfg(not(feature = "diagnostics"))]
        let (staged_kind, constant_kind, single_kind, null_kind, elsewhere_kind, constant_made_kind) = (0, 0, 0, 0, 0, 0);
        let kept_as = |own: Own| kept.and_then(|(was, word)| (was == own).then_some(word));
        let as_constants = || {
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OTHER_RECORD, u64::from(kind == ResourceType::Cbv));
        };
        if title.is_none() {
            count(null_kind);
            return Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None });
        }
        let record = crate::descriptor::staged_record(handle);
        if staged_here
            && let Some(r) = &record
            && let Some(q) = stage::quick(r)
            && let Some(n) = stage::numbered(q.index)
            && self.seen.named.test(n)
        {
            let ready = self.seen.ready(list, n, kind, q.texture);
            if ready.is_some() || !read {
                #[cfg(feature = "diagnostics")]
                self.repeat_checked(list, r, read && !q.texture);
                count_view(if q.carried { Sight::Carried } else { Sight::Table });
                count_view(Sight::Repeat);
                count(staged_kind);
                as_constants();
                let lasts = ready.unwrap_or(Lasts::Counts);
                return Some(Entry { word: q.index, owed: ready.is_none(), lasts, own: Own::None });
            }
        }
        let after = |view: &View, staged: Option<&stage::Taken>| {
            if read { readable(list, kind, view, staged) } else { None }
        };
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        let null_read = |_view: &View| {
            #[cfg(feature = "diagnostics")]
            if read {
                crate::nullviews::note(crate::nullviews::buffer_why(crate::nullviews::last()), 0, 0, _view);
            }
        };
        let view = match record {
            Some(r) if staged_here => match stage::take(&r, &self.live) {
                Got::Staged(taken) => {
                    #[cfg(feature = "diagnostics")]
                    let why = taken.why();
                    #[cfg(not(feature = "diagnostics"))]
                    let why = 0;
                    #[cfg(feature = "diagnostics")]
                    if read {
                        crate::nullviews::note(crate::nullviews::buffer_why(why), 0, 0, taken.view());
                    }
                    let index = taken.index();
                    let n = stage::numbered(index);
                    count_view(match (taken.made, taken.found) {
                        (true, _) => Sight::Made,
                        (false, Found::Table) => Sight::Table,
                        (false, Found::Carried) => Sight::Carried,
                        (false, Found::Fallback) => Sight::Fallback,
                    });
                    match n {
                        Some(n) if self.seen.named.test(n) => count_view(Sight::Repeat),
                        _ => {
                            count_view(Sight::First);
                            if let Some(n) = n {
                                self.seen.named.set(n);
                            }
                        }
                    }
                    let texture = taken.is_texture();
                    debug_assert_eq!(
                        texture,
                        crate::descriptor::host::is_texture_view(taken.view()),
                        "the staged view's kept texture flag must match the view"
                    );
                    if !n.is_some_and(|n| self.seen.ready(list, n, kind, texture).is_some())
                        && let Some(steady) = after(taken.view(), Some(&taken))
                        && let Some(n) = n
                        && why == 0
                    {
                        self.seen.made_ready(list, n, steady);
                    }
                    let ready = n.and_then(|n| self.seen.ready(list, n, kind, texture));
                    count(staged_kind);
                    as_constants();
                    let lasts = ready.unwrap_or(Lasts::Counts);
                    return Some(Entry { word: index, owed: ready.is_none(), lasts, own: Own::None });
                }
                Got::Direct(view) | Got::Other(view) => Some(view),
                Got::Refused(view) => {
                    null_read(&view);
                    let index = match kept_as(Own::Refused) {
                        Some(index) => index,
                        None => {
                            let index = self.single(heap_key, host)?;
                            host.make_null_for(index, &view);
                            index
                        }
                    };
                    let steady = after(&view, None);
                    count(single_kind);
                    as_constants();
                    return Some(Entry { word: index, owed: steady.is_none(), lasts: lasts_of(steady), own: Own::Refused });
                }
                Got::Gone => None,
            },
            _ => {
                let view = crate::descriptor::view(handle);
                if record.is_some() && view.as_ref().is_some_and(|v| !matches!(v, View::Constant(..))) {
                    count(elsewhere_kind);
                }
                view
            }
        };
        let constants = |word: u32| Some(Entry { word, owed: false, lasts: Lasts::List, own: Own::Place });
        if matches!(view, Some(View::Constant(..)))
            && let Some(word) = kept_as(Own::Place)
        {
            if crate::perf_flags::cbv_remember() && word & leila_shader::emit::CONSTANTS_IN_HEAP == 0 {
                self.root_views.remember_kept(heap_key, word);
            }
            count(constant_kind);
            return constants(word);
        }
        match view {
            Some(View::Constant(address, size)) if address == 0 || size == 0 => {
                let index = self.null_constants(heap_key, host)?;
                count(constant_kind);
                #[cfg(feature = "diagnostics")]
                drawstat::add(drawstat::CONSTANTS_NULL, 1);
                constants(index)
            }
            Some(View::Constant(address, size)) => match table_constants(list, host, &mut self.memo, address, size) {
                Some(Constants::InHeap(units)) => {
                    count(constant_kind);
                    #[cfg(feature = "diagnostics")]
                    {
                        list.heap_constants(address, size, self.pipeline);
                        drawstat::add(drawstat::CONSTANTS_OTHER_KIND, u64::from(kind != ResourceType::Cbv));
                    }
                    constants(leila_shader::emit::CONSTANTS_IN_HEAP | units)
                }
                Some(Constants::At(buffer, offset)) => {
                    let index = self.single(heap_key, host)?;
                    if let Some(raw) = host.raw_at(index, &buffer, offset, u64::from(size).next_multiple_of(256)) {
                        self.root_views.made(heap_key, index, raw);
                    }
                    count(constant_kind);
                    count(constant_made_kind);
                    constants(index)
                }
                None => {
                    count(null_kind);
                    Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None })
                }
            },
            Some(view) => {
                let index = match kept_as(Own::View) {
                    Some(index) => index,
                    None => {
                        let index = self.single(heap_key, host)?;
                        if let Some(resource) = host.make_held(index, &view) {
                            self.held.push(HeldResource(resource));
                        }
                        index
                    }
                };
                null_read(&view);
                let steady = after(&view, None);
                count(single_kind);
                as_constants();
                Some(Entry { word: index, owed: steady.is_none(), lasts: lasts_of(steady), own: Own::View })
            }
            None => {
                once!("table entry: one its layout names holds no view, it is given the null slot");
                count(null_kind);
                Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None })
            }
        }
    }

    fn view_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        handle: u64,
        kind: ResourceType,
    ) -> Option<u32> {
        let Some(view) = crate::descriptor::view(handle) else {
            return Some(host.title_null());
        };
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, &view) {
            self.held.push(HeldResource(resource));
        }
        readable(list, kind, &view, None);
        crate::tablefill::add(crate::tablefill::N::ByteViews, 1);
        Some(index)
    }

    fn twin_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        view: &View,
        twin: &View,
        kind: ResourceType,
    ) -> Option<u32> {
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, twin) {
            self.held.push(HeldResource(resource));
        }
        readable(list, kind, view, None);
        crate::halves::add(crate::halves::N::Twins, 1);
        Some(index)
    }

    #[cfg(feature = "diagnostics")]
    fn repeat_checked(&self, list: &HostList, r: &crate::descriptor::Record, refreshed: bool) {
        use crate::descriptor::host::drawstat;
        drawstat::add(drawstat::REPEAT_COMPARED, 1);
        let Some(taken) = crate::descriptor::stage::find(r, &self.live) else {
            return;
        };
        let Some(((shadow, address, len), _, _)) = taken.answer().filter(|_| refreshed) else {
            return;
        };
        if !shadow.refresh_asked(list, address, len) {
            repeat_differs("a staged buffer view's refresh or its copy's hold", address, list.refresh_key().1);
        }
        if let Some(object) = shadow.object()
            && object.in_class()
            && self.seen.opened == crate::bufobj::opened()
            && object.lock_open()
            && !list.noted_open_use(object)
        {
            repeat_differs("a buffer object's use under an open write lock", address, self.seen.opened);
        }
    }

    fn null_constants(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        if let Some(&index) = self.list_views.get(&(heap_key, 0)) {
            return Some(index);
        }
        let index = self.single(heap_key, host)?;
        host.null_raw_at(index);
        self.list_views.insert((heap_key, 0), index);
        Some(index)
    }

    fn scratch_slot(&mut self, key: (usize, usize), cache: bool) -> Option<u32> {
        if cache && let Some((last, slot)) = self.last_list_view && last == key {
            return Some(slot);
        }
        let slot = *self.list_views.get(&key)?;
        if cache {
            self.last_list_view = Some((key, slot));
        }
        Some(slot)
    }

    fn single(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        if self.singles.0 != heap_key {
            self.singles = (heap_key, Vec::new());
        }
        if let Some(index) = self.singles.1.pop() {
            return Some(index);
        }
        let (first, n) = match host.dynamic(SINGLES_AT_ONCE) {
            Some(first) => (first, SINGLES_AT_ONCE),
            None => (host.dynamic(1)?, 1),
        };
        self.dynamic.push((heap_key, first, n));
        #[cfg(feature = "diagnostics")]
        crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_SINGLES, u64::from(n));
        self.singles.1.extend((first + 1..first + n).rev());
        Some(first)
    }

    #[cfg(feature = "diagnostics")]
    fn trace(&self, kind: &str, count: u32, first: u32) {
        static TRACED: AtomicU64 = AtomicU64::new(0);
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let listed = crate::capture::listed(crate::queue::presented() + 1);
        let logged = listed || TRACED.fetch_add(1, Ordering::Relaxed) < 64;
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter_map(|&t| crate::resource::host_made(t as This))
            .map(|t| {
                let d = unsafe { t.GetDesc() };
                format!("{}x{} f{}", d.Width, d.Height, d.Format.0)
            })
            .collect();
        let v = self.vertex[0];
        let line = format!(
            "{kind} {count} from {first} topology {} pipeline {:#x} targets {targets:?} vb {:#x}+{} stride {} reads {:?}",
            self.topology,
            self.pipeline,
            v.address,
            v.size,
            v.stride,
            self.reads(false)
        );
        if logged {
            tracing::debug!("draw {line}");
        }
        let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
        if frame.len() < 256 {
            frame.push(line);
        }
    }

    #[cfg(feature = "diagnostics")]
    fn reads(&self, compute: bool) -> Vec<String> {
        let Some(p) = crate::pipeline::peek_host_pipeline(self.pipeline as This) else {
            return vec!["no host pipeline".into()];
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            let t = stage.translated();
            for u in &t.used {
                let what = match (u.root, self.roots_ref(compute).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        describe(crate::descriptor::view(handle).as_ref())
                    }
                    (root, _) => format!("{root:?}"),
                };
                out.push(format!(
                    "{} {:?} s{}+{}: {what}",
                    stage.shader.hash, u.kind, u.slot, u.table_offset_dwords
                ));
            }
        }
        out
    }

    fn before_shown_target(&self, list: &HostList, triangle: bool) {
        if self.depth != 0 {
            return;
        }
        let &[target] = self.targets.as_slice() else {
            return;
        };
        let Some(p) = self
            .cached_pipeline()
            .or_else(|| crate::pipeline::peek_host_pipeline(self.pipeline as This))
        else {
            return;
        };
        if p.compute || p.mesh {
            return;
        }
        crate::hudless::before_target_draw(list, target as This, p, triangle);
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        if self.masked_out() {
            return;
        }
        if self.letterbox_strip(vertices, instances, first) {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        list.flush_pending_barriers();
        list.note_work();
        list.note_gpu_work();
        let prepared = self.prepare(list, false);
        if prepared == Prepare::MaskedOut {
            return;
        }
        let ready = prepared == Prepare::Ready;
        let rects = ready && self.topology == RECTANGLES && !self.completes_rects();
        let ran = ready && (!rects || self.rectangles(list, vertices, first));
        if rects {
            self.input_vertex = None;
        }
        if ran {
            if crate::hudless::wanted() {
                self.before_shown_target(list, vertices == 3 && instances == 1);
            }
            let (count, from) = if rects {
                (vertices / 3 * 6, 0)
            } else {
                (vertices, first)
            };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("draw"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded =
                self.record_before(list, false, || format!("draw {count}x{instances} from {from} instance {first_instance}"));
            let left_out = self.draw_left_out(list);
            let hud = self.hud_viewport();
            let frontend = hud.or_else(|| if count == 3 && instances == 1 { self.native_frontend_viewport() } else { None });
            if let Some(viewport) = hud { self.set_hud_scissors(list, viewport); }
            if let Some(viewport) = frontend {
                viewports(list, &[viewport]);
            }
            if !left_out {
                crate::drawstat::around(list, crate::pipeline::peek_host_pipeline(self.pipeline as This), true, self.depth != 0, list.queries().open(), || unsafe {
                    list.list
                        .DrawInstanced(count, instances, from, first_instance)
                });
                list.note_work();
            }
            if hud.is_some() { scissors(list, &self.scissors); }
            if frontend.is_some() {
                viewports(list, &self.viewports);
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            DRAWN.add(u64::from(!left_out));
            if !left_out && crate::rrraw::armed() && vertices == 3 && instances == 1 {
                self.raw_trace_drawn(list);
            }
        }
        self.queried(list, ran);
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            crate::pipeline::tell_dropped("draw", self.pipeline as This);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    pub(crate) fn queried(&self, list: &HostList, ran: bool) {
        if !list.queries().open() {
            return;
        }
        crate::query::drawn(list, ran, || match crate::pipeline::peek_host_pipeline(self.pipeline as This) {
            Some(p) if ran => format!(
                "{}; {} colour targets, depth target {}",
                if p.state.is_empty() { "no state" } else { &p.state },
                self.targets.len(),
                self.depth != 0
            ),
            _ => "not drawn".to_owned(),
        });
    }

    #[inline]
    fn before_distant_windows(&mut self, list: &HostList, p: &HostPipeline) {
        if !window_fence()
            || !p.stages.iter().any(|s| s.shader.stage == "pixel" && draws_distant_windows(&s.shader.hash))
            || self.windows_waited == list.id()
        {
            return;
        }
        crate::barriers::wait(list, crate::barriers::Wait::DistantWindows);
        self.windows_waited = list.id();
        crate::ablate::did(crate::flip::WINDOW_FENCE, 1);
    }

    fn completes_rects(&self) -> bool {
        crate::pipeline::peek_host_pipeline(self.pipeline as This).is_some_and(|p| p.rects)
    }

    #[inline]
    fn draw_left_out(&mut self, list: &HostList) -> bool {
        (crate::flip::on(crate::ablate::ANY_DRAW) || self.scissors_emptied) && self.draw_left_out_slow(list)
    }

    #[cold]
    fn draw_left_out_slow(&mut self, list: &HostList) -> bool {
        use crate::ablate::Draw;
        let how = crate::pipeline::peek_host_pipeline(self.pipeline as This)
            .map_or(Draw::Whole, |p| crate::ablate::draw(p, self.depth != 0));
        if how == Draw::Out {
            return true;
        }
        let empty = how == Draw::NoPixels;
        if empty != self.scissors_emptied {
            if empty {
                scissors(list, &[RECT::default()]);
            } else if let Some(rects) = self.scissors_to_replay() {
                scissors(list, rects);
            }
            self.scissors_emptied = empty;
        }
        false
    }

    fn set_hud_scissors(&mut self, list: &HostList, viewport: D3D12_VIEWPORT) {
        self.scissors_emptied = false;
        map_hud_scissors_into(&mut self.hud_scissors, &self.scissors, viewport);
        scissors(list, &self.hud_scissors);
    }

    fn hud_viewport(&mut self) -> Option<D3D12_VIEWPORT> {
        if !crate::hud_layout::active() {
            return None;
        }
        let &[target] = self.targets.as_slice() else { return None };
        let resource = crate::resource::host_copy_made(target as This)?;
        let desc = unsafe { resource.texture.GetDesc() };
        let [viewport] = self.viewports.as_slice() else { return None };
        if (desc.Width, desc.Height, desc.Format.0) != (3840, 2160, 28)
            || (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, 3840.0, 2160.0)
        {
            return None;
        }
        let pipeline = self.cached_pipeline().or_else(|| crate::pipeline::host_pipeline(self.pipeline as This))?;
        if pipeline.stages.iter().any(|s| s.shader.hash == "2372f66e8b65736f") {
            self.hud_radar_group = (|| {
                let Root::Table(table) = self.roots_ref(false).first()? else { return None };
                let View::Constant(address, 768) = crate::descriptor::view(*table)? else { return None };
                let mut bytes = [0u8; 16];
                if !crate::host::read_into(address as *const u8, &mut bytes) { return None; }
                let x = f32::from_le_bytes(bytes[..4].try_into().ok()?);
                let translation = f32::from_le_bytes(bytes[12..].try_into().ok()?);
                Some((x - 0.3229167).abs() < 0.0001 && (translation + 0.97083336).abs() < 0.0001)
            })().is_some_and(|matched| matched) as u8;
        }
        let minimap = (|| {
            if !pipeline.stages.iter().any(|s| s.shader.hash == "67e814f3c3be6dac")
                || !pipeline.stages.iter().any(|s| s.shader.hash == "46447d58f4954cd1")
            {
                return None;
            }
            let Root::Table(table) = self.roots_ref(false).first()? else { return None };
            let View::Shader(source, _) = crate::descriptor::view(*table)? else { return None };
            let source = crate::resource::host_copy_made(source as This)?;
            let source = unsafe { source.texture.GetDesc() };
            Some((source.Width, source.Height, source.Format.0) == (994, 624, 87))
        })().unwrap_or(false);
        let radar_group = self.hud_radar_group != 0;
        if minimap {
            self.hud_radar_group = 2;
        }
        crate::hud_layout::viewport(*viewport, minimap || radar_group)
    }

    fn letterbox_strip(&self, vertices: u32, instances: u32, first: u32) -> bool {
        if vertices != 4 || instances != 1 || self.targets.len() != 1 {
            return false;
        }
        if !crate::hud_layout::ultrawide_letterbox() {
            return false;
        }
        let Some(&output) = leila_core::NATIVE_OUTPUT.get() else { return false };
        if !crate::hud_layout::pillarboxed(output) {
            return false;
        }
        let [viewport] = self.viewports.as_slice() else { return false };
        let rect = (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height);
        if rect != (0.0, 0.0, 3840.0, 2160.0) {
            return false;
        }
        let Some(p) = crate::pipeline::peek_host_pipeline(self.pipeline as This) else { return false };
        if !p.stages.iter().any(|s| s.shader.hash == "ca5fa787aecf4e22")
            || !p.stages.iter().any(|s| s.shader.hash == "1092022f53279ee7")
        {
            return false;
        }
        let Some(target) = crate::resource::host_copy_made(self.targets[0] as This) else { return false };
        let desc = unsafe { target.texture.GetDesc() };
        if (desc.Width, u64::from(desc.Height), desc.Format.0) != (3840, 2160, 28) {
            return false;
        }
        let corners = self.quad_corners(p, first);
        let strip = corners
            .as_deref()
            .is_some_and(|c| crate::hud_layout::letterbox_strip(self.topology, c));
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 6 {
            let inputs: Vec<(u32, u32, u32)> = p
                .inputs
                .iter()
                .filter(|e| !e.per_instance)
                .map(|e| (e.slot, e.offset, e.format))
                .collect();
            tracing::debug!(
                ?corners,
                ?inputs,
                first,
                topology = self.topology,
                left_out = strip,
                "interface letterbox strip on a wide output"
            );
        }
        strip
    }

    fn quad_corners(&self, p: &HostPipeline, first: u32) -> Option<Vec<(f32, f32)>> {
        let input = p.inputs.iter().filter(|e| !e.per_instance).min_by_key(|e| (e.slot, e.offset))?;
        if ![2, 6, 16].contains(&input.format) {
            return None;
        }
        let view = self.vertex.get(input.slot as usize)?;
        if view.address == 0 || view.stride == 0 {
            return None;
        }
        (0..4u64)
            .map(|i| {
                let at = (u64::from(first) + i) * u64::from(view.stride) + u64::from(input.offset);
                if at + 8 > u64::from(view.size) {
                    return None;
                }
                let mut bytes = [0u8; 8];
                if !crate::host::read_into((view.address + at) as *const u8, &mut bytes) {
                    return None;
                }
                Some((
                    f32::from_le_bytes(bytes[..4].try_into().ok()?),
                    f32::from_le_bytes(bytes[4..].try_into().ok()?),
                ))
            })
            .collect()
    }

    fn native_frontend_viewport(&self) -> Option<D3D12_VIEWPORT> {
        let &(width, height) = leila_core::NATIVE_OUTPUT.get()?;
        if self.depth != 0 {
            return None;
        }
        let [viewport] = self.viewports.as_slice() else {
            return None;
        };
        if (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, width as f32, height as f32) {
            return None;
        }
        let pipeline = self.cached_pipeline().or_else(|| crate::pipeline::host_pipeline(self.pipeline as This))?;
        if !pipeline.stages.iter().any(|stage| stage.shader.hash == "0602c2384acbb3b2")
            || !pipeline.stages.iter().any(|stage| stage.shader.hash == "a78d088fa55aa495")
        {
            return None;
        }
        let Root::Table(table) = self.roots_ref(false).first()? else {
            return None;
        };
        let View::Constant(address, 480) = crate::descriptor::view(table.checked_add(64)?)? else {
            return None;
        };
        let mut matrix = [0u8; 64];
        if !crate::host::read_into(address.checked_add(64)? as *const u8, &mut matrix) {
            return None;
        }
        #[rustfmt::skip]
        let legacy_projection: [f32; 16] = [
            2.0 / 3840.0, 0.0, 0.0, 0.0,
            0.0, -2.0 / 2160.0, 0.0, 0.0,
            0.0, 0.0, -1.0, 0.0,
            -1.0, 1.0, 0.0, 1.0,
        ];
        if !matrix.as_chunks::<4>().0.iter().zip(legacy_projection).all(|(word, expected)| f32::from_le_bytes(*word) == expected)
        {
            return None;
        }
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| tracing::info!("the frontend's legacy 4K projection drawn on the 1440p target"));
        Some(D3D12_VIEWPORT { Width: 3840.0, Height: 2160.0, ..*viewport })
    }

    fn rectangles(&mut self, list: &HostList, count: u32, first: u32) -> bool {
        let Some(p) = self.cached_pipeline().or_else(|| crate::pipeline::host_pipeline(self.pipeline as This)) else {
            return false;
        };
        let rects = u64::from(count / 3);
        for slot in 0..32 {
            let (start, end) = p.input_ranges[slot as usize];
            if start == end {
                continue;
            }
            let elements = SlotElements::collect_from(
                p.inputs[usize::from(start)..usize::from(end)]
                    .iter()
                    .map(|e| (e.offset, e.format)),
            );
            let v = self.vertex[slot as usize];
            let stride = u64::from(v.stride);
            let from = v.address + u64::from(first) * stride;
            let (Some(vertex_len), Some(scratch_len)) = (
                rects_scratch_len(rects, 3, stride),
                rects_scratch_len(rects, 6, stride),
            ) else {
                once!(slot, "rectangles: scratch size overflows, not drawn");
                return false;
            };
            if scratch_len > u64::from(u32::MAX) {
                once!(slot, "rectangles: scratch size exceeds u32, not drawn");
                return false;
            }
            if v.address == 0
                || stride == 0
                || !vertices_fit(first, count, stride, u64::from(v.size))
                || crate::shadow::find(from, vertex_len).is_none()
            {
                once!(slot, "rectangles: vertices outside their buffer, not drawn");
                return false;
            }
            if crate::regions::touches_owned(from as usize, vertex_len as usize) {
                crate::regions::refused(crate::regions::Refused::Rects, from as usize, vertex_len as usize);
                return false;
            }
            let Some((gpu, to)) = list.scratch(scratch_len) else {
                return false;
            };
            let address = from;
            let from = crate::pieces::readable(from, vertex_len, crate::pieces::Reader::Rects);
            if crate::pieces::holds(from, 1) {
                once!(slot, "rectangles: vertices at a piece's address with no piece, not drawn");
                return false;
            }
            let system_copy = from != address;
            let (from, to, stride) = (from as usize, to as usize, stride as usize);
            let n = rects as usize;
            list.defer_host_read(from as *const u8, n * 3 * stride, move || {
                let _mapped = crate::watch::title_memory_reading(from, n * 3 * stride);
                let dst = unsafe { std::slice::from_raw_parts_mut(to as *mut u8, n * 6 * stride) };
                let elements = elements.as_slice();
                if system_copy {
                    let len = n * 3 * stride;
                    if crate::perf_flags::draw_rects_fast() {
                        expand_rects_snapshot(from, len, dst, stride, elements);
                    } else {
                        let mut src = vec![0u8; len];
                        if crate::safecopy::copy_known(from as *const u8, src.as_mut_ptr(), len) {
                            crate::primitive::expand_rects(&src, dst, stride, elements.iter().copied());
                        } else {
                            dst.fill(0);
                            crate::pieces::rects_gone();
                        }
                    }
                    return;
                }
                let src = unsafe { std::slice::from_raw_parts(from as *const u8, n * 3 * stride) };
                crate::primitive::expand_rects(src, dst, stride, elements.iter().copied());
            });
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: scratch_len as u32,
                StrideInBytes: v.stride,
            };
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
            self.host_input.vertex_count = 0;
        }
        true
    }

    pub(crate) fn draw_indexed(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        if self.masked_out() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        list.flush_pending_barriers();
        list.note_work();
        list.note_gpu_work();
        let prepared = self.prepare(list, true);
        if prepared == Prepare::MaskedOut {
            return;
        }
        let ran = prepared == Prepare::Ready;
        if ran {
            if crate::hudless::wanted() {
                self.before_shown_target(list, false);
            }
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("indexed"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded = self.record_before(list, false, || {
                format!("indexed {indices}x{instances} from {first} base {base} instance {first_instance}")
            });
            let left_out = self.draw_left_out(list);
            let hud = self.hud_viewport();
            if let Some(viewport) = hud {
                self.set_hud_scissors(list, viewport);
                viewports(list, &[viewport]);
            }
            if !left_out {
                crate::drawstat::around(list, crate::pipeline::peek_host_pipeline(self.pipeline as This), true, self.depth != 0, list.queries().open(), || unsafe {
                    list.list
                        .DrawIndexedInstanced(indices, instances, first, base, first_instance)
                });
                list.note_work();
            }
            if hud.is_some() {
                scissors(list, &self.scissors);
                viewports(list, &self.viewports);
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            DRAWN.add(u64::from(!left_out));
        }
        self.queried(list, ran);
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            crate::pipeline::tell_dropped("draw", self.pipeline as This);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}

impl State {
    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> Prepare {
        if crate::pipeline::is_skipped(self.pipeline as This) {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return Prepare::Dropped;
        }
        if crate::pipeline::is_builder(self.pipeline as This) {
            return Prepare::Dropped;
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        if kind == DISPATCH
            && crate::flip::on(crate::flip::DROP_UAV_WAITS)
            && let Some(p) = crate::pipeline::peek_host_pipeline(self.pipeline as This)
        {
            list.flush_before_dispatch(p);
        } else {
            list.flush_pending_barriers();
        }
        list.note_work();
        list.note_gpu_work();
        const MESH: u32 = 10;
        if kind != DISPATCH && self.masked_out() {
            return Prepare::MaskedOut;
        }
        #[cfg(feature = "diagnostics")]
        let why = |what: &str| crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        #[cfg(not(feature = "diagnostics"))]
        let why = |_: &str| {};
        let Some(p) = self.resolved_pipeline() else {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return Prepare::Dropped;
        };
        if kind != DISPATCH && self.is_masked_out(p) {
            return Prepare::MaskedOut;
        }
        let made_rects = !p.rects
            && kind == DRAW
            && self.topology == RECTANGLES
            && !p.inputs.iter().any(|e| !e.per_instance);
        if made_rects {
            once!("rectangles: indirect ones without vertex inputs drawn as their first triangle");
        }
        let matches_kind = match kind {
            DRAW | INDEXED => {
                (self.topology != RECTANGLES || made_rects || p.rects) && !p.compute && !p.mesh
            }
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            why(&format!(
                "pipeline mismatch (compute {}, mesh {}, topology {})",
                p.compute, p.mesh, self.topology
            ));
            return Prepare::Dropped;
        }
        if p.no_rt_skip {
            crate::lightwaits::dropped(p.light);
            return Prepare::Ready;
        }
        if kind == DISPATCH {
            self.note_hair_tables(p);
            self.windows_waited = 0;
            crate::dispatch_log::note(p);
        } else {
            self.before_distant_windows(list, p);
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        let Some(args) = self.memo.find(arguments, len, Asker::Indirect) else {
            why("arguments outside title buffers");
            return Prepare::Dropped;
        };
        let counter = match count {
            Some(at) => match self.memo.find(at, 4, Asker::Indirect) {
                Some(s) => Some((s, at)),
                None => {
                    why("count outside title buffers");
                    return Prepare::Dropped;
                }
            },
            None => None,
        };
        if !matches!(kind, DRAW | INDEXED | DISPATCH | MESH) || !has_host_signature(kind, stride) {
            why("no host signature");
            return Prepare::Dropped;
        }
        let offset = args.offset(arguments);
        let based = if kind == DISPATCH && max == 1 && count.is_none() {
            group_base(p)
        } else {
            None
        };
        let exempt = based
            .and(p.stages.first())
            .and_then(|stage| crate::indirect::bounded(stage.shader.hash.as_str()));
        let parts = based
            .filter(|_| exempt.is_none() && has_host_signature(DISPATCH, crate::indirect::PART_BYTES as u32))
            .zip(p.stages.first().and_then(|stage| crate::indirect::parts_for(stage.shader.hash.as_str())));
        let (clamped, at) = {
            self.refreshes.refresh(list, &args, arguments, len, Ask::sized(Who::Indirect, len));
            if let Some((s, at)) = &counter {
                self.refreshes.refresh(list, s, *at, 4, Ask::sized(Who::Indirect, 4));
            }
            let guarded = (kind == DISPATCH && parts.is_none())
                .then(|| p.stages.first())
                .flatten()
                .is_some_and(|stage| crate::indirect::guarded(stage.shader.hash.as_str()))
                .then(|| {
                    crate::indirect::bound_guarded(
                        list,
                        (&args.buffer, offset),
                        stride,
                        max,
                        counter.as_ref().map(|(s, at)| (&s.buffer, s.offset(*at))),
                    )
                })
                .flatten();
            let unclamped = parts.is_none() && guarded.is_none();
            let (clamped, at) = if parts.is_some() {
                let Some((buf, at)) = crate::indirect::bound_split(list, (&args.buffer, offset)) else {
                    why("not bounded (no clamp, or arguments not 4-byte aligned)");
                    return Prepare::Dropped;
                };
                (Some(buf), at)
            } else if let Some((buf, at)) = guarded {
                (Some(buf), at)
            } else {
                (None, offset)
            };
            #[cfg(feature = "diagnostics")]
            note_based(exempt, parts.is_some().then_some(p));
            #[cfg(feature = "diagnostics")]
            let checked = exempt.is_some() && {
                let tag = p.stages.first().and_then(|s| u32::from_str_radix(s.shader.hash.get(..8)?, 16).ok());
                let bounded_ref = clamped.as_ref().unwrap_or(&args.buffer);
                crate::indirect::record_check(list, (bounded_ref, at), tag.unwrap_or(u32::MAX))
            };
            #[cfg(not(feature = "diagnostics"))]
            let checked = false;
            if !unclamped || checked {
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
            }
            (clamped, at)
        };
        let bounded = clamped.as_ref().unwrap_or(&args.buffer);
        let prepared = match kind {
            DRAW | INDEXED => self.prepare_with(list, p, kind == INDEXED, false),
            MESH => self.prepare_with(list, p, false, true),
            DISPATCH => {
                self.before_reflections(list, p);
                if self.bind(list, p, true) {
                    for stage in &p.stages {
                        crate::barriers::exposure_wait(list, &stage.shader.hash);
                    }
                    Prepare::Ready
                } else {
                    Prepare::Dropped
                }
            }
            _ => Prepare::Dropped,
        };
        match prepared {
            Prepare::Ready => {}
            Prepare::MaskedOut => return Prepare::MaskedOut,
            Prepare::Dropped => {
                why("prepare failed");
                return Prepare::Dropped;
            }
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
        });
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("indirect"));
        #[cfg(feature = "diagnostics")]
        self.draw_bytes(
            list,
            Some(crate::capture::ByteView {
                label: "indirect arguments".to_owned(),
                address: arguments,
                len,
                note: format!("kind {kind}, {max} record(s) of {stride} bytes, as the execution reads them"),
                host: if parts.is_some() {
                    Err("clamped into the scratch buffer in parts: not read".to_owned())
                } else {
                    Ok((bounded.clone(), at, format!("copy {} {}", args.id(), args.placement()), len))
                },
            }),
        );
        #[cfg(feature = "diagnostics")]
        let cells = if kind == DISPATCH { None } else { self.cells_before(list) };
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, kind == DISPATCH, || {
            format!("indirect kind {kind} max {max} stride {stride} at {arguments:#x}{}", if parts.is_some() { " in parts" } else { "" })
        });
        let raw_gate = if kind == DISPATCH && crate::rrraw::armed() {
            counter.as_ref().zip(p.raw_program()).and_then(|((counter, address), program)| {
                crate::rrraw::state::role_of(program)?;
                Some(if crate::rrraw::indirect::supported(program) {
                    crate::rrraw::indirect::prepare(list, &counter.buffer, counter.offset(*address))
                } else {
                    Err("the raw indirect program requires a known dispatch count")
                })
            })
        } else {
            None
        };
        crate::lightwaits::ran(p.light, None);
        let light_waits = p.no_rt_barrier || crate::lightwaits::waits(p.light);
        if light_waits {
            crate::lightwaits::order(list);
        }
        list.note_work();
        let left_out = if kind == DISPATCH { crate::ablate::dispatch(p) } else { self.draw_left_out(list) };
        if left_out {
        } else if let Some(((param, dword), split)) = parts {
            let _ = with_host_signature(DISPATCH, crate::indirect::PART_BYTES as u32, |signature| unsafe {
                for part in 0..split {
                    list.list.SetComputeRoot32BitConstant(param, part * crate::indirect::PART, dword);
                    let at = at + u64::from(part) * crate::indirect::PART_BYTES;
                    list.list.ExecuteIndirect(signature, 1, bounded, at, None, 0);
                }
                list.list.SetComputeRoot32BitConstant(param, 0, dword);
            });
            self.sent.forget(true, param);
        } else {
            let run = || {
                let _ = with_host_signature(kind, stride, |signature| unsafe {
                    list.list.ExecuteIndirect(
                        signature,
                        max,
                        bounded,
                        at,
                        match &raw_gate {
                            Some(Ok(gate)) => Some(gate.buffer()),
                            _ => counter.as_ref().map(|(s, _)| &s.buffer),
                        },
                        match &raw_gate {
                            Some(Ok(_)) => 0,
                            _ => counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
                        },
                    )
                });
            };
            if kind == DISPATCH {
                run();
            } else {
                crate::drawstat::around(list, Some(p), false, self.depth != 0, list.queries().open(), run);
            }
        }
        if crate::feed::clock_log_all() {
            if kind == DISPATCH {
                crate::gapcount::dispatched(list, p);
                self.count_bake(p, [0; 3]);
            } else {
                crate::gapcount::other_work(list);
            }
        }
        if light_waits {
            crate::lightwaits::order(list);
        }
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.cells_after(list, cells);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, kind == DISPATCH, Some(if parts.is_some() { None } else { Some((arguments, len)) }));
        if kind == DISPATCH {
            DISPATCHED.add(1);
            if crate::rrraw::armed() {
                match raw_gate {
                    Some(Ok(gate)) => gate.run(list, || self.raw_dispatched(list, p)),
                    Some(Err(why)) => {
                        if let Some((_, Some(frame))) = self.raw_binding.take().map(|b| *b) {
                            crate::rrraw::state::boot_refused(frame, why);
                        }
                    }
                    None if counter.is_none() => self.raw_dispatched(list, p),
                    None => {}
                }
            }
        } else {
            DRAWN.add(u64::from(!left_out));
        }
        Prepare::Ready
    }
}

fn groups_of(p: &HostPipeline, threads: [u32; 3]) -> [u32; 3] {
    let Some(stage) = p.stages.first() else { return threads };
    let Some(group) = stage.translated().threads.filter(|g| !g.contains(&0)) else {
        once!(
            pipeline = %p.name,
            "dispatch: counted in threads, of a program without a thread-group size; the counts are dispatched as \
             groups"
        );
        return threads;
    };
    std::array::from_fn(|d| threads[d].div_ceil(group[d]))
}

#[cfg(feature = "diagnostics")]
static BASED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
#[cfg(feature = "diagnostics")]
static SPLIT_BY: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);

#[cfg(feature = "diagnostics")]
fn note_based(exempt: Option<crate::indirect::Bound>, split: Option<&crate::pipeline::host::HostPipeline>) {
    if let Some(b) = exempt {
        BASED[b as usize].fetch_add(1, Ordering::Relaxed);
    }
    if let Some(p) = split {
        let hash = p.stages.first().map_or("?", |s| s.shader.hash.as_str());
        let mut by = SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner());
        let by = by.get_or_insert_with(Default::default);
        match by.get_mut(hash) {
            Some(n) => *n += 1,
            None => {
                by.insert(hash.to_owned(), 1);
            }
        }
    }
}

#[cfg(feature = "diagnostics")]
fn split_report(frames: f64) {
    let [cpu, writer, screen, unread] = [0, 1, 2, 3].map(|i| BASED[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by: Vec<(String, u64)> =
        SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default().into_iter().collect();
    by.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let split = by.iter().map(|(_, n)| *n).sum::<u64>() as f64 / frames;
    let most: Vec<String> = by.iter().take(16).map(|(h, n)| format!("{h} {:.1}", *n as f64 / frames)).collect();
    tracing::debug!(
        "  indirect dispatches of programs that take their first group's number, per frame: {:.1} executed as the \
         title made them ({cpu:.1} bounded by the CPU's caps, {writer:.1} by their writer's groups, {screen:.1} by \
         the screen's tiles, {unread:.1} with no bound read and nothing read that passes the limit); {split:.1} \
         executed in two parts through our clamp pass ({} programs), by program, most first: {}",
        cpu + writer + screen + unread,
        by.len(),
        most.join(", "),
    );
    let asked = &crate::indirect::EXEMPT_ASKED;
    let [over, largest, tag] = [0, 1, 2].map(|i| asked[i].swap(0, Ordering::Relaxed));
    tracing::debug!(
        "  indirect records executed as made that asked more than 65,535 groups in a dimension (must be 0; a \
         program that does belongs in indirect.rs OVER): {:.1} per frame; the most groups in x one asked: \
         {largest}; a program one of them was of: {}",
        over as f64 / frames,
        if over == 0 { "none".to_owned() } else { format!("{tag:08x}") },
    );
}

fn group_base(p: &crate::pipeline::host::HostPipeline) -> Option<(u32, u32)> {
    let stage = p.stages.first().filter(|_| p.compute)?;
    let (param, _) = stage.user_data?;
    let base = RootType::Other(leila_shader::emit::USER_GROUP_BASE);
    let word = stage.translated().host.user_data.iter().find(|u| u.root == base)?;
    Some((param, word.index))
}

type HostSignatures = Vec<((u32, u32), ID3D12CommandSignature)>;

thread_local! {
    static HOST_SIGNATURES: std::cell::RefCell<HostSignatures> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
thread_local! {
    static TEST_SIGNATURE_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn signature_mru() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_SIGNATURE_MRU").as_deref() == Ok("1"))
}

fn select_signature<T>(entries: &mut [((u32, u32), T)], key: (u32, u32)) -> bool {
    let Some(index) = entries.iter().position(|(k, _)| *k == key) else {
        return false;
    };
    if index != 0 {
        entries.swap(0, index);
    }
    true
}

fn has_host_signature(kind: u32, stride: u32) -> bool {
    let mru = signature_mru();
    let found = if mru {
        HOST_SIGNATURES.with_borrow_mut(|m| select_signature(m, (kind, stride)))
    } else {
        HOST_SIGNATURES.with_borrow(|m| m.iter().any(|(k, _)| *k == (kind, stride)))
    };
    if found {
        return true;
    }
    let Some(signature) = host_signature_made(kind, stride) else {
        return false;
    };
    HOST_SIGNATURES.with_borrow_mut(|m| {
        m.push(((kind, stride), signature));
        if mru {
            let last = m.len() - 1;
            m.swap(0, last);
        }
    });
    true
}

fn with_host_signature<R>(kind: u32, stride: u32, f: impl FnOnce(&ID3D12CommandSignature) -> R) -> Option<R> {
    let f = if signature_mru() {
        match HOST_SIGNATURES.with_borrow(|m| match m.first() {
            Some((key, sig)) if *key == (kind, stride) => Ok(f(sig)),
            _ => Err(f),
        }) {
            Ok(result) => return Some(result),
            Err(f) => f,
        }
    } else {
        f
    };
    if !has_host_signature(kind, stride) {
        return None;
    }
    HOST_SIGNATURES.with_borrow(|m| m.iter().find(|(k, _)| *k == (kind, stride)).map(|(_, s)| f(s)))
}

fn host_signature_made(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    #[cfg(test)]
    if TEST_SIGNATURE_FAILS.with(std::cell::Cell::get) {
        return None;
    }
    static MADE: std::sync::Mutex<Vec<((u32, u32), ID3D12CommandSignature)>> =
        std::sync::Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = made.iter().find(|(k, _)| *k == (kind, stride)) {
        return Some(s.clone());
    }
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, "host command signature: refused");
        return None;
    }
    let signature = signature?;
    #[cfg(feature = "diagnostics")]
    crate::passes::signature(&signature, kind);
    made.push(((kind, stride), signature.clone()));
    Some(signature)
}

fn half_twins(
    heap: &crate::descriptor::Heap,
    live: &crate::descriptor::stage::Live,
    table: u64,
    halves: &[u32],
) -> Vec<(u32, View, View)> {
    let mut twins = Vec::new();
    for &dword in halves {
        let k = dword / 8;
        let handle = table + u64::from(k) * 32;
        let view = if heap.index(handle).is_none() {
            None
        } else if let Some(r) = crate::descriptor::staged_record(handle)
            && let Some(taken) = crate::descriptor::stage::find(&r, live)
        {
            Some(taken.view().clone())
        } else {
            crate::descriptor::view(handle)
        };
        if let Some(twin) = crate::halves::looked(view.as_ref())
            && let Some(view) = view
            && !twins.iter().any(|w: &(u32, View, View)| w.0 == k)
        {
            twins.push((k, view, twin));
        }
    }
    twins
}

fn entry_kind(entry: u32) -> ResourceType {
    match entry >> crate::tablefill::CLASS_SHIFT & 3 {
        crate::tablefill::SRV => ResourceType::Srv,
        crate::tablefill::UAV => ResourceType::Uav,
        _ => ResourceType::Cbv,
    }
}

fn bytes_word(list: &HostList, host: &crate::descriptor::host::HostHeap, handle: u64) -> Option<u32> {
    let r = crate::descriptor::staged_record(handle)?;
    let (at, len) = crate::descriptor::stage::carried_bytes(&r)?;
    let units = host.heap_view(at, len)?;
    let copy = crate::heapfeed::copy_holding(at, u64::from(len))?;
    copy.refresh(list, at, u64::from(len), Ask::sized(Who::TableSrv, u64::from(len)));
    Some(leila_shader::emit::BYTES_IN_HEAP | units)
}

fn walked(entry: u32, found: &Entry) -> u32 {
    entry & !(3 << OWN_SHIFT | OWED | 3 << LASTS_SHIFT)
        | (found.own as u32) << OWN_SHIFT
        | if found.owed { OWED } else { 0 }
        | (found.lasts as u32) << LASTS_SHIFT
}

impl Built {
    #[inline]
    fn rebuild_entries(&mut self, mut resolve: impl FnMut(&mut Self, usize, u32) -> Option<u32>) -> Option<()> {
        debug_assert!(!self.made);
        let word_count = self.words.len();
        self.reset_owing();
        for i in 0..self.entries.len() {
            let entry = self.entries[i];
            let entry = resolve(self, i, entry)?;
            debug_assert_eq!(self.words.len(), word_count);
            self.set_entry(i, entry);
        }
        #[cfg(debug_assertions)]
        self.assert_owing_matches_rescan();
        Some(())
    }

    #[cfg(debug_assertions)]
    fn assert_owing_matches_rescan(&self) {
        let mut owing = vec![0; self.words.len().div_ceil(64)];
        let mut owed = 0;
        for &entry in &self.entries {
            if entry & OWED != 0 {
                let slot = (entry & crate::tablefill::INDEX) as usize;
                owing[slot / 64] |= 1 << (slot % 64);
                owed += 1;
            }
        }
        debug_assert_eq!(self.owed, owed);
        debug_assert_eq!(self.owing, owing);
    }

    fn reset_owing(&mut self) {
        self.owing.clear();
        self.owing.resize(self.words.len().div_ceil(64), 0);
        self.owed = 0;
    }

    fn note_owed(&mut self, e: u32) {
        if e & OWED != 0 {
            let k = (e & crate::tablefill::INDEX) as usize;
            self.owing[k / 64] |= 1 << (k % 64);
            self.owed += 1;
        }
    }

    fn set_entry(&mut self, i: usize, e: u32) {
        self.entries[i] = e;
        self.note_owed(e);
    }

    fn owe(&mut self) {
        self.reset_owing();
        for i in 0..self.entries.len() {
            self.note_owed(self.entries[i]);
        }
    }

    fn owes(&self, k: u32) -> bool {
        self.owing.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
    }
}

fn lasts_of(steady: Option<Steady>) -> Lasts {
    steady.map_or(Lasts::Counts, Steady::lasts)
}

fn depth_state(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> u32 {
    const ONE_PLANE: [i32; 2] = [55, 40];
    let Some(desc) = desc else {
        return DEPTH_WRITE;
    };
    let format = if desc.Format.0 == 0 {
        unsafe { texture.GetDesc() }.Format.0
    } else {
        desc.Format.0
    };
    let mut needed = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    if !ONE_PLANE.contains(&format) {
        needed |= D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;
    }
    if desc.Flags.0 & needed == needed {
        DEPTH_READ
    } else {
        DEPTH_WRITE
    }
}

fn readable(
    list: &HostList,
    kind: ResourceType,
    view: &View,
    staged: Option<&crate::descriptor::stage::Taken>,
) -> Option<Steady> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    #[cfg(feature = "diagnostics")]
    let _timed = drawstat::span(drawstat::READABLE, drawstat::READABLE_T);
    #[cfg(feature = "diagnostics")]
    crate::texevents::picked(view);
    #[cfg(feature = "diagnostics")]
    if let View::Shader(resource, _) = view
        && crate::descriptor::host::is_texture_view(view)
    {
        crate::texevents::drawn_object(*resource as crate::object::This);
    }
    #[cfg(feature = "diagnostics")]
    let mut found = drawstat::OTHER;
    const UNORDERED_ACCESS: u32 = 0x8;
    if crate::descriptor::stage::of_nothing(view) {
        #[cfg(feature = "diagnostics")]
        drawstat::add(found, 1);
        return Some(Steady::Any);
    }
    let mut steady = None;
    let kept = staged.and_then(crate::descriptor::stage::Taken::texture);
    #[cfg(feature = "diagnostics")]
    if let Some(kept) = kept {
        use crate::descriptor::host::texture_check;
        drawstat::add(drawstat::TEXTURE_KEPT, 1);
        texture_check::compare(view, kept);
    }
    let fresh_placed;
    let placed = match kept {
        Some(kept) => kept.placed.as_ref(),
        None => {
            fresh_placed = crate::descriptor::host::placed_texture(view);
            fresh_placed.as_ref()
        }
    };
    let view = placed.unwrap_or(view);
    let fresh;
    let copy = match staged.and_then(crate::descriptor::stage::Taken::answer) {
        Some((resolved, _stamp, _range)) => {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_STAGED, 1);
                let (shadow, address, len) = resolved;
                let now = crate::descriptor::host::buffer_copy(view);
                resolved_check::compare(
                    Asker::TableView.words(),
                    "the staged view",
                    address,
                    len,
                    _stamp,
                    Some(_range),
                    Some((shadow, address, len)),
                    now.as_ref().map(|(s, a, l)| (&**s, *a, *l)),
                );
            }
            resolved.0.used_again();
            Some(resolved)
        }
        None if kept.is_some() => None,
        None => {
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::buffer_range(view).is_some_and(|r| r.1 > 0) {
                drawstat::add(drawstat::FINDS + Asker::TableView as usize, 1);
            }
            fresh = crate::descriptor::host::buffer_copy(view);
            fresh.as_ref().map(|(copy, address, len)| (&**copy, *address, *len))
        }
    };
    if let Some((shadow, address, len)) = copy {
        let who = match kind {
            ResourceType::Srv => Who::TableSrv,
            ResourceType::Uav => Who::TableUav,
            ResourceType::Cbv => Who::TableCbv,
            _ => Who::TableOther,
        };
        let declared = kind == ResourceType::Uav && !shadow.writes_stay();
        if shadow.only_held() {
            let _first = shadow.owned_use(list, address, len, Ask::sized(who, len));
            steady = match (shadow.uploaded(), declared) {
                (_, true) => None,
                (true, false) => Some(Steady::Object),
                (false, false) => Some(Steady::Held { writes: shadow.writes_stay() }),
            };
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_OWNED;
                drawstat::add(if _first { drawstat::OWNED_FIRST } else { drawstat::OWNED_AGAIN }, 1);
                drawstat::add(drawstat::OWNED_OBJECT, u64::from(matches!(steady, Some(Steady::Object))));
            }
        } else {
            shadow.refresh(list, address, len, Ask::sized(who, len));
            if !declared {
                steady = Some(Steady::Read);
            }
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_REFRESH;
                drawstat::add(drawstat::REFRESHES, 1);
            }
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::UNORDERED_DECLARED, u64::from(declared));
        if kind == ResourceType::Uav {
            if STORES.get() || shadow.writes_stay() {
                shadow.gpu_writes(list, address, len);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOut, 1);
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOutBytes, len);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    if found == drawstat::OTHER && view.is_buffer() {
        found = drawstat::BUFFER_NONE;
    }
    let mut asked = None;
    match (view, kind) {
        (View::Shader(resource, _), ResourceType::Srv) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE;
            }
            let this = *resource as This;
            let side = match kept {
                Some(kept) => &kept.side,
                None => &*asked.insert(crate::descriptor::host::TextureSide::of(view, placed.is_some())),
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::TEXTURE_RESOLVED, u64::from(side.copy.is_some()));
            let alias = side.alias.map(|source| source as This);
            let aliased = alias.is_some_and(|source| crate::texture::alias(list, this, source));
            #[cfg(feature = "diagnostics")]
            if !aliased
                && let Some(copy) = &side.copy
                && copy.title_written()
            {
                crate::texture::used(this);
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = aliased;
            if let Some(copy) = &side.copy {
                let written_here = side.cast && CAST_USE.with_borrow_mut(|c| c.read(*resource));
                if !written_here {
                    const SHADER_READ: u32 = 0x40 | 0x80;
                    list.uses(this, copy, SHADER_READ);
                }
                const DEPTH_STENCIL: u32 = 0x2;
                if placed.is_none() && alias.is_none() && copy.flags() & DEPTH_STENCIL == 0 {
                    steady = Some(Steady::Texture);
                }
            }
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::read(*resource as usize, &d);
                if d.Flags.0 & 7 == 0 {
                    tracing::trace!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "texture read: a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE_UNORDERED;
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            let side = match kept {
                Some(kept) => &kept.side,
                None => &*asked.insert(crate::descriptor::host::TextureSide::of(view, placed.is_some())),
            };
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                drawstat::add(drawstat::TEXTURE_RESOLVED, 1);
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::written(*resource as usize, &d);
            }
            if let Some(copy) = &side.copy {
                list.uses(*resource as This, copy, UNORDERED_ACCESS);
                match &side.twin {
                    Some(twin) => list.holds_twin(twin),
                    None => CAST_USE.with_borrow_mut(|c| c.wrote(*resource)),
                }
            }
        }
        _ => {}
    }
    #[cfg(feature = "diagnostics")]
    drawstat::add(found, 1);
    steady
}

#[cfg(feature = "diagnostics")]
fn describe(view: Option<&View>) -> String {
    let texture = |r: This| {
        crate::resource::host_made(r).map(|t| {
            let d = unsafe { t.GetDesc() };
            format!("{}x{} f{} flags {:#x} of {r:?}", d.Width, d.Height, d.Format.0, d.Flags.0)
        })
    };
    match view {
        None => "no view".into(),
        Some(View::Shader(0, Some(d))) if d[1] == 11 => {
            format!("structure at {:#x}", u64::from(d[4]) | u64::from(d[5]) << 32)
        }
        Some(v @ View::Shader(r, _)) => texture(*r as This)
            .unwrap_or_else(|| format!("buffer {:?}", crate::descriptor::host::buffer_range(v))),
        Some(v @ View::Unordered(r, ..)) => match texture(*r as This) {
            Some(t) => format!("uav texture {t}"),
            None => format!(
                "uav resource {r:#x} buffer {:?}",
                crate::descriptor::host::buffer_range(v)
            ),
        },
        Some(View::Placed(u, r, d)) => format!(
            "placed uav={u} dim {} {}x{} f{} layout {:#x} at {:#x}",
            r[0],
            u64::from(r[4]) | u64::from(r[5]) << 32,
            r[6],
            r[8],
            r[11],
            u64::from(d[10]) | u64::from(d[11]) << 32
        ),
        Some(View::Constant(address, size))
            if *size >= 16 && crate::texture::committed(*address as *const u8, 16) =>
        {
            let mut bytes = [0u8; 16];
            crate::host::read_into(*address as *const u8, &mut bytes);
            let v: [f32; 4] = std::array::from_fn(|i| f32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap_or_default()));
            format!("Constant({address:#x}, {size}) {v:?}")
        }
        Some(v) => format!("{v:?}").chars().take(60).collect(),
    }
}

const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

struct CastUse {
    written: Vec<usize>,
    #[cfg(feature = "diagnostics")]
    read: Vec<usize>,
    #[cfg(feature = "diagnostics")]
    both: bool,
}

impl CastUse {
    fn clear(&mut self) {
        self.written.clear();
        #[cfg(feature = "diagnostics")]
        {
            self.read.clear();
            self.both = false;
        }
    }

    fn read(&mut self, texture: usize) -> bool {
        let written = self.written.contains(&texture);
        #[cfg(feature = "diagnostics")]
        {
            self.read.push(texture);
            self.both |= written;
        }
        written
    }

    fn wrote(&mut self, texture: usize) {
        self.written.push(texture);
        #[cfg(feature = "diagnostics")]
        if !self.read.is_empty() && self.read.contains(&texture) {
            self.both = true;
        }
    }
}

pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    crate::ablate::issue(move || unsafe { list.list.RSSetViewports(viewports) });
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    crate::ablate::issue(move || unsafe { list.list.RSSetScissorRects(rects) });
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    crate::ablate::issue(move || unsafe { list.list.OMSetBlendFactor(factor) });
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    crate::ablate::issue(move || unsafe { list.list.OMSetStencilRef(reference) });
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if crate::host::host().is_some_and(|h| h.depth_bounds()) {
        unsafe { list.list7.OMSetDepthBounds(min, max) };
    }
}

fn emit_topology(list: &HostList, topology: u32) {
    let host = match topology {
        RECTANGLES => 4,
        TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => {
            once!(topology, "topology: a console topology is drawn as a triangle list");
            4
        }
        t => t,
    };
    crate::ablate::issue(move || unsafe {
        list.list
            .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
    });
}

fn f32_array_eq<const N: usize>(a: &[f32; N], b: &[f32; N]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

fn viewports_eq(a: &[D3D12_VIEWPORT], b: &[D3D12_VIEWPORT]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.TopLeftX.to_bits() == y.TopLeftX.to_bits()
                && x.TopLeftY.to_bits() == y.TopLeftY.to_bits()
                && x.Width.to_bits() == y.Width.to_bits()
                && x.Height.to_bits() == y.Height.to_bits()
                && x.MinDepth.to_bits() == y.MinDepth.to_bits()
                && x.MaxDepth.to_bits() == y.MaxDepth.to_bits()
        })
}

fn rects_eq(a: &[RECT], b: &[RECT]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.left == y.left && x.top == y.top && x.right == y.right && x.bottom == y.bottom)
}

const DISTANT_WINDOWS: &str = "a09dcf112c9345a7";

fn draws_distant_windows(hash: &str) -> bool {
    hash.get(..16) == Some(DISTANT_WINDOWS)
}

#[inline]
fn window_fence() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_WINDOW_FENCE");
        if on {
            tracing::info!("distant windows: a wait ahead of their indirect draws (LEILA_WINDOW_FENCE=1)");
        }
        on
    });
    configured != crate::flip::on(crate::flip::WINDOW_FENCE)
}

#[test]
fn only_the_distant_windows_program_is_waited_for() {
    assert!(draws_distant_windows(DISTANT_WINDOWS) && draws_distant_windows("a09dcf112c9345a7-quad-mask"));
    for other in ["a09dcf112c9345a6", "a09dcf11", ""] {
        assert!(!draws_distant_windows(other), "{other}");
    }
}

#[cfg(test)]
mod fixed_state_tests {
    use super::*;

    #[test]
    fn f32_array_eq_is_bitwise_exact() {
        assert!(f32_array_eq(&[0.0, 1.0, -0.0, 2.5], &[0.0, 1.0, -0.0, 2.5]));
        assert!(!f32_array_eq(&[0.0, 1.0], &[-0.0, 1.0]));
        assert!(f32_array_eq(&[f32::NAN], &[f32::NAN]));
    }

    #[test]
    fn viewports_eq_checks_length_and_all_fields() {
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 3840.0,
            Height: 2160.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        assert!(viewports_eq(&[vp], &[vp]));
        assert!(!viewports_eq(&[vp], &[vp, vp]));
        let mut neg_zero = vp;
        neg_zero.TopLeftX = -0.0;
        assert!(!viewports_eq(&[vp], &[neg_zero]));
        let mut diff_depth = vp;
        diff_depth.MaxDepth = 0.5;
        assert!(!viewports_eq(&[vp], &[diff_depth]));
    }

    #[test]
    fn empty_viewport_and_scissor_updates_are_never_suppressed() {
        let mut state = State::default();
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 1920.0,
            Height: 1080.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let rect = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };

        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[]));

        assert!(state.cache_viewports(&[vp]));
        assert!(!state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(!state.cache_scissors(&[rect]));

        let mut neg_vp = vp;
        neg_vp.TopLeftX = -0.0;
        assert!(state.cache_viewports(&[neg_vp]));
        assert!(!state.cache_viewports(&[neg_vp]));

        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[]));
        assert!(state.cache_viewports(&[vp]));

        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[]));
        assert!(state.cache_scissors(&[rect]));
    }

    #[test]
    fn replay_keeps_explicit_empty_raster_state_until_list_reset() {
        let mut state = State::default();
        assert!(state.viewports_to_replay().is_none());
        assert!(state.scissors_to_replay().is_none());

        state.cache_viewports(&[D3D12_VIEWPORT::default()]);
        state.cache_scissors(&[RECT::default()]);
        assert_eq!(state.viewports_to_replay().unwrap().len(), 1);
        assert_eq!(state.scissors_to_replay().unwrap().len(), 1);

        state.cache_viewports(&[]);
        state.cache_scissors(&[]);
        assert!(matches!(state.viewports_to_replay(), Some([])));
        assert!(matches!(state.scissors_to_replay(), Some([])));

        state.clear();
        assert!(state.viewports_to_replay().is_none());
        assert!(state.scissors_to_replay().is_none());
    }

    #[test]
    fn pipeline_switch_and_clear_preserve_and_reset_cached_fixed_state() {
        let mut state = State::default();
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 2560.0,
            Height: 1440.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let rect = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let blend = [1.0, 0.5, 0.25, 1.0];

        assert!(state.cache_topology(4));
        assert!(state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(state.cache_blend_factor(Some(&blend)));
        assert!(state.cache_stencil_ref(0x7F));
        assert!(state.cache_depth_bounds(0.1, 0.9));

        state.set_pipeline(0xDEAD_BEEF as crate::object::This);
        assert!(!state.cache_topology(4));
        assert!(!state.cache_viewports(&[vp]));
        assert!(!state.cache_scissors(&[rect]));
        assert!(!state.cache_blend_factor(Some(&blend)));
        assert!(!state.cache_stencil_ref(0x7F));
        assert!(!state.cache_depth_bounds(0.1, 0.9));

        state.clear();
        assert!(state.cache_topology(4));
        assert!(state.cache_viewports(&[vp]));
        assert!(state.cache_scissors(&[rect]));
        assert!(state.cache_blend_factor(Some(&blend)));
        assert!(state.cache_stencil_ref(0x7F));
        assert!(state.cache_depth_bounds(0.1, 0.9));
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_fixed_state_cache_and_qi() {
        use std::hint::black_box;
        use std::time::Instant;

        const CALLS: usize = 12_000;
        let mut state = State::default();
        let vp_a = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 2560.0,
            Height: 1440.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let vp_b = D3D12_VIEWPORT { Width: 1280.0, Height: 720.0, ..vp_a };
        let rect_a = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let rect_b = RECT { left: 0, top: 0, right: 1280, bottom: 720 };

        let t0 = Instant::now();
        let mut emitted = 0usize;
        for i in 0..CALLS {
            let changed = i % 9 == 0;
            let vp = if changed && (i / 9) % 2 == 1 { vp_b } else { vp_a };
            let rect = if changed && (i / 9) % 2 == 1 { rect_b } else { rect_a };
            emitted += usize::from(state.cache_topology(if changed && (i / 9) % 2 == 1 { 3 } else { 4 }));
            emitted += usize::from(state.cache_viewports(black_box(&[vp])));
            emitted += usize::from(state.cache_scissors(black_box(&[rect])));
            emitted += usize::from(state.cache_stencil_ref(if changed && (i / 9) % 2 == 1 { 1 } else { 0 }));
            emitted += usize::from(state.cache_depth_bounds(0.0, if changed && (i / 9) % 2 == 1 { 0.5 } else { 1.0 }));
        }
        let us = t0.elapsed().as_secs_f64() * 1_000_000.0;
        println!(
            "fixed_state_cache ({} setter checks across 5 states = {} total): {us:.1} us ({:.2} ns/check), emitted={emitted}",
            CALLS,
            CALLS * 5,
            (us * 1000.0) / (CALLS * 5) as f64
        );
    }

    #[test]
    fn host_input_view_match_checks_prefix_and_fields() {
        let v = |loc, size, stride| D3D12_VERTEX_BUFFER_VIEW {
            BufferLocation: loc,
            SizeInBytes: size,
            StrideInBytes: stride,
        };
        let mut bound = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
        bound[0] = v(0x1000, 16, 4);
        bound[1] = v(0x2000, 32, 8);
        assert!(vertex_views_match(&bound, 2, &[v(0x1000, 16, 4), v(0x2000, 32, 8)]));
        assert!(!vertex_views_match(&bound, 1, &[v(0x1000, 16, 4), v(0x2000, 32, 8)]));
        assert!(!vertex_views_match(&bound, 0, &[v(0x1000, 16, 4)]));
        assert!(!vertex_views_match(&bound, 2, &[v(0x1000, 16, 8)]));
        assert!(!vertex_views_match(&bound, 2, &[v(0x1000, 20, 4)]));
        assert!(!vertex_views_match(&bound, 2, &[v(0x3000, 16, 4)]));

        let index = D3D12_INDEX_BUFFER_VIEW {
            BufferLocation: 0x4000,
            SizeInBytes: 128,
            Format: DXGI_FORMAT(57),
        };
        assert!(!index_view_match(None, index));
        assert!(index_view_match(Some(index), index));
        assert!(!index_view_match(
            Some(index),
            D3D12_INDEX_BUFFER_VIEW { SizeInBytes: 64, ..index }
        ));
        assert!(!index_view_match(
            Some(index),
            D3D12_INDEX_BUFFER_VIEW { Format: DXGI_FORMAT(42), ..index }
        ));
    }

    #[test]
    fn unchanged_vertex_and_index_views_keep_the_recording() {
        let key = ((7u64, 9u64), 11u64, 13u64, 15u32);
        let mut state = State::default();
        let vb = VertexView { address: 0x1000, size: 64, stride: 16 };
        state.set_vertex_buffers(0, &[vb]);
        state.input_vertex = Some(key);
        state.set_vertex_buffers(0, &[vb]);
        assert_eq!(state.input_vertex, Some(key), "the same vertex view keeps the recording");
        state.set_vertex_buffers(0, &[VertexView { size: 128, ..vb }]);
        assert_eq!(state.input_vertex, None, "a changed vertex view drops the recording");
        state.input_vertex = Some(key);
        state.set_vertex_buffers(0, &[VertexView::default()]);
        assert_eq!(state.input_vertex, None);

        let ib = IndexView { address: 0x2000, size: 96, format: 57 };
        state.set_index_buffer(Some(&ib));
        state.input_index = Some(key);
        state.set_index_buffer(Some(&ib));
        assert_eq!(state.input_index, Some(key), "the same index view keeps the recording");
        state.set_index_buffer(Some(&IndexView { format: 42, ..ib }));
        assert_eq!(state.input_index, None, "a changed index view drops the recording");
        state.input_index = Some(key);
        state.set_index_buffer(None);
        assert_eq!(state.input_index, None);

        let mut state = State::default();
        state.input_vertex = Some(key);
        state.clear_vertex_buffers(0, 4);
        assert_eq!(state.input_vertex, Some(key), "clearing default slots keeps the recording");
        state.set_vertex_buffers(3, &[vb]);
        state.clear_vertex_buffers(0, 4);
        assert_eq!(state.input_vertex, None, "clearing a set slot drops the recording");
    }

    #[test]
    fn a_refresh_cache_emptied_by_bits_answers_as_one_emptied_whole() {
        let mut seed = 7u64;
        let mut random = move |below: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % below
        };
        let (mut bits, mut whole) = (RefreshCache::default(), RefreshCache::default());
        for turn in 0..2000 {
            let key = (1 + random(3), 0);
            let ask = (0x1000 + 64 * random(9) as usize, 256 * random(9), 64 + random(2));
            if bits.key != key {
                bits.begin(key, random(8) != 0);
                whole.begin(key, false);
            }
            assert_eq!(bits.hit_or_record(key, ask.0, ask.1, ask.2), whole.hit_or_record(key, ask.0, ask.1, ask.2), "{turn}");
        }
    }

    #[test]
    #[ignore = "a bench"]
    fn bench_of_emptying() {
        for (name, bits) in [("whole", false), ("by bits", true)] {
            let mut all: Vec<Box<(RefreshCache, [u64; 512])>> = (0..6000).map(|_| Box::new((RefreshCache::default(), [0; 512]))).collect();
            let start = std::time::Instant::now();
            for turn in 0..10u64 {
                all.iter_mut().for_each(|c| c.0.begin((turn, 0), bits));
            }
            println!("{name}: {:.0} ns a cache of {} bytes", start.elapsed().as_nanos() as f64 / 60_000.0, size_of::<RefreshCache>());
        }
        println!("a draw state {} bytes, a root argument sent {}", size_of::<State>(), size_of::<Had>());
    }

    #[test]
    fn a_lists_own_tables_go_back_empty_at_its_close() {
        let mut state = State::default();
        assert!(state.swap_bound());
        state.borrowed_bound = true;
        state.root_views.made(1, 2, crate::root_srv::Raw::new(0x1000, 4096, 0, 256).unwrap());
        state.host_roots = [7, 0];
        assert_eq!(state.sent.update_constants(false, 0, &[1, 2]), 0..2);
        state.closed();
        assert!(!state.borrowed_bound && state.host_roots == [0; 2]);
        let mut next = State::default();
        assert!(next.swap_bound());
        next.bind_root_if_changed(false, 9, || ());
        assert_eq!(next.sent.update_constants(false, 0, &[1, 2]), 0..2);
        assert_eq!(ones(1 << 63 | 5).collect::<Vec<_>>(), [0, 2, 63]);
    }

    #[test]
    fn clearing_the_state_forgets_host_input_views() {
        let mut state = State::default();
        let v = D3D12_VERTEX_BUFFER_VIEW {
            BufferLocation: 0x1000,
            SizeInBytes: 16,
            StrideInBytes: 4,
        };
        let i = D3D12_INDEX_BUFFER_VIEW {
            BufferLocation: 0x2000,
            SizeInBytes: 32,
            Format: DXGI_FORMAT(57),
        };
        state.host_input.vertex[0] = v;
        state.host_input.vertex_count = 1;
        state.host_input.index = Some(i);
        state.clear();
        assert_eq!(state.host_input.vertex_count, 0);
        assert!(state.host_input.index.is_none());
    }

    #[test]
    fn refresh_cache_dedups_and_forgets_on_a_new_key() {
        let mut cache = RefreshCache::default();
        let (k1, k2) = ((1, 0), (1, 1));
        let (ptr, address, len) = (0x1234_5678usize, 0x7FFF_0000u64, 4096u64);
        assert!(!cache.hit_or_record(k1, ptr, address, len));
        assert!(cache.hit_or_record(k1, ptr, address, len));
        assert!(!cache.hit_or_record(k1, ptr + 64, address, len));
        assert!(!cache.hit_or_record(k1, ptr, address + 16, len));
        assert!(!cache.hit_or_record(k1, ptr, address, len | 1 << 63));
        assert!(cache.hit_or_record(k1, ptr, address, len | 1 << 63));
        assert!(!cache.hit_or_record(k2, ptr, address, len));
        assert!(cache.hit_or_record(k2, ptr, address, len));
        cache.clear();
        assert!(!cache.hit_or_record(k2, ptr, address, len));
    }

    #[test]
    fn slot_elements_keep_up_to_four_inline_and_spill_the_rest_in_order() {
        let empty = SlotElements::collect_from(std::iter::empty());
        assert!(empty.as_slice().is_empty());
        let one = SlotElements::collect_from([(0, 16)].into_iter());
        assert_eq!(one.as_slice(), &[(0, 16)]);
        assert!(one.more.is_empty());
        let four = SlotElements::collect_from([(0, 2), (4, 6), (8, 16), (12, 41)].into_iter());
        assert_eq!(four.as_slice(), &[(0, 2), (4, 6), (8, 16), (12, 41)]);
        assert!(four.more.is_empty());
        let five = SlotElements::collect_from((0..6u32).map(|i| (i * 4, 16 + i)));
        assert_eq!(five.as_slice(), &[(0, 16), (4, 17), (8, 18), (12, 19), (16, 20), (20, 21)]);
        assert!(!five.more.is_empty());
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn rect_snapshot_reuses_its_buffer_and_matches_direct_expansion() {
        let src: Vec<u8> = (0..48u8).map(|i| i.wrapping_mul(7)).collect();
        let elements = [(0u32, 16u32), (8, 16)];
        let mut got = vec![0u8; 96];
        expand_rects_snapshot(src.as_ptr() as usize, src.len(), &mut got, 16, &elements);
        let mut want = vec![0u8; 96];
        crate::primitive::expand_rects(&src, &mut want, 16, elements.iter().copied());
        assert_eq!(got, want);
        let first_cap = RECT_SNAPSHOT.with_borrow(|s| s.capacity());
        assert!(first_cap >= src.len());

        let src2: Vec<u8> = (0..48u8).map(|i| i.wrapping_mul(11)).collect();
        let mut got2 = vec![0u8; 96];
        expand_rects_snapshot(src2.as_ptr() as usize, src2.len(), &mut got2, 16, &[(0, 2)]);
        let mut want2 = vec![0u8; 96];
        crate::primitive::expand_rects(&src2, &mut want2, 16, [(0, 2)].into_iter());
        assert_eq!(got2, want2);
        assert_eq!(
            RECT_SNAPSHOT.with_borrow(|s| s.capacity()),
            first_cap,
            "the same snapshot buffer is reused across deferred reads"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_slot_mru_tracks_heap_chunk_and_list_lifetime() {
        let mut state = State::default();
        for (key, slot) in [((1, 2), 0), ((1, 3), 4), ((2, 3), 5)] {
            state.list_views.insert(key, slot);
            assert_eq!(state.scratch_slot(key, false), Some(slot));
            assert_eq!(state.last_list_view, None);
        }
        for key in [(1, 2), (1, 2), (1, 3), (2, 3), (2, 4)] {
            assert_eq!(state.scratch_slot(key, true), state.list_views.get(&key).copied());
        }
        state.tables_done();
        assert_eq!(state.scratch_slot((2, 3), true), None);
        state.list_views.insert((2, 3), 7);
        assert_eq!(state.scratch_slot((2, 3), true), Some(7));
        state.reset(std::ptr::null());
        assert_eq!(state.scratch_slot((2, 3), true), None);
    }

    #[test]
    fn signature_mru_distinguishes_kind_and_stride() {
        let mut entries = [((1, 16), 'a'), ((2, 16), 'b'), ((2, 32), 'c')];
        for (key, value) in [((2, 32), 'c'), ((2, 16), 'b'), ((2, 16), 'b'), ((1, 16), 'a')] {
            assert!(select_signature(&mut entries, key));
            assert_eq!(entries[0], (key, value));
        }
        let before = entries;
        assert!(!select_signature(&mut entries, (1, 32)));
        assert_eq!(entries, before);
    }

    #[test]
    fn with_host_signature_returns_none_when_made_fails() {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_SIGNATURE_FAILS.with(|v| v.set(false));
            }
        }
        TEST_SIGNATURE_FAILS.with(|v| v.set(true));
        let _reset = Reset;
        assert!(!has_host_signature(0, 16));
        assert!(with_host_signature(0, 16, |_| ()).is_none());
    }

    #[test]
    fn a_vertex_or_index_view_is_cut_to_its_host_copy() {
        for (size, left, expected) in [
            (64, 4096, 64),
            (64, 65, 64),
            (64, 64, 64),
            (64, 63, 63),
            (64, 1, 1),
            (64, 0, 0),
            (0, 4096, 0),
            (u32::MAX, u64::from(u32::MAX), u32::MAX),
            (u32::MAX, u64::from(u32::MAX) - 1, u32::MAX - 1),
            (u32::MAX, u64::from(u32::MAX) + 1, u32::MAX),
            (64, 1 << 40, 64),
            (64, u64::MAX, 64),
        ] {
            assert_eq!(
                backed_view_size(size, left),
                expected,
                "size {size}, left {left}"
            );
        }
    }

    #[test]
    fn an_index_view_with_no_bytes_behind_it_drops_the_draw() {
        assert_eq!(index_view_size(64, 4096), Some(64));
        assert_eq!(index_view_size(64, 10), Some(10));
        assert_eq!(index_view_size(64, 0), None);
        assert_eq!(index_view_size(0, 0), None);
        assert_eq!(index_view_size(u32::MAX, 0), None);
        assert_eq!(index_view_size(0, 4096), Some(0));
        assert_eq!(index_view_size(0, 1), Some(0));
    }

    #[test]
    fn an_unresolved_root_view_reads_zeros_and_a_resolved_one_does_not() {
        const ZEROS: u64 = 0xDEAD_0000;
        const RESOLVED: u64 = 0x1_2345_6700;
        assert_eq!(root_source(None, || Some(ZEROS)), Some(ZEROS));
        assert_eq!(root_source(Some(RESOLVED), || Some(ZEROS)), Some(RESOLVED));
        assert_eq!(root_source(None, || None), None);
        assert_eq!(
            root_source(Some(RESOLVED), || unreachable!(
                "a resolved view needs no zeros"
            )),
            Some(RESOLVED)
        );
    }

    #[test]
    fn rects_scratch_len_keeps_valid_products() {
        for &(rects, stride) in &[
            (0u64, 16u64),
            (1, 16),
            (1, u64::MAX / 6),
            (1_431_655_765, 16),
            (u64::from(u32::MAX) / 3, 2),
            (1_000_000, 1024),
        ] {
            let vertex = rects.checked_mul(3).unwrap().checked_mul(stride).unwrap();
            let scratch = rects.checked_mul(6).unwrap().checked_mul(stride).unwrap();
            assert_eq!(rects_scratch_len(rects, 3, stride), Some(vertex));
            assert_eq!(rects_scratch_len(rects, 6, stride), Some(scratch));
        }
    }

    #[test]
    fn rects_scratch_len_refuses_overflow() {
        let rects = u64::from(u32::MAX) / 3;
        let stride = u64::from(u32::MAX);
        assert_eq!(
            rects.checked_mul(6).and_then(|v| v.checked_mul(stride)),
            None,
            "the pre-fix unchecked product must overflow"
        );
        assert_eq!(rects.wrapping_mul(6).wrapping_mul(stride), 18446744056529682434);
        assert_eq!(rects_scratch_len(rects, 6, stride), None);
        assert_eq!(
            rects_scratch_len(rects, 3, stride),
            Some(rects.wrapping_mul(3).wrapping_mul(stride))
        );
    }

    #[test]
    fn rects_scratch_len_refuses_u32_narrowing() {
        let rects = 699_050u64;
        let stride = 2_048u64;
        let vertex = rects_scratch_len(rects, 3, stride).unwrap();
        let scratch = rects_scratch_len(rects, 6, stride).unwrap();
        assert!(vertex <= u64::from(u32::MAX));
        assert_eq!(vertex, 4_294_963_200);
        assert!(scratch > u64::from(u32::MAX));
        assert_eq!(scratch, 8_589_926_400);
        assert_ne!(u64::from(scratch as u32), scratch, "the truncation is lossy");
        assert!(scratch > u64::from(u32::MAX));
    }

    #[test]
    fn rectangles_vertices_fit_refuses_wrapping_range() {
        let (first, count, stride, size) = (0xFFFF_FFF0u32, 0x20u32, 4u64, 4096u64);
        assert_eq!(
            u64::from(first.wrapping_add(count)) * stride,
            64,
            "the pre-fix wrapped product must fit the buffer"
        );
        assert!(
            !vertices_fit(first, count, stride, size),
            "a range that wraps in u32 must be refused, not drawn"
        );
        assert!(vertices_fit(100, 300, 16, 6400));
    }

    #[test]
    fn rebuilding_records_pending_work_by_slot_and_counts_each_entry() {
        let mut built = Built { words: vec![0; 131], entries: vec![130, 64, 1, 1], ..Default::default() };
        let mut walked_slots = Vec::new();
        built
            .rebuild_entries(|_, i, entry| {
                if matches!(i, 0 | 2) {
                    return Some(entry | OWED);
                }
                walked_slots.push(entry);
                Some(walked(entry, &Entry { word: 0, owed: i == 3, lasts: Lasts::List, own: Own::None }))
            })
            .unwrap();
        assert_eq!(walked_slots, [64, 1]);
        let list = (Lasts::List as u32) << LASTS_SHIFT;
        assert_eq!(built.entries, [130 | OWED, 64 | list, 1 | OWED, 1 | list | OWED]);
        assert_eq!(built.owed, 3);
        assert_eq!(built.owing, [2, 0, 4]);

        assert!(built.rebuild_entries(|_, i, entry| (i == 0).then_some(entry | OWED)).is_none());
        assert!(!built.made);
        built.rebuild_entries(|_, _, entry| Some(entry & crate::tablefill::INDEX)).unwrap();
        assert_eq!(built.owed, 0);
        assert_eq!(built.owing, [0, 0, 0]);
        built.words.truncate(2);
        built.entries.clear();
        built.entries.push(1);
        built.rebuild_entries(|_, _, entry| Some(entry)).unwrap();
        assert_eq!(built.owed, 0);
        assert_eq!(built.owing, [0]);
    }

    #[test]
    fn forgetting_a_heap_drops_only_that_heaps_picks() {
        let (gone, kept) = (usize::MAX - 1, usize::MAX - 2);
        {
            let mut guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
            let picks = guard.get_or_insert_with(Default::default);
            picks.insert(gone, Picks::default());
            picks.insert(kept, Picks::default());
        }

        forget_heap_at(gone);

        let guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = guard.as_ref().expect("the cache is made");
        assert!(!picks.contains_key(&gone), "the destroyed heap's picks must go");
        assert!(picks.contains_key(&kept), "another heap's picks must stay");
        drop(guard);
        forget_heap_at(kept);
    }
}

fn map_hud_scissors_into(
    output: &mut Vec<RECT>,
    source: &[RECT],
    viewport: D3D12_VIEWPORT,
) {
    output.clear();
    output.extend(source.iter().map(|r| RECT {
        left: (viewport.TopLeftX + r.left as f32 * viewport.Width / 3840.0).floor() as i32,
        right: (viewport.TopLeftX + r.right as f32 * viewport.Width / 3840.0).ceil() as i32,
        top: (viewport.TopLeftY + r.top as f32 * viewport.Height / 2160.0).floor() as i32,
        bottom: (viewport.TopLeftY + r.bottom as f32 * viewport.Height / 2160.0).ceil() as i32,
    }));
}

#[cfg(test)]
mod hud_scissors_reuse_tests {
    use super::{map_hud_scissors_into, RECT};
    use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

    #[test]
    fn reuses_capacity_and_clears_previous_scissors() {
        let source = [RECT { left: 10, top: 20, right: 30, bottom: 40 }];
        let viewport = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 1920.0,
            Height: 1080.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let mut output = Vec::new();

        map_hud_scissors_into(&mut output, &source, viewport);
        let capacity = output.capacity();
        assert_eq!(output.len(), 1);
        assert_eq!(
            (output[0].left, output[0].top, output[0].right, output[0].bottom),
            (5, 10, 15, 20)
        );

        map_hud_scissors_into(&mut output, &source, viewport);
        assert_eq!(output.capacity(), capacity);
        map_hud_scissors_into(&mut output, &[], viewport);
        assert!(output.is_empty());
        assert_eq!(output.capacity(), capacity);
    }
}

#[cfg(test)]
mod picks_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{Built, Picked, Picks, admit_heap_pass_frame};

    fn snap_sorted(picks: &mut Picks<u32>) -> Vec<(u32, u64, u64)> {
        let mut out: Vec<(u32, u64, u64)> =
            picks.published_spans().iter().map(|(s, from, to)| (**s, *from, *to)).collect();
        out.sort_unstable();
        out
    }

    fn expected_from_slots(picks: &Picks<u32>) -> Vec<(u32, u64, u64)> {
        let mut by_id: std::collections::BTreeMap<u32, (u64, u64)> = Default::default();
        for picked in picks.slots.values() {
            if let Some((shadow, from, to)) = &picked.copy {
                by_id
                    .entry(**shadow)
                    .and_modify(|(min_f, max_t)| {
                        *min_f = (*min_f).min(*from);
                        *max_t = (*max_t).max(*to);
                    })
                    .or_insert((*from, *to));
            }
        }
        by_id.into_iter().map(|(id, (f, t))| (id, f, t)).collect()
    }

    #[test]
    fn invalidating_spans_releases_the_cache_reference_but_preserves_active_readers() {
        let mut picks = Picks::<u32>::default();
        let copy = Arc::new(1);
        let weak = Arc::downgrade(&copy);
        picks.update(0, Some(Picked { copy: Some((copy, 10, 20)), watch: (10, 20), entry: None }));

        let reader = picks.published_spans();
        picks.update(0, None);
        assert_eq!(*reader[0].0, 1);
        drop(reader);
        assert_eq!(weak.strong_count(), 0, "the invalidated cache still owns the removed copy");
    }

    #[test]
    fn picks_cached_spans_skip_rebuild_on_unchanged_and_interior_updates() {
        let mut picks = Picks::<u32>::default();
        let a = Arc::new(1u32);
        let b = Arc::new(2u32);

        picks.update(0, Some(Picked { copy: Some((a.clone(), 100, 500)), watch: (100, 500), entry: Some(10) }));
        picks.update(1, Some(Picked { copy: Some((a.clone(), 200, 400)), watch: (200, 400), entry: Some(11) }));
        picks.update(2, Some(Picked { copy: Some((b.clone(), 0, 64)), watch: (0, 64), entry: None }));

        let first = picks.published_spans();
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 100, 500), (2, 0, 64)]);

        picks.update(0, Some(Picked { copy: Some((a.clone(), 100, 500)), watch: (100, 500), entry: Some(10) }));
        picks.update(99, None);
        let second = picks.published_spans();
        assert!(Arc::ptr_eq(&first, &second));

        picks.update(1, Some(Picked { copy: Some((a.clone(), 250, 350)), watch: (250, 350), entry: Some(11) }));
        let third = picks.published_spans();
        assert!(Arc::ptr_eq(&first, &third));
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));

        picks.update(1, Some(Picked { copy: Some((a.clone(), 50, 600)), watch: (50, 600), entry: Some(11) }));
        let fourth = picks.published_spans();
        assert!(!Arc::ptr_eq(&first, &fourth));
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 50, 600), (2, 0, 64)]);

        picks.update(1, None);
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 100, 500), (2, 0, 64)]);

        picks.update(2, None);
        assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        assert_eq!(snap_sorted(&mut picks), vec![(1, 100, 500)]);
        assert_eq!(picks.views, 1);

        picks.update(0, None);
        assert_eq!(snap_sorted(&mut picks), Vec::<(u32, u64, u64)>::new());
        assert_eq!(picks.views, 0);
        assert!(picks.by_entry.is_empty());
        assert!(picks.by_watch.is_empty());
    }

    #[test]
    fn picks_cached_spans_match_recomputation_across_churn() {
        let mut picks = Picks::<u32>::default();
        let copies: Vec<Arc<u32>> = (0..8u32).map(Arc::new).collect();
        let mut state: u64 = 0x1234_5678_9abc_def0;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            state >> 32
        };

        for _ in 0..2_000 {
            let slot = (next() % 64) as u32;
            let op = next() % 5;
            let now = if op == 0 {
                None
            } else if op == 1 {
                Some(Picked { copy: None, watch: (0x1000, 0x2000), entry: Some(slot % 16) })
            } else {
                let c = &copies[(next() % copies.len() as u64) as usize];
                let from = (next() % 16) * 64;
                let len = ((next() % 16) + 1) * 64;
                Some(Picked {
                    copy: Some((c.clone(), from, from + len)),
                    watch: (from, from + len),
                    entry: (next() % 2 == 0).then_some(slot % 16),
                })
            };
            picks.update(slot, now);
            assert_eq!(snap_sorted(&mut picks), expected_from_slots(&picks));
        }
    }

    #[test]
    fn heap_pass_frame_gate_rejects_out_of_order_and_duplicate_frames() {
        let gate = AtomicU64::new(0);
        let frames = [0u64, 0, 11, 10, 11, 12];
        let admitted: Vec<bool> = frames.iter().map(|&f| admit_heap_pass_frame(&gate, f)).collect();
        assert_eq!(admitted, vec![true, false, true, false, false, true]);
        assert_eq!(gate.load(Ordering::Relaxed), 13);

        assert!(admit_heap_pass_frame(&gate, u64::MAX - 2));
        assert_eq!(gate.load(Ordering::Acquire), u64::MAX - 1);
        assert!(admit_heap_pass_frame(&gate, u64::MAX - 1));
        assert_eq!(gate.load(Ordering::Acquire), u64::MAX);
        assert!(!admit_heap_pass_frame(&gate, u64::MAX));
        assert!(!admit_heap_pass_frame(&gate, 0));
    }

    #[test]
    fn heap_pass_fast_path_and_gate_agree_at_saturation() {
        let gate = AtomicU64::new(0);
        let fast_path = |frame: u64| gate.load(Ordering::Acquire) >= frame.saturating_add(1);

        assert!(!fast_path(u64::MAX - 2));
        assert!(admit_heap_pass_frame(&gate, u64::MAX - 2));
        assert!(fast_path(u64::MAX - 2));

        assert!(!fast_path(u64::MAX - 1));
        assert!(!fast_path(u64::MAX));
        assert!(admit_heap_pass_frame(&gate, u64::MAX));
        assert!(!admit_heap_pass_frame(&gate, u64::MAX - 1));

        assert!(fast_path(u64::MAX - 2));
        assert!(fast_path(u64::MAX - 1));
        assert!(fast_path(u64::MAX));
    }

    #[test]
    fn only_transient_tables_retain_snapshots() {
        let mut built = Built::default();
        built.entries.resize(128, 0);
        built.prepare_snapshots(0);
        assert_eq!(built.records.capacity(), 0);
        built.prepare_snapshots(1);
        assert_eq!(built.records.len(), 128);
        built.records[0] = Some([42; 4]);
        built.prepare_snapshots(0);
        assert!(built.records.is_empty());
        built.prepare_snapshots(1);
        assert_eq!(built.records[0], None);
    }

    #[test]
    fn picked_same_and_unheard_check_slot_fields() {
        let a1 = Arc::new(1u32);
        let a2 = Arc::new(1u32);
        let base = Picked { copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x2000), entry: Some(7) };
        let identical = Picked { copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x2000), entry: Some(7) };
        let diff_entry = Picked { copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x2000), entry: Some(8) };
        let diff_watch = Picked { copy: Some((a1.clone(), 100, 200)), watch: (0x1000, 0x3000), entry: Some(7) };
        let diff_arc = Picked { copy: Some((a2, 100, 200)), watch: (0x1000, 0x2000), entry: Some(7) };
        let diff_range = Picked { copy: Some((a1.clone(), 100, 256)), watch: (0x1000, 0x2000), entry: Some(7) };
        let no_copy = Picked { copy: None, watch: (0x1000, 0x2000), entry: Some(7) };

        assert!(base.same(&identical));
        assert!(!base.same(&diff_entry));
        assert!(!base.same(&diff_watch));
        assert!(!base.same(&diff_arc));
        assert!(!base.same(&diff_range));
        assert!(!base.same(&no_copy));

        let mut picks = Picks::<u32>::default();
        picks.update(3, Some(base));

        #[cfg(feature = "diagnostics")]
        {
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&identical)), None);
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&diff_arc)), Some(3));
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&diff_range)), Some(4));
            assert_eq!(Picks::unheard(picks.slots.get(&3), true, Some(&no_copy)), Some(1));
            assert_eq!(Picks::unheard(picks.slots.get(&3), false, None), Some(0));
            assert_eq!(Picks::unheard(None, true, Some(&identical)), Some(2));
        }

        let snap = picks.published_spans();
        picks.update(3, Some(identical));
        assert!(Arc::ptr_eq(&snap, &picks.published_spans()));
        picks.update(3, Some(diff_entry));
        assert!(!picks.by_entry.contains(&(7, 3)));
        assert!(picks.by_entry.contains(&(8, 3)));
        let snap = picks.published_spans();
        picks.update(3, Some(diff_range));
        assert!(!Arc::ptr_eq(&snap, &picks.published_spans()));
    }

    #[ignore = "microbenchmark"]
    #[test]
    fn bench_published_spans_vs_rebuild() {
        const SLOTS: u32 = 80_000;
        const COPIES: usize = 6_400;
        const PASSES: usize = 100;
        const UNCHANGED_UPDATES: usize = 1_000;

        let copies: Vec<Arc<u32>> = (0..COPIES as u32).map(Arc::new).collect();
        let mut picks = Picks::<u32>::default();
        for slot in 0..SLOTS {
            let copy_idx = (slot as usize) % COPIES;
            let slot_in_copy = u64::from(slot / COPIES as u32);
            let from = slot_in_copy * 256;
            let to = from + 1024;
            let watch_base = (copy_idx as u64) * 0x1_0000;
            picks.update(
                slot,
                Some(Picked {
                    copy: Some((copies[copy_idx].clone(), from, to)),
                    watch: (watch_base, watch_base + 0x1_0000),
                    entry: Some(slot),
                }),
            );
        }
        let _ = picks.published_spans();

        let start_naive = std::time::Instant::now();
        for _ in 0..PASSES {
            let rebuilt: Vec<(Arc<u32>, u64, u64)> = picks
                .spans
                .values()
                .filter_map(|span| Some((span.shadow.clone(), *span.from.keys().next()?, *span.to.keys().next_back()?)))
                .collect();
            std::hint::black_box(&rebuilt);
        }
        let naive_spans_us = start_naive.elapsed().as_secs_f64() * 1e6 / PASSES as f64;

        let start_cached = std::time::Instant::now();
        for _ in 0..PASSES {
            let cached = picks.published_spans();
            std::hint::black_box(&cached);
        }
        let cached_spans_us = start_cached.elapsed().as_secs_f64() * 1e6 / PASSES as f64;

        let start_take_put = std::time::Instant::now();
        for _ in 0..PASSES {
            for slot in 0..UNCHANGED_UPDATES as u32 {
                let copy_idx = (slot as usize) % COPIES;
                let slot_in_copy = u64::from(slot / COPIES as u32);
                let from = slot_in_copy * 256;
                let to = from + 1024;
                let watch_base = (copy_idx as u64) * 0x1_0000;
                let took = picks.take(slot);
                std::hint::black_box(&took);
                picks.put(
                    slot,
                    Picked {
                        copy: Some((copies[copy_idx].clone(), from, to)),
                        watch: (watch_base, watch_base + 0x1_0000),
                        entry: Some(slot),
                    },
                );
            }
        }
        let take_put_us = start_take_put.elapsed().as_secs_f64() * 1e6 / PASSES as f64;

        let before_snap = picks.published_spans();
        let start_update_noop = std::time::Instant::now();
        for _ in 0..PASSES {
            for slot in 0..UNCHANGED_UPDATES as u32 {
                let copy_idx = (slot as usize) % COPIES;
                let slot_in_copy = u64::from(slot / COPIES as u32);
                let from = slot_in_copy * 256;
                let to = from + 1024;
                let watch_base = (copy_idx as u64) * 0x1_0000;
                picks.update(
                    slot,
                    Some(Picked {
                        copy: Some((copies[copy_idx].clone(), from, to)),
                        watch: (watch_base, watch_base + 0x1_0000),
                        entry: Some(slot),
                    }),
                );
            }
        }
        let update_noop_us = start_update_noop.elapsed().as_secs_f64() * 1e6 / PASSES as f64;
        assert!(Arc::ptr_eq(&before_snap, &picks.published_spans()));

        println!(
            "bench_published_spans_vs_rebuild (80k slots, 6.4k copies, {PASSES} passes): naive_spans={naive_spans_us:.2} us/pass, cached_spans={cached_spans_us:.2} us/pass, take_put_1k={take_put_us:.2} us/pass, update_noop_1k={update_noop_us:.2} us/pass"
        );
    }

    #[test]
    fn cached_pipeline_is_cleared_by_pipeline_change_reset_and_clear() {
        use super::State;
        use crate::object::This;
        let mut state = Box::<State>::default();
        state.set_pipeline(0x1234 as This);
        state.cached_pipeline = Some((0x1234, 0x1000));
        assert_eq!(state.cached_pipeline_id(), Some(0x1000));
        state.set_pipeline(0x1234 as This);
        assert!(state.cached_pipeline_id().is_none());
        state.set_pipeline(0x1234 as This);
        state.cached_pipeline = Some((0x1234, 0x1000));
        state.reset(0x1234 as This);
        assert!(state.cached_pipeline_id().is_none());
        state.set_pipeline(0x1234 as This);
        state.cached_pipeline = Some((0x1234, 0x1000));
        state.clear();
        assert!(state.cached_pipeline_id().is_none());
    }
}

#[cfg(test)]
mod worked_tests {
    use super::*;

    #[test]
    fn a_threads_lists_work_in_one_set_and_leave_it_empty() {
        let mut first = State::default();
        let mut second = State::default();
        first.table_slots[0] = Vec::with_capacity(3);
        let own = first.table_slots[0].as_ptr();
        for state in [&mut first, &mut second] {
            assert!(state.swap_worked());
            state.borrowed = true;
            state.set_table_noted(false, 2, 0x1000, Some(1));
            state.seen.named.set(700);
            state.seen.live = 9;
            state.persistent.insert(4, Box::default());
            state.kept_ptrs.insert(5);
        }
        assert_eq!(second.table_slots[0].as_ptr(), own);
        second.closed();
        first.closed();
        for state in [&first, &second] {
            assert!(!state.borrowed && !state.seen.named.test(700) && state.seen.live == 0);
            assert!(state.table_slots.iter().flatten().all(|s| !s.used && s.table == 0));
            assert!(state.persistent.is_empty() && state.kept_ptrs.is_empty());
        }
        let slots = first.table_slots[0].as_ptr();
        first.set_table_noted(false, 1, 0x2000, Some(1));
        first.closed();
        assert_eq!(first.table_slots[0].as_ptr(), slots);
        assert_eq!(first.table_slots[0][1].table, 0x2000);
        WORKED.with(|w| {
            let w = w.borrow();
            assert!(w.persistent.is_empty() && w.table_slots.iter().flatten().all(|s| !s.used));
        });
    }

    #[test]
    fn an_emptied_cache_answers_nothing_to_the_next_list() {
        let mut state = State::default();
        let now = Counts::default();
        let entry = Entry { word: 3, owed: false, lasts: Lasts::List, own: Own::None };
        state.entry_cache.sync(1, 2, 3, 4);
        state.entry_cache.insert([1; 4], 0, &entry, false, now);
        assert!(state.entry_cache.lookup([1; 4], 0, now, true).is_some());
        assert!(state.worked_in().is_some_and(|(_, bytes)| bytes == 36 << 10));
        state.borrowed = true;
        state.closed();
        assert!(state.swap_worked());
        assert!(state.entry_cache.lookup([1; 4], 0, now, true).is_none());
        state.entry_cache.sync(1, 2, 3, 4);
        assert!(state.entry_cache.lookup([1; 4], 0, now, true).is_none());
    }
}

#[cfg(test)]
mod told_tests {
    use super::*;

    #[test]
    fn a_way_keeps_its_list_and_an_empty_takes_them_all() {
        let mut state = State::default();
        state.set_table_told(false, 1, 0x1000, 7, 0, 0);
        let at = &mut state.table_slots[0][1];
        at.built.made = true;
        at.built.words = vec![5];
        at.built.built_of_fill();
        state.set_table_told(false, 1, 0x2000, 8, 2, 0);
        let at = &state.table_slots[0][1];
        assert!(at.built.words.is_empty() && !at.built.prior && at.way == 2);
        assert_eq!(at.described, Described::Transient(8));
        state.set_table_told(false, 1, 0x3000, 7, 0, 0b11);
        let at = &mut state.table_slots[0][1];
        assert_eq!((at.way, &at.built.words[..], at.built.prior, at.built.same), (0, &[5][..], true, Some(0b11)));
        at.built.made = true;
        state.clear();
        let at = &state.table_slots[0][1];
        assert!(!at.built.made && !at.built.told && at.others.iter().flatten().all(|b| !b.made && b.words.is_empty()));
    }

    #[test]
    fn a_table_not_told_in_between_leaves_nothing_to_go_by() {
        let mut built = Built::default();
        let done = |b: &mut Built| {
            b.made = true;
            b.built_of_fill();
        };
        built.filled(Some(0));
        done(&mut built);
        built.filled(Some(6));
        assert_eq!((built.prior, built.same), (true, Some(6)));
        built.filled(Some(6));
        assert!(!built.prior);
        done(&mut built);
        built.filled(None);
        assert_eq!((built.prior, built.same), (false, None));
        done(&mut built);
        assert!(!built.told);
        built.filled(None);
        assert!(built.prior, "as without the switch");
        done(&mut built);
        built.filled(Some(!0));
        assert_eq!(built.same, Some(0));
        done(&mut built);
        assert_eq!((built.prior, built.same), (true, Some(0)));
    }

    #[test]
    fn what_is_told_is_what_the_records_say() {
        let layouts: Vec<[u32; 14]> = (1..=6u32)
            .map(|n| {
                let mut l = [0; 14];
                l[2] = n | n << 24;
                for k in 0..n {
                    l[6 + k as usize] = k << 16;
                }
                l
            })
            .collect();
        let mut state = State::default();
        let mut mark = 0;
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let (mut kept, mut turned) = (0, 0);
        for _ in 0..20_000 {
            let slot = next(2) as u32;
            let l = &layouts[next(6) as usize];
            let n = l[2] as usize & 0xff;
            let table: Vec<[u64; 4]> = (0..n).map(|_| [next(3), 0, 0, next(2)]).collect();
            let (handle, layout) = (table.as_ptr() as u64, l.as_ptr() as u64);
            if next(500) == 0 {
                state.clear();
                mark = 0;
            }
            if next(20) == 0 {
                state.set_table_noted(false, slot, handle, Some(layout));
            } else {
                let (way, same) = crate::nativedraws::told(&mut mark, false, slot, handle, layout).unwrap();
                state.set_table_told(false, slot, handle, layout, usize::from(way), same);
                turned += u32::from(way != 0);
            }
            if next(5) == 0 {
                continue;
            }
            let built = &mut state.table_slots[0][slot as usize].built;
            let from_before = built.prior && built.layout == layout;
            if let Some(same) = built.same.filter(|_| from_before) {
                for (k, record) in table.iter().enumerate() {
                    assert!(same >> k & 1 == 0 || built.records[k] == Some(*record), "slot {k}");
                    kept += same >> k & 1;
                }
            }
            built.records = table.iter().map(|r| Some(*r)).collect();
            (built.layout, built.made) = (layout, true);
            built.built_of_fill();
        }
        assert!(kept > 1000 && turned > 1000);
    }
}

#[cfg(test)]
mod slot_table_used_tests {
    use super::*;

    #[test]
    fn setting_or_building_a_slot_marks_it_used_and_an_empty_skips_unused_slots() {
        let mut state = State::default();
        state.set_table_noted(false, 0, 0x1000, Some(1));
        state.set_table_noted(false, 1, 0x1100, Some(1));
        state.set_table_noted(true, 3, 0x2000, Some(1));
        assert!(state.table_slots[0][0].used);
        assert!(state.table_slots[0][1].used);
        assert!(state.table_slots[1][3].used);
        state.clear();
        assert!(!state.table_slots[0][0].used);
        assert_eq!(state.table_slots[0][0].table, 0);
        assert!(!state.table_slots[0][1].used);
        assert_eq!(state.table_slots[0][1].table, 0);
        assert!(!state.table_slots[1][3].used);
        state.table_slots[0][1].table = 0xDEAD_BEEF;
        state.table_slots[0][1].built.words = vec![7];
        state.set_table_noted(false, 0, 0x3000, Some(1));
        state.clear();
        assert_eq!(state.table_slots[0][0].table, 0);
        assert_eq!(state.table_slots[0][1].table, 0xDEAD_BEEF);
        assert_eq!(state.table_slots[0][1].built.words, vec![7]);
    }
}

#[cfg(test)]
mod entry_cache_tests {
    use super::*;

    #[test]
    fn c61_entry_cache_hit_invalidation_and_owed_bypass() {
        let mut cache = EntryCache::default();
        let now = Counts { moved: 1, buffers: 10, textures: 20, objects: 30 };
        cache.sync(100, 1, 0x1000, now.moved);

        let rec = [0x1111, 0x2222, 0x3333, 0x4444];
        let entry = Entry { word: 42, owed: false, lasts: Lasts::Counts, own: Own::None };
        cache.insert(rec, 0, &entry, false, now);

        let (hit, was_bytes) = cache.lookup(rec, 0, now, true).expect("hit");
        assert_eq!(hit.word, 42);
        assert!(!hit.owed);
        assert!(!was_bytes);

        assert!(cache.lookup(rec, 1, now, true).is_none());

        let emptied = Counts { moved: 1, buffers: 11, textures: 20, objects: 30 };
        assert!(cache.lookup(rec, 0, emptied, true).is_none());
        let (hit_unread, _) = cache.lookup(rec, 0, emptied, false).expect("unread hit");
        assert!(hit_unread.owed);

        cache.insert(rec, 2, &Entry { word: 7, owed: false, lasts: Lasts::List, own: Own::Place }, true, now);
        let (bytes, carried_bytes) = cache.lookup(rec, 2, now, true).expect("bytes hit");
        assert_eq!(bytes.word, 7);
        assert!(carried_bytes);

        cache.sync(100, 1, 0x1000, 2);
        assert!(cache.lookup(rec, 0, now, false).is_none());
        assert!(cache.lookup(rec, 2, now, false).is_none());

        cache.sync(100, 1, 0x1000, 2);
        cache.insert(rec, 0, &Entry { word: 9, owed: false, lasts: Lasts::Opening, own: Own::None }, false, now);
        let opened = Counts { moved: 2, buffers: 10, textures: 20, objects: 31 };
        assert!(cache.lookup(rec, 0, opened, true).is_none());
        let moved_buffers = Counts { moved: 2, buffers: 99, textures: 20, objects: 30 };
        assert!(cache.lookup(rec, 0, moved_buffers, true).is_some());
    }
}

#[cfg(test)]
mod diagnostics_counter_tests {
    use super::{count_card_constant, count_constants_in_place};
    use std::sync::atomic::Ordering::Relaxed;

    #[test]
    fn table_constant_counters_are_updated_only_in_diagnostics_builds() {
        let before = crate::host::CARD_CONSTANTS[5].load(Relaxed);
        let before_in_place = crate::host::CONSTANTS_IN_PLACE.load(Relaxed);
        count_card_constant(5);
        count_constants_in_place();
        #[cfg(feature = "diagnostics")]
        {
            assert_eq!(crate::host::CARD_CONSTANTS[5].load(Relaxed), before + 1);
            assert_eq!(crate::host::CONSTANTS_IN_PLACE.load(Relaxed), before_in_place + 1);
        }
        #[cfg(not(feature = "diagnostics"))]
        {
            assert_eq!(crate::host::CARD_CONSTANTS[5].load(Relaxed), before);
            assert_eq!(crate::host::CONSTANTS_IN_PLACE.load(Relaxed), before_in_place);
        }
    }
}
