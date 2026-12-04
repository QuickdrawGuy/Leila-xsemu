use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use crate::host::Trim;

static DEFRAG_DISPATCHES: AtomicU64 = AtomicU64::new(0);
static DEFRAG_GROUPS: AtomicU64 = AtomicU64::new(0);
static DEFRAG_INDIRECT: AtomicU64 = AtomicU64::new(0);

const DEFRAG_HASH: &str = "02384a60fda6f2d0";

pub(crate) fn defrag_counts() -> (u64, u64, u64) {
    (
        DEFRAG_DISPATCHES.load(Ordering::Relaxed),
        DEFRAG_GROUPS.load(Ordering::Relaxed),
        DEFRAG_INDIRECT.load(Ordering::Relaxed),
    )
}

fn note_defrag(p: &HostPipeline, groups: Option<u64>) {
    let Some(stage) = p.stages.first() else {
        return;
    };
    if stage.shader.hash != DEFRAG_HASH {
        return;
    }
    if let Some(groups) = groups {
        DEFRAG_DISPATCHES.fetch_add(1, Ordering::Relaxed);
        DEFRAG_GROUPS.fetch_add(groups, Ordering::Relaxed);
    } else {
        DEFRAG_INDIRECT.fetch_add(1, Ordering::Relaxed);
    }
}

use leila_shader::emit::{USER_VIEW_ADDRESS, UserData};
use leila_shader::resource::RootIndexedView;
use leila_shader::{ResourceType, RootType, UsedResource};

use crate::descriptor::View;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::{HostPipeline, RootViewBinding};

pub(crate) struct TablePlan {
    groups: Vec<TableGroup>,
    direct: Vec<(usize, usize)>,
}

struct TableGroup {
    slot: u8,
    has_cbv: bool,
    has_uav: bool,
    max_dword: u32,
    entries: Vec<UsedResource>,
    indexed: Vec<RootIndexedView>,
    by_descriptor: Vec<(u32, usize)>,
}

impl TablePlan {
    pub(crate) fn new(used: &[UsedResource], indexed: &[RootIndexedView]) -> Self {
        let mut slots: Vec<_> = used
            .iter()
            .filter(|u| u.root == RootType::Table)
            .map(|u| u.slot)
            .collect();
        slots.sort_unstable();
        slots.dedup();
        let mut groups: Vec<_> = slots
            .iter()
            .map(|&slot| TableGroup {
                slot,
                has_cbv: false,
                has_uav: false,
                max_dword: 0,
                entries: Vec::new(),
                by_descriptor: Vec::new(),
                indexed: indexed.iter().filter(|v| v.table_slot == slot).copied().collect(),
            })
            .collect();
        let mut direct = Vec::new();
        for &u in used.iter().filter(|u| u.root == RootType::Table) {
            let i = slots
                .binary_search(&u.slot)
                .expect("table slot collected from these declarations");
            let group = &mut groups[i];
            group.has_cbv |= u.kind == ResourceType::Cbv;
            group.has_uav |= u.kind == ResourceType::Uav;
            group.max_dword = group.max_dword.max(u.table_offset_dwords);
            direct.push((i, group.entries.len()));
            group
                .by_descriptor
                .push((u.table_offset_dwords / 8, group.entries.len()));
            group.entries.push(u);
        }
        for group in &mut groups {
            group.by_descriptor.sort_unstable();
            group.by_descriptor.dedup_by_key(|item| item.0);
        }
        Self { groups, direct }
    }
}

impl TableGroup {
    fn entry(&self, descriptor: u32) -> Option<&UsedResource> {
        let i = self
            .by_descriptor
            .binary_search_by_key(&descriptor, |item| item.0)
            .ok()?;
        Some(&self.entries[self.by_descriptor[i].1])
    }

    fn needs_snapshot(&self, heap: &crate::descriptor::Heap, host_count: u32, table: u64) -> bool {
        let index_at = |dword: u32| {
            table
                .checked_add(u64::from(dword) * 4)
                .and_then(|end| heap.index(end))
        };
        match index_at(self.max_dword) {
            Some(i) => i >= host_count,
            None => self
                .entries
                .iter()
                .any(|u| index_at(u.table_offset_dwords).is_some_and(|i| i >= host_count)),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
enum Root {
    #[default]
    None,
    Table(u64),
    Constants(Vec<u32>),
    View(u64),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

#[cfg(any(windows, test))]
fn rectangle_vertex_bounds(v: VertexView, count: u32, first: u32) -> Option<(u64, u64, u32)> {
    let stride = u64::from(v.stride);
    let offset = u64::from(first).checked_mul(stride)?;
    let from = v.address.checked_add(offset)?;
    let end = (u64::from(first) + u64::from(count)).checked_mul(stride)?;
    let src_bytes = u64::from(count / 3).checked_mul(3)?.checked_mul(stride)?;
    from.checked_add(src_bytes)?;
    if v.address == 0 || stride == 0 || end > u64::from(v.size) {
        return None;
    }
    let dst_bytes = u32::try_from(u64::from(count / 3).checked_mul(6)?.checked_mul(stride)?).ok()?;
    Some((from, src_bytes, dst_bytes))
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;
const SHADER_RESOURCE: u32 = 0x40 | 0x80;

thread_local! {
    static TESTED_DEPTH: std::cell::Cell<(usize, bool)> =
        const { std::cell::Cell::new((0, false)) };
    static STORES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    static CARD_TABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PASS_BUDGET: std::cell::Cell<Option<(u64, u64, bool)>> = const { std::cell::Cell::new(None) };
    static SAME_ENTRIES: std::cell::RefCell<SameEntryCache> =
        const { std::cell::RefCell::new(SameEntryCache::new()) };
}

type SameEntry = (u64, usize, ResourceType, [u64; 4], usize);

struct SameEntryCache {
    slots: Vec<(u64, SameEntry, bool)>,
}

impl SameEntryCache {
    const SIZE: usize = 512;

    const fn new() -> Self {
        Self { slots: Vec::new() }
    }

    #[inline]
    fn slot_index(key: &SameEntry) -> usize {
        let mut h = key.0 ^ (key.1 as u64).rotate_left(17) ^ key.3[0].rotate_left(7) ^ key.3[1];
        h = h.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        (h >> (64 - 9)) as usize
    }

    #[inline]
    fn get(&self, epoch: u64, key: &SameEntry) -> Option<bool> {
        if self.slots.is_empty() {
            return None;
        }
        let idx = Self::slot_index(key);
        let (slot_epoch, slot_key, depth) = &self.slots[idx];
        (*slot_epoch == epoch && slot_key == key).then_some(*depth)
    }

    #[inline]
    fn insert(&mut self, epoch: u64, key: SameEntry, depth: bool) {
        if self.slots.is_empty() {
            let empty_key: SameEntry = (0, 0, ResourceType::Cbv, [0; 4], 0);
            self.slots.resize(Self::SIZE, (0, empty_key, false));
        }
        let idx = Self::slot_index(&key);
        self.slots[idx] = (epoch, key, depth);
    }
}

fn bake_sources_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_BAKE_SOURCES").is_none_or(|v| v != "0"))
}

fn resolve_bake_ms(explicit: Option<u64>, sources_on: bool) -> u64 {
    match explicit {
        Some(ms) => ms,
        None if sources_on => 0,
        None => 1500,
    }
}

fn early_budgets() -> (u64, u64) {
    static MS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        let parse = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok());
        (
            parse("LEILA_EARLY_TEXTURES_MS").unwrap_or(12),
            resolve_bake_ms(parse("LEILA_BAKE_TEXTURES_MS"), bake_sources_on()),
        )
    })
}

fn bake_settle() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_BAKE_SETTLE").is_none_or(|v| v != "0"))
}

fn bake_exact() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_BAKE_EXACT").is_none_or(|v| v != "0"))
}

fn recheck_soon() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_RECHECK_SOON").is_none_or(|v| v != "0"))
}

fn pulse_bound() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PULSE_BOUND").is_none_or(|v| v != "0"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Flicker {
    before: u64,
    turns: u8,
    until: u64,
    seen: u64,
}

const FLICKER_FORGET: u64 = 600;

fn flicker_step(prev: Flicker, was: u64, now: u64, frame: u64, most: u64) -> (Flicker, Option<u64>) {
    let prev = if frame.saturating_sub(prev.seen) > FLICKER_FORGET { Flicker::default() } else { prev };
    if frame < prev.until {
        return (Flicker { seen: frame, ..prev }, Some(prev.until));
    }
    let back = prev.before != 0 && now == prev.before;
    let turns = if back { prev.turns.saturating_add(1) } else { 0 };
    let until = if turns >= 2 { frame + (4u64 << u32::from(turns - 2).min(6)).min(most.max(4)) } else { 0 };
    (Flicker { before: was, turns, until, seen: frame }, None)
}

static FLICKERS: std::sync::Mutex<Option<std::collections::HashMap<u32, Flicker>>> = std::sync::Mutex::new(None);

pub(crate) static HEAP_TEXTURES_PULSING: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

fn flicker_look(index: u32, was: u64, now: u64, frame: u64, most: u64) -> Option<u64> {
    let mut all = FLICKERS.lock().unwrap_or_else(|e| e.into_inner());
    let all = all.get_or_insert_with(Default::default);
    if all.len() > 4096 {
        all.retain(|_, f| frame.saturating_sub(f.seen) <= FLICKER_FORGET);
        if all.len() > 4096 {
            all.clear();
        }
    }
    let prev = all.get(&index).copied().unwrap_or_default();
    let (next, held) = flicker_step(prev, was, now, frame, most);
    if held.is_some() {
        HEAP_TEXTURES_PULSING[1].fetch_add(1, Ordering::Relaxed);
    } else if next.until != 0 && prev.until == 0 {
        let n = HEAP_TEXTURES_PULSING[0].fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 20 || n.is_multiple_of(500) {
            tracing::warn!(
                slot = index,
                turns = next.turns,
                held_frames = next.until - frame,
                slots_found = n,
                "a texture picked by index goes back and forth between two contents: its uploads are spaced (LEILA_PULSE_BOUND=0: at every look)"
            );
        }
    }
    all.insert(index, next);
    held
}

const BAKE_AHEAD: [u64; 2] = [12, 2];

static BAKE_SERVED: AtomicU64 = AtomicU64::new(0);

const BAKE_SOURCE_COUNTS: usize = 9;
static BAKE_SOURCES: [AtomicU64; BAKE_SOURCE_COUNTS] = [const { AtomicU64::new(0) }; BAKE_SOURCE_COUNTS];

fn bake_record_range(constants: &[u32]) -> Option<(u32, u32)> {
    const RANGE_AT: usize = 0x78 / 4;
    const MOST_RECORDS: u32 = 256;
    match constants.get(RANGE_AT..RANGE_AT + 2) {
        Some(&[first, end]) if end > first && end - first <= MOST_RECORDS => Some((first, end)),
        _ => None,
    }
}

fn bake_candidates(words: Vec<u32>, names_texture: impl Fn(u32) -> bool) -> Vec<u32> {
    const MOST_SOURCES: usize = 1024;
    let mut seen = std::collections::HashSet::new();
    words
        .into_iter()
        .filter(|&w| w != 0 && seen.insert(w) && names_texture(w))
        .take(MOST_SOURCES)
        .collect()
}

fn bake_source_failed(index: u32, view: &View, why: &str) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 64 {
        let text: String = format!("{view:?}").chars().take(200).collect();
        tracing::warn!(slot = index, frame = crate::frame::current(), "a decoration bake's source was not brought up to date: {why}; {text}");
    }
}

fn note_bake_sources(frame: u64, n: [u64; BAKE_SOURCE_COUNTS]) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    let all: Vec<u64> = BAKE_SOURCES
        .iter()
        .zip(n)
        .map(|(total, one)| total.fetch_add(one, Ordering::Relaxed) + one)
        .collect();
    let stale = n[3] + n[4] + n[7] + n[5];
    if stale > 0 && SAID.fetch_add(1, Ordering::Relaxed) < 256 {
        tracing::info!(
            frame,
            sources = n[1],
            current = n[2],
            showed_another_view = n[3],
            no_host_copy = n[4],
            other_bytes = n[7],
            host_written_published = n[5],
            not_mapped = n[6],
            failed = n[8],
            "a decoration bake's sources were not what title memory holds: brought up to date before the bake (LEILA_BAKE_SOURCES=0: not)"
        );
    }
    if all[0].is_power_of_two() {
        tracing::info!(
            bakes = all[0],
            sources = all[1],
            current = all[2],
            showed_another_view = all[3],
            no_host_copy = all[4],
            other_bytes = all[7],
            host_written_published = all[5],
            not_mapped = all[6],
            failed = all[8],
            "decoration bakes' sources, since the start"
        );
    }
}

struct BakeList(HostList);
unsafe impl Send for BakeList {}

static BAKE_UPLOAD: std::sync::Mutex<Option<BakeList>> = std::sync::Mutex::new(None);

struct BakeSync {
    publish: Vec<(u32, u64, u64)>,
    keep: Vec<std::sync::Arc<crate::resource::HostTexture>>,
}

pub(crate) const BAKE_PIXEL_SHADERS: [&str; 7] = [
    "c0a7fe77b1862e10",
    "0d1575a396dfe513",
    "b7cfd8dda91ebb6b",
    "280967ad158cee0b",
    "fa455c8a3c32577b",
    "d126bcae5d5d8d26",
    "fcee612943c008e0",
];

const BAKE_GEOMETRY_SHADERS: [&str; 2] = ["089d6271be6650ef", "d4111a6e6ea49d91"];

fn bake_shader(shader: &crate::pipeline::Shader) -> bool {
    let h = shader.hash.as_str();
    BAKE_PIXEL_SHADERS.contains(&h) || BAKE_GEOMETRY_SHADERS.contains(&h)
}

pub(crate) fn bake_pipeline(pipeline: This) -> bool {
    early_budgets().1 > 0 && crate::pipeline::shaders_any(pipeline, bake_shader)
}

pub(crate) static EARLY_TEXTURE_PASSES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

fn write_skip() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WRITE_SKIP").is_none_or(|v| v != "0"))
}

#[derive(Clone)]
struct Window {
    copy: u64,
    kind: u32,
    stride: u32,
    step: u32,
    base: u64,
    records: u32,
    scratch: ID3D12Resource,
}

const WINDOW_MOST: u64 = 64;

fn windows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_INDIRECT_WINDOW").is_some_and(|v| v == "1"))
}

pub(crate) fn batches() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("LEILA_INDIRECT_BATCH").as_deref() {
        Ok("0") => 0,
        Ok("2") => 2,
        Ok("3") => 3,
        _ => 1,
    })
}

pub(crate) fn quiet_waits() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_QUIET_WAITS").is_some_and(|v| v == "1"))
}

struct Batch {
    table: crate::indirect::batch::Table,
    scratch: ID3D12Resource,
    wrote: bool,
    anywhere: bool,
}

static ARGUMENT_COPIES: std::sync::Mutex<Vec<std::sync::Weak<crate::shadow::Shadow>>> = std::sync::Mutex::new(Vec::new());

fn argument_copies(first: &std::sync::Arc<crate::shadow::Shadow>) -> Vec<(u64, ID3D12Resource)> {
    let mut copies = ARGUMENT_COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let live: Vec<_> = copies.iter().filter_map(std::sync::Weak::upgrade).filter(|s| s.id() != first.id()).collect();
    *copies = std::iter::once(first)
        .chain(&live)
        .take(crate::indirect::batch::SOURCES)
        .map(std::sync::Arc::downgrade)
        .collect();
    live.iter().map(|s| (s.id(), s.buffer.clone())).collect()
}

#[derive(Default)]
pub(crate) struct State {
    pipeline: usize,
    sample_mask: Option<u64>,
    heaps: [usize; 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    index: IndexView,
    targets: Vec<usize>,
    depth: usize,
    depth_state: u32,
    targets_synced: bool,
    last_depth_state: u32,
    topology: u32,
    topology_set: bool,
    host_targets: Option<BoundTargets>,
    target_bounds: Option<(i32, i32)>,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    host_scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    window: Option<Window>,
    batch: Option<Batch>,
    quiet: bool,
    #[cfg(feature = "diagnostics")]
    user: Vec<u32>,
    ambient_tables: Vec<(u8, u32)>,
    host_pipeline: usize,
    host_roots: [usize; 2],
    host_heaps: [usize; 2],
    host_heaps_set: bool,
    host_list: (usize, u64),
    host_rests: u64,
    fresh_tables: std::collections::HashMap<(u64, u32, u64), FreshTable, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    dynamic: Vec<(usize, u64, u32, u32)>,
    dyn_slab: (usize, u64, u32, u32),
    root_srv_slots: std::collections::HashMap<
        (usize, u64),
        RootSlot,
        std::hash::BuildHasherDefault<crate::host::AddressHash>,
    >,
    root_uav_slots: std::collections::HashMap<
        (usize, u64),
        RootSlot,
        std::hash::BuildHasherDefault<crate::host::AddressHash>,
    >,
    shared: Vec<(usize, u64, u32)>,
    root_views: std::collections::HashMap<(u64, u64), (u64, u64, u64, u64), std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    root_tails: std::collections::HashMap<usize, (u64, u64)>,
    tables_gone: bool,
    recording: u64,
    rebinds: [u64; 2],
    root_args: crate::root_args::RootArgs,
    #[cfg(test)]
    pub(crate) root_binds: [u64; 2],
    pub(crate) bar: crate::barstat::Track,
}

impl Drop for State {
    fn drop(&mut self) {
        crate::descriptor::release_dynamic_batch(&self.dynamic, true);
        for &(heap, id, first) in &self.shared {
            SharedTables::let_go(heap, id, first, true);
        }
    }
}

impl State {
    pub(crate) fn release_landed_slots(&mut self) {
        if !self.tables_gone {
            self.release_dynamic_slots();
        }
    }

    fn release_dynamic_slots(&mut self) {
        crate::descriptor::release_dynamic_batch(&self.dynamic, true);
        self.dynamic.clear();
        self.dyn_slab = (0, 0, 0, 0);
    }

    pub(crate) fn tables_done(&mut self, retire_resources: bool) {
        if self.tables_gone && self.dynamic.is_empty() && self.shared.is_empty() {
            return;
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("a list ran again after its descriptor tables were given back"));
        }
        crate::descriptor::release_dynamic_batch(&self.dynamic, retire_resources);
        self.dynamic.trim();
        self.dyn_slab = (0, 0, 0, 0);
        for (heap, id, first) in self.shared.drain(..) {
            SharedTables::let_go(heap, id, first, retire_resources);
        }
        self.fresh_tables.trim();
        self.recording = 0;
        self.root_srv_slots.trim();
        self.root_uav_slots.clear();
        self.root_views.trim();
        self.root_tails.clear();
        self.tables_gone = true;
    }
}

fn scissor_test() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_SCISSOR_TEST").as_deref() == Ok("full"))
}

fn mesh_test() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("LEILA_MESH_TEST").as_deref() {
        Ok("skip") => 1,
        Ok("scissor") => 2,
        _ => 0,
    })
}

fn mesh_kept(pipeline: usize) -> bool {
    static KEEP: std::sync::OnceLock<Option<(String, String)>> = std::sync::OnceLock::new();
    let Some((last, before)) = KEEP.get_or_init(|| {
        let value = std::env::var("LEILA_MESH_TEST").ok()?;
        let mut parts = value.strip_prefix("keep:")?.split(':');
        Some((parts.next()?.to_owned(), parts.next().unwrap_or("").to_owned()))
    }) else {
        return true;
    };
    let Some(p) = crate::pipeline::host_pipeline(pipeline as This) else {
        return true;
    };
    let Some(at) = p.name.find("mesh ") else {
        return true;
    };
    let hash = p.name[at + 5..].as_bytes();
    if hash.len() < 16 {
        return true;
    }
    last.as_bytes().contains(&hash[15]) && (before.is_empty() || before.as_bytes().contains(&hash[14]))
}

static DRAWN: AtomicU64 = AtomicU64::new(0);

pub(crate) fn drawn() -> u64 {
    DRAWN.load(Ordering::Relaxed)
}

#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    std::mem::take(&mut *FRAME.lock().unwrap_or_else(|e| e.into_inner()))
}

fn sample_mask_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SAMPLE_MASK").is_none_or(|v| v != "0"))
}

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn dropped_now() -> u64 {
    DROPPED.load(Ordering::Relaxed).saturating_sub(DROPPED_TAKEN.load(Ordering::Relaxed))
}

pub(crate) fn take_dropped() -> u64 {
    let all = DROPPED.load(Ordering::Relaxed);
    all.saturating_sub(DROPPED_TAKEN.swap(all, Ordering::Relaxed))
}

pub(crate) fn dropped_all() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

static SKIPPED: AtomicU64 = AtomicU64::new(0);

#[allow(dead_code)]
pub(crate) fn skipped_all() -> u64 {
    SKIPPED.load(Ordering::Relaxed)
}

fn not_run(pipeline: This) {
    let on_purpose = crate::pipeline::is_left_out(pipeline)
        || (crate::pipeline::is_builder(pipeline) && !crate::pipeline::builder_runs());
    if on_purpose { &SKIPPED } else { &DROPPED }.fetch_add(1, Ordering::Relaxed);
}
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);

#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_STILL_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_ELSEWHERE_WHY: [AtomicU64; 25] = [const { AtomicU64::new(0) }; 25];
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_ELSEWHERE_OUTSIDE: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_MADE_AGAIN_NULL: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_ELSEWHERE_SLOTS: std::sync::Mutex<std::collections::BTreeSet<u32>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_LOOKS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SPLIT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

const HEAP_ROUND: u64 = 16;

fn heap_spread() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_HEAP_SPREAD").is_none_or(|v| v != "0"))
}

struct HeapRanges<T> {
    index: Vec<u32>,
    dense: Vec<(u32, (T, u64, u64))>,
}

impl<T> Default for HeapRanges<T> {
    fn default() -> Self {
        Self { index: Vec::new(), dense: Vec::new() }
    }
}

#[derive(Default)]
pub(crate) struct BufferSweep {
    passes: u64,
    ranges: HeapRanges<std::sync::Arc<crate::shadow::Shadow>>,
    unwatched: std::collections::HashMap<u64, (u64, u64, u64)>,
    last_spans: usize,
}

impl<T> HeapRanges<T> {
    fn clear(&mut self) {
        self.index.fill(u32::MAX);
        self.dense.clear();
    }

    fn remove(&mut self, slot: usize) {
        if slot >= self.index.len() {
            return;
        }
        let idx = self.index[slot];
        if idx == u32::MAX {
            return;
        }
        self.index[slot] = u32::MAX;
        let idx = idx as usize;
        self.dense.swap_remove(idx);
        if let Some((moved_slot, _)) = self.dense.get(idx) {
            self.index[*moved_slot as usize] = idx as u32;
        }
    }

    fn set(&mut self, slot: u32, range: Option<(T, u64, u64)>) {
        let slot_idx = slot as usize;
        let Some(range) = range else {
            self.remove(slot_idx);
            return;
        };
        if slot_idx >= self.index.len() {
            self.index.resize(slot_idx + 1, u32::MAX);
        }
        let idx = self.index[slot_idx];
        if idx == u32::MAX {
            self.index[slot_idx] = self.dense.len() as u32;
            self.dense.push((slot, range));
        } else {
            self.dense[idx as usize].1 = range;
        }
    }

    fn forget_part(&mut self, part: u32, parts: u32) {
        let mut slot = part as usize;
        let step = parts as usize;
        while slot < self.index.len() {
            self.remove(slot);
            slot += step;
        }
    }

    fn ranges(&self) -> impl Iterator<Item = &(T, u64, u64)> {
        self.dense.iter().map(|(_, r)| r)
    }

    #[cfg(test)]
    fn is_none(&self, slot: u32) -> bool {
        self.index.get(slot as usize).is_none_or(|&idx| idx == u32::MAX)
    }

    fn slots_where(&self, f: impl Fn(&T) -> bool) -> Vec<u32> {
        let mut slots: Vec<u32> = self.dense.iter().filter(|(_, (copy, ..))| f(copy)).map(|&(slot, _)| slot).collect();
        slots.sort_unstable();
        slots
    }
}

#[cfg(test)]
mod heap_range_tests {
    use super::{HEAP_ROUND, HeapRanges};

    #[test]
    fn every_slot_is_looked_at_again_in_a_round() {
        const SLOTS: u32 = 1000;
        let mut ranges = HeapRanges::default();
        ranges.set(7, None);
        assert_eq!(ranges.ranges().count(), 0);
        for slot in (0..SLOTS).step_by(3) {
            ranges.set(slot, Some(((), 0, 1)));
        }
        let parts = HEAP_ROUND as u32;
        for pass in 1..=HEAP_ROUND {
            let part = (pass % HEAP_ROUND) as u32;
            ranges.forget_part(part, parts);
            for slot in (0..SLOTS).step_by(3).filter(|slot| slot % parts == part) {
                assert!(ranges.is_none(slot), "slot {slot} not forgotten");
                ranges.set(slot, Some(((), pass, pass)));
            }
            assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize);
        }
        assert!(ranges.ranges().all(|r| r.1 != 0), "a slot not looked at in a round");
        ranges.set(3, None);
        assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize - 1);
    }

    #[test]
    fn the_slots_on_a_window_taken_over_are_found() {
        let mut ranges = HeapRanges::default();
        ranges.set(2, Some((false, 0, 1)));
        ranges.set(5, Some((true, 0, 1)));
        ranges.set(9, Some((true, 4, 8)));
        ranges.set(12, None);
        assert_eq!(ranges.slots_where(|&taken| taken), [5, 9]);
        assert_eq!(ranges.slots_where(|&taken| !taken), [2]);
        ranges.forget_part(1, 4);
        assert!(ranges.slots_where(|&taken| taken).is_empty());
    }

    #[test]
    #[ignore]
    fn spans_of_a_pass() {
        use std::collections::HashMap;
        use std::sync::Arc;
        let copies: Vec<Arc<u64>> = (0..4400).map(Arc::new).collect();
        let (mut table, mut slots) = (HashMap::new(), HeapRanges::default());
        for slot in 0..72_000u32 {
            let copy = &copies[slot as usize * 7919 % 4400];
            table.insert(slot, (copy.clone(), u64::from(slot), u64::from(slot) + 64));
            slots.set(slot, Some((copy.clone(), u64::from(slot), u64::from(slot) + 64)));
        }
        fn join<S: std::hash::BuildHasher + Default>(ranges: &mut dyn Iterator<Item = &(Arc<u64>, u64, u64)>) -> usize {
            let mut spans: HashMap<usize, (Arc<u64>, u64, u64), S> = HashMap::default();
            for (copy, from, to) in ranges {
                let span = spans.entry(Arc::as_ptr(copy) as usize).or_insert_with(|| (copy.clone(), *from, *to));
                span.1 = span.1.min(*from);
                span.2 = span.2.max(*to);
            }
            spans.len()
        }
        let best = |f: &mut dyn FnMut() -> usize| {
            (0..30)
                .map(|_| {
                    let t = std::time::Instant::now();
                    assert_eq!(f(), 4400);
                    t.elapsed().as_secs_f64() * 1e3
                })
                .fold(f64::MAX, f64::min)
        };
        println!(
            "{:.2} ms from the table, {:.2} ms by slot",
            best(&mut || join::<std::hash::RandomState>(&mut table.values())),
            best(&mut || join::<std::hash::BuildHasherDefault<crate::host::AddressHash>>(&mut slots.ranges())),
        );
    }
}

pub(crate) static HEAP_TEXTURES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURE_BYTES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_WAITING: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_FULL: AtomicU64 = AtomicU64::new(0);
static LAST_IDLE_RECLAIM: AtomicU64 = AtomicU64::new(0);
static IDLE_RECLAIM_REQUESTED: AtomicBool = AtomicBool::new(false);

fn idle_reclaim_due(now: u64, last: u64) -> bool {
    now.saturating_sub(last) >= 250
}

pub(crate) fn request_idle_reclaim() {
    let now = crate::host::now_ms();
    let last = LAST_IDLE_RECLAIM.load(Ordering::Relaxed);
    if idle_reclaim_due(now, last)
        && LAST_IDLE_RECLAIM
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        IDLE_RECLAIM_REQUESTED.store(true, Ordering::Relaxed);
    }
}

pub(crate) fn take_idle_reclaim_request() -> bool {
    IDLE_RECLAIM_REQUESTED.swap(false, Ordering::Relaxed)
}

#[cfg(test)]
mod idle_reclaim_tests {
    use super::idle_reclaim_due;

    #[test]
    fn idle_reclaim_is_throttled_for_250_ms() {
        assert!(!idle_reclaim_due(249, 0));
        assert!(idle_reclaim_due(250, 0));
        assert!(idle_reclaim_due(500, 250));
        assert!(!idle_reclaim_due(200, 250));
    }
}

const SMALL_PER_PASS: u32 = 512;

const PARK_PER_PASS: u64 = 512 << 20;

fn park_check() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_TEX_PARK_CHECK"))
}

pub(crate) static PARK_PASS_FULL: AtomicU64 = AtomicU64::new(0);
pub(crate) static SLOTS_HELD: AtomicU64 = AtomicU64::new(0);
pub(crate) static PARK_THROUGH: AtomicU64 = AtomicU64::new(0);

const GROW_PER_PASS: u64 = 64 << 20;
const GROW_PER_PASS_RESIDENCY: u64 = 256 << 20;
const GROW_KEEP_FREE: u64 = 512 << 20;

const RECHECK_FRAMES: [u64; 5] = [4, 12, 40, 120, 400];

pub(crate) static HEAP_TEXTURES_FIRST_FULL: AtomicU64 = AtomicU64::new(0);

fn first_upload_window_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("LEILA_TEXTURE_FIRST_UPLOAD_WINDOW_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(5000)
            .max(1)
    })
}

fn first_upload_window_bytes() -> u64 {
    static MB: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MB.get_or_init(|| {
        std::env::var("LEILA_TEXTURE_FIRST_UPLOAD_WINDOW_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(128)
            .saturating_mul(1 << 20)
    })
}

static FIRST_UPLOAD_WINDOW: std::sync::Mutex<(u64, u64)> = std::sync::Mutex::new((0, 0));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowAdmission {
    Admitted,
    Full,
    CommitDeferred,
}

fn first_upload_reserve(bytes: u64, memory: Option<[u64; 4]>, has_commit: bool) -> WindowAdmission {
    let now = crate::host::now_ms() / first_upload_window_ms();
    let cap = first_upload_window_cap(memory);
    let mut window = FIRST_UPLOAD_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    first_upload_admission(&mut window, now, bytes, cap, has_commit)
}

fn first_upload_window_cap(memory: Option<[u64; 4]>) -> u64 {
    static EXPLICIT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *EXPLICIT.get_or_init(|| std::env::var_os("LEILA_TEXTURE_FIRST_UPLOAD_WINDOW_MB").is_some()) {
        first_upload_window_bytes()
    } else {
        crate::resource::first_upload_headroom(memory)
    }
}

fn first_upload_admission(
    window: &mut (u64, u64),
    now: u64,
    bytes: u64,
    cap: u64,
    has_commit: bool,
) -> WindowAdmission {
    if window.0 != now {
        *window = (now, 0);
    }
    let Some(spent) = window.1.checked_add(bytes).filter(|&spent| spent <= cap) else {
        return WindowAdmission::Full;
    };
    if !has_commit {
        return WindowAdmission::CommitDeferred;
    }
    window.1 = spent;
    WindowAdmission::Admitted
}

#[cfg(test)]
mod pulse_tests {
    use super::{FLICKER_FORGET, Flicker, flicker_step};

    #[test]
    fn a_texture_that_goes_back_and_forth_is_uploaded_once_in_a_while() {
        let (a, b, c) = (0xa, 0xb, 0xc);
        let most = 256;
        let mut f = Flicker::default();
        let mut held;
        (f, held) = flicker_step(f, a, b, 100, most);
        assert_eq!(held, None);
        (f, held) = flicker_step(f, b, a, 104, most);
        assert_eq!((held, f.turns), (None, 1));
        (f, held) = flicker_step(f, a, b, 108, most);
        assert_eq!((held, f.turns, f.until), (None, 2, 112));
        let before = f;
        (f, held) = flicker_step(f, b, a, 109, most);
        assert_eq!(held, Some(112));
        assert_eq!((f.before, f.turns, f.until), (before.before, before.turns, before.until));
        (f, held) = flicker_step(f, b, a, 112, most);
        assert_eq!((held, f.turns, f.until), (None, 3, 120));
        let mut at = 120;
        let (mut was, mut now) = (a, b);
        let mut waits = Vec::new();
        for _ in 0..10 {
            (f, held) = flicker_step(f, was, now, at, most);
            assert_eq!(held, None);
            waits.push(f.until - at);
            at = f.until;
            (was, now) = (now, was);
        }
        assert_eq!(waits, vec![16, 32, 64, 128, 256, 256, 256, 256, 256, 256]);
        let (g, held) = flicker_step(f, was, c, at + 1, most);
        assert_eq!((held, g.turns, g.until), (None, 0, 0));
        let (g, held) = flicker_step(f, was, now, at + FLICKER_FORGET + 5, most);
        assert_eq!((held, g.turns, g.until), (None, 0, 0));
    }

    #[test]
    fn a_texture_that_settles_or_runs_through_new_contents_is_not_held() {
        let mut f = Flicker::default();
        let mut held = None;
        for (i, now) in (1u64..=40).enumerate() {
            (f, held) = flicker_step(f, now, now + 1, 100 + i as u64 * 2, 256);
            assert_eq!(held, None);
            assert_eq!(f.turns, 0);
        }
        assert_eq!(held, None);
        let (f, held) = flicker_step(Flicker::default(), 1, 2, 10, 256);
        let (f, held2) = flicker_step(f, 2, 1, 14, 256);
        assert_eq!((held, held2, f.turns, f.until), (None, None, 1, 0));
    }
}

#[cfg(test)]
mod first_upload_window_tests {
    use super::{WindowAdmission, first_upload_admission};

    fn first_upload_spend(window: &mut (u64, u64), now: u64, bytes: u64, cap: u64) -> bool {
        first_upload_admission(window, now, bytes, cap, true) == WindowAdmission::Admitted
    }

    #[test]
    fn first_upload_deferred_for_commit_preserves_the_exact_remaining_allowance() {
        let mut window = (7, 40);
        let admit = |w: &mut (u64, u64), bytes, commit| first_upload_admission(w, 7, bytes, 100, commit);
        assert_eq!(admit(&mut window, 60, false), WindowAdmission::CommitDeferred);
        assert_eq!(window, (7, 40));
        assert_eq!(admit(&mut window, 61, true), WindowAdmission::Full);
        assert_eq!(admit(&mut window, 60, true), WindowAdmission::Admitted);
        assert_eq!(window, (7, 100));
    }

    #[test]
    fn small_first_uploads_share_the_window_by_their_own_bytes() {
        let cap = 128 << 20;
        let mut window = (7, 0);
        assert!(first_upload_spend(&mut window, 7, 12 << 10, cap));
        assert!(first_upload_spend(&mut window, 7, 217 << 10, cap));
        let spent = (12 + 217) << 10;
        assert_eq!(window, (7, spent));
        assert!(first_upload_spend(&mut window, 7, 64 << 20, cap));
        let spent = spent + (64 << 20);
        assert_eq!(window.1, spent);
        assert!(!first_upload_spend(&mut window, 7, 64 << 20, cap));
        assert_eq!(window.1, spent, "a refused upload must not spend again");
        assert!(first_upload_spend(&mut window, 8, 64 << 20, cap));
    }

    #[test]
    fn a_ceiling_sized_window_admits_a_backlog() {
        let cap = 956 << 20;
        let mut window = (7, 0);
        let each = 217 << 10;
        for _ in 0..4000 {
            assert!(first_upload_spend(&mut window, 7, each, cap));
        }
        let spent = window.1;
        assert_eq!(spent, 4000 * each);
        assert!(!first_upload_spend(&mut window, 7, cap - spent + 1, cap));
    }

    #[test]
    fn a_refused_window_opener_starves_no_smaller_face() {
        let cap = 128 << 20;
        let mut window = (7, 0);
        assert!(!first_upload_spend(&mut window, 7, 256 << 20, cap));
        assert_eq!(window, (7, 0));
        assert!(first_upload_spend(&mut window, 7, 12 << 10, cap));
        assert_eq!(window.1, 12 << 10);
    }

    #[test]
    fn placed_buffer_is_excluded_from_texture_check() {
        let mut buf = [0u32; 14];
        buf[0] = 1;
        let mut tex2d = [0u32; 14];
        tex2d[0] = 3;
        assert_eq!(crate::resource::placed_bytes(&buf), None);
        assert_ne!(buf[0], tex2d[0]);
    }
}

const PAINTED: u8 = u8::MAX;

fn painted_every() -> u64 {
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| std::env::var("LEILA_PAINTED_EVERY").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0).min(120))
}

static PAINTED_AT: std::sync::Mutex<Option<std::collections::HashSet<u64>>> = std::sync::Mutex::new(None);

const PAINTED_AT_MOST: usize = 4096;

fn painted_at(at: u64) {
    let mut set = PAINTED_AT.lock().unwrap_or_else(|e| e.into_inner());
    let set = set.get_or_insert_with(Default::default);
    if set.len() >= PAINTED_AT_MOST {
        set.clear();
    }
    set.insert(at);
}

fn first_look(at: u64, wait: u64, looks: u8) -> (u64, u8) {
    if painted_every() > 0
        && PAINTED_AT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|set| set.contains(&at))
    {
        (painted_every(), PAINTED)
    } else {
        (wait, looks)
    }
}

pub(crate) static HEAP_TEXTURES_RECHECKED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

pub(crate) static HEAP_TEXTURES_REUPLOADED_FULL: AtomicU64 = AtomicU64::new(0);

fn full_card_pass() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_FULL_CARD_PASS").is_none_or(|v| v != "0"))
}

fn reupload_when_full() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_REUPLOAD_WHEN_FULL").is_none_or(|v| v != "0"))
}

fn heap_recheck() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_HEAP_RECHECK").is_none_or(|v| v != "0"))
}
pub(crate) static HEAP_TEXTURES_SAME: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_AWAY: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_TABLED: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_TEXTURES_QUEUE: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
pub(crate) static HEAP_TEXTURES_CENSUS_PACE: AtomicU64 = AtomicU64::new(0);
pub(crate) static TEX_PASS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
pub(crate) static HEAP_TEXTURES_PARTLY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) static HEAP_TEXTURE_NANOS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

fn timed<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    HEAP_TEXTURE_NANOS[slot].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    out
}

pub(crate) static HEAP_TEXTURE_REST: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

fn rest<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    HEAP_TEXTURE_REST[slot].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    out
}

pub(crate) static HEAP_TEXTURE_SLOTS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
mod slot_outcome {
    pub(super) const TAKEN: usize = 0;
    pub(super) const UNCHANGED: usize = 1;
    pub(super) const AWAY: usize = 2;
    pub(super) const NO_MORE: usize = 3;
    pub(super) const NOTHING: usize = 4;
    pub(super) const HELD: usize = 5;
    pub(super) const SAME: usize = 6;
    pub(super) const AHEAD: usize = 7;
    pub(super) const LISTED: usize = 8;
    pub(super) const TABLED: usize = 9;
}

fn outcome(which: usize) {
    HEAP_TEXTURE_SLOTS[which].fetch_add(1, Ordering::Relaxed);
}

fn queue_batch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_QUEUE_BATCH").is_none_or(|v| v != "0"))
}

struct Tells<'a> {
    host: &'a crate::descriptor::host::HostHeap,
    told: Vec<(u32, u64, u64, crate::descriptor::host::Told)>,
    rechecks: Vec<crate::descriptor::host::TextureRecheck<'a>>,
}

impl Tells<'_> {
    const BATCH: usize = 64;

    fn tell(&mut self, index: u32, write: u64, what: crate::descriptor::host::Told) {
        use crate::descriptor::host::Told;
        let host = self.host;
        if !queue_batch() {
            rest(0, || match what {
                Told::Done(again) => host.texture_slot_done(index, write, again),
                Told::Recheck(due, at, print, looks, uploaded) => {
                    host.texture_slot_recheck(index, write, due, at, print, looks, uploaded);
                }
                Told::Later(frame, most) => host.texture_slot_later(index, write, frame, most),
                Told::Held(due) => host.texture_slot_held(index, write, due),
            });
            return;
        }
        self.told.push((index, write, crate::frame::current(), what));
        if self.told.len() >= Self::BATCH {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if !self.told.is_empty() {
            let host = self.host;
            rest(0, || host.texture_slots_told(&mut self.told));
        }
        self.rechecks.clear();
    }
}

impl Drop for Tells<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

pub(crate) static HEAP_TEXTURE_SHOWN: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

fn shown<T>(which: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    let ns = started.elapsed().as_nanos() as u64;
    HEAP_TEXTURE_REST[4].fetch_add(ns, Ordering::Relaxed);
    HEAP_TEXTURE_SHOWN[which].fetch_add(ns, Ordering::Relaxed);
    HEAP_TEXTURE_SHOWN[3 + which].fetch_add(1, Ordering::Relaxed);
    out
}

pub(crate) static HEAP_TEXTURE_NOTHING: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(crate) static HEAP_TEXTURE_BEFORE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn before<T>(slot: usize, f: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let out = f();
    HEAP_TEXTURE_BEFORE[slot].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    out
}

pub(crate) static HEAP_TEXTURE_PASSES: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static DROPPED: AtomicU64 = AtomicU64::new(0);
static DROPPED_TAKEN: AtomicU64 = AtomicU64::new(0);

static TABLE_SLOT_DROPS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn take_table_slot_drops() -> u64 {
    TABLE_SLOT_DROPS.swap(0, Ordering::Relaxed)
}

#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

static DISPATCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dispatched() -> u64 {
    DISPATCHED.load(Ordering::Relaxed)
}

type TargetKey = (usize, (usize, [u32; 7]));

struct BoundTargets {
    keys: (Vec<TargetKey>, Option<TargetKey>),
    colour: Vec<(Option<ID3D12Resource>, Option<D3D12_RENDER_TARGET_VIEW_DESC>)>,
    depth: Option<(ID3D12Resource, Option<D3D12_DEPTH_STENCIL_VIEW_DESC>)>,
}

impl BoundTargets {
    fn restore(&self, list: &HostList, host: &crate::host::Host) {
        let handles = self.colour.iter().map(|(texture, desc)| {
            if let Some(texture) = texture {
                list.keep(texture);
            }
            host.rtv(texture.as_ref(), desc.as_ref())
        });
        let mut inline = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); 8];
        let overflow;
        let rtvs = if handles.len() <= inline.len() {
            let len = handles.len();
            for (to, from) in inline.iter_mut().zip(handles) {
                *to = from;
            }
            &inline[..len]
        } else {
            overflow = handles.collect::<Vec<_>>();
            &overflow
        };
        let dsv = self.depth.as_ref().map(|(texture, desc)| {
            list.keep(texture);
            host.dsv(texture, desc.as_ref())
        });
        unsafe {
            list.list.OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                false,
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
    }
}

type ViewAddresses = Few<((u8, u32), u64), 8>;

fn snapshot_view_addresses(user_data: &[UserData], mut resolve: impl FnMut(u8, u32) -> u64) -> ViewAddresses {
    let mut addresses = ViewAddresses::default();
    for u in user_data {
        let RootType::Other(kind) = u.root else { continue };
        if !(USER_VIEW_ADDRESS..=USER_VIEW_ADDRESS + 1).contains(&kind) {
            continue;
        }
        let key = (u.slot, u.dword);
        if !addresses.iter().any(|&(found, _)| found == key) {
            addresses.push((key, resolve(u.slot, u.dword)));
        }
    }
    addresses
}

fn root_view(list: &HostList, address: u64, srv: bool) -> Option<u64> {
    root_view_len(list, address, srv).map(|(gpu, _)| gpu)
}

fn root_view_len(list: &HostList, address: u64, srv: bool) -> Option<(u64, Option<u64>)> {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let limit = *LIMIT.get_or_init(|| {
        std::env::var("LEILA_ROOT_VIEW_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(u64::MAX, |mb| mb << 20)
    });
    let (shadow, len) = if srv {
        let shadow = crate::shadow::find(address, 1)?;
        let len = shadow.left(address).min(limit);
        (Some(shadow), len)
    } else {
        match crate::shadow::find_root_cbv(address)? {
            crate::shadow::RootCbv::Shadow(shadow) => {
                let len = shadow.left(address).min(crate::shadow::ROOT_CBV_LEN);
                (Some(shadow), len)
            }
            crate::shadow::RootCbv::Scratch(len) => (None, len),
        }
    };
    if let Some(shadow) = shadow {
        let gpu = shadow.gpu(address);
        if srv || gpu % 256 == 0 {
            if srv {
                shadow.refresh_wide(list, address, len);
            } else {
                shadow.refresh(list, address, len);
            }
            #[cfg(feature = "diagnostics")]
            crate::book::root(gpu, len);
            return Some((gpu, Some(len)));
        }
    }
    if let Some((_, gpu)) = list.place_constant(address as usize, len as usize) {
        return Some((gpu, None));
    }
    list.fill_scratch(address as *const u8, len).map(|gpu| (gpu, None))
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) -> bool {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    let changed = roots[slot] != root;
    roots[slot] = root;
    changed
}

const CONSTANTS: usize = 0;
const OTHERS: usize = 1;

fn heap_buffer_pass(heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap, frame: u64) -> Vec<crate::host::aside::Refresh> {
    let started = std::time::Instant::now();
    let mut kept = host.buffer_sweep.lock().unwrap_or_else(|e| e.into_inner());
    let BufferSweep { passes, ranges, unwatched, last_spans } = &mut *kept;
    let changed = host.buffer_changes();
    let all = *passes == 0 || (*passes % HEAP_ROUND == 0 && !heap_spread());
    let mut slots = if all {
        ranges.clear();
        host.buffer_slots()
    } else if heap_spread() {
        let (part, parts) = ((*passes % HEAP_ROUND) as u32, HEAP_ROUND as u32);
        ranges.forget_part(part, parts);
        let mut slots = host.buffer_slots_of(part, parts);
        slots.extend(changed);
        slots
    } else {
        changed
    };
    *passes += 1;
    #[cfg(feature = "diagnostics")]
    if crate::shadow::grow() {
        HEAP_LOOKS[1].fetch_add(1, Ordering::Relaxed);
    }
    if !all && crate::shadow::grow() && crate::shadow::any_taken_over() {
        slots.extend(ranges.slots_where(|copy| copy.is_taken_over()));
        slots.sort_unstable();
        slots.dedup();
    }
    static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let alive = !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none();
    let mut unordered = Vec::new();
    struct Shared<'a>(&'a crate::descriptor::Heap);
    unsafe impl Sync for Shared<'_> {}
    impl Shared<'_> {
        fn handle(&self, index: u32) -> Option<u64> {
            self.0.handle(index)
        }
    }
    let heap = Shared(heap);
    let look = |batch: &mut crate::descriptor::host::QueueFlusher<'_>, index: u32| {
        #[cfg(feature = "diagnostics")]
        if crate::shadow::grow() {
            HEAP_LOOKS[0].fetch_add(1, Ordering::Relaxed);
        }
        if host.copied_tabled(index, frame) {
            return None;
        }
        let mut view = batch.mirror_for_pass(index, heap.handle(index)?)?;
        if host.shows_taken_over(index) {
            host.make_again(index);
            view = batch.mirror_for_pass(index, heap.handle(index)?)?;
            crate::shadow::GROWN[1].fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            if host.shown(index).is_none() {
                HEAP_MADE_AGAIN_NULL.fetch_add(1, Ordering::Relaxed);
            }
        }
        let (mut shadow, mut address, mut len) = crate::descriptor::host::buffer_copy(&view)?;
        #[cfg(feature = "diagnostics")]
        if host.shows(index, &shadow.buffer) == Some(false) {
            HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
            if crate::shadow::grow() {
                if let Some(shown) = host.shown(index) {
                    let why = crate::shadow::copy_kind(&shown) * 5 + crate::shadow::copy_kind(&shadow.buffer);
                    HEAP_ELSEWHERE_WHY[why].fetch_add(1, Ordering::Relaxed);
                }
                if crate::descriptor::host::view_outside_buffer(&view) {
                    HEAP_ELSEWHERE_OUTSIDE.fetch_add(1, Ordering::Relaxed);
                }
                HEAP_ELSEWHERE_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).insert(index);
            }
        }
        if crate::shadow::grow() && host.shows(index, &shadow.buffer) == Some(false) {
            host.make_again(index);
            view = host.mirror(index, heap.handle(index)?, true)?;
            (shadow, address, len) = crate::descriptor::host::buffer_copy(&view)?;
            #[cfg(feature = "diagnostics")]
            if host.shows(index, &shadow.buffer) == Some(false) {
                HEAP_VIEWS_STILL_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
            }
        }
        let written = crate::picked::on() && view_kind(&view) == Some(ResourceType::Uav);
        Some(((shadow, address, address + len), written))
    };
    const AT_A_TIME: usize = 256;
    let parts: Vec<&[u32]> = slots.chunks(AT_A_TIME).collect();
    let found: Vec<std::sync::OnceLock<Vec<_>>> = parts.iter().map(|_| Default::default()).collect();
    crate::land::each_view(false, parts.len(), &|n| {
        let mut batch = crate::descriptor::host::QueueFlusher::new(host);
        let looked: Vec<_> = parts[n].iter().map(|&index| (index, look(&mut batch, index))).collect();
        let _ = found[n].set(looked);
    });
    if alive
        && let Some(why) = crate::descriptor::host::device_removed()
        && !GONE.swap(true, Ordering::Relaxed)
    {
        tracing::error!(why, "the host device went while buffer views of the heap were made");
        crate::host::log_removal_context();
    }
    for (index, shows) in found.into_iter().filter_map(std::sync::OnceLock::into_inner).flatten() {
        let range = shows.map(|(range, written)| {
            if written {
                unordered.push(range.clone());
            }
            range
        });
        ranges.set(index, range);
    }
    if crate::picked::on() {
        crate::picked::shown(unordered, all);
    }
    #[cfg(feature = "diagnostics")]
    let looked = std::time::Instant::now();
    let mut spans: crate::host::ByCopy<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)> =
        std::collections::HashMap::with_capacity_and_hasher(*last_spans, Default::default());
    let mut views = 0u32;
    let measured = crate::winreads::on();
    for (shadow, from, to) in ranges.ranges() {
        views += 1;
        if measured {
            crate::winreads::read(shadow, *from, to - from, crate::winreads::Kind::Wide);
        }
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        let span = spans.entry(key).or_insert_with(|| {
            crate::shadow::heap_used(shadow);
            (shadow.clone(), *from, *to)
        });
        span.1 = span.1.min(*from);
        span.2 = span.2.max(*to);
    }
    let copies = spans.len();
    *last_spans = copies;
    let bytes: u64 = spans.values().map(|s| s.2 - s.1).sum();
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        std::env::var("LEILA_UNWATCHED_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(1)
    });
    let mut found = Vec::with_capacity(spans.len());
    if every > 1 {
        let mut next_unwatched = std::collections::HashMap::with_capacity(unwatched.len());
        for (_, (shadow, from, to)) in spans {
            if shadow.unwatched() {
                let id = shadow.id();
                if let Some(&(last, low, high)) = unwatched.get(&id)
                    && frame >= last && frame - last < every && low <= from && to <= high
                {
                    next_unwatched.insert(id, (last, low, high));
                    continue;
                }
                next_unwatched.insert(id, (frame, from, to));
            }
            let end = to.min(from + shadow.left(from));
            found.push((shadow, from, end));
        }
        *unwatched = next_unwatched;
    } else {
        if !unwatched.is_empty() {
            unwatched.clear();
        }
        for (_, (shadow, from, to)) in spans {
            let end = to.min(from + shadow.left(from));
            found.push((shadow, from, end));
        }
    }
    drop(kept);
    #[cfg(feature = "diagnostics")]
    let refreshed = std::time::Instant::now();
    crate::watch::look_at_holes();
    #[cfg(feature = "diagnostics")]
    for (sum, time) in HEAP_SPLIT.iter().zip([looked - started, refreshed - looked]) {
        sum.fetch_add(time.as_nanos() as u64, Ordering::Relaxed);
    }
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    let seen = LOGGED.load(Ordering::Relaxed);
    if u64::from(views) > seen + seen / 2 {
        LOGGED.store(u64::from(views), Ordering::Relaxed);
        tracing::info!(
            slots = slots.len(),
            views,
            copies,
            mb = bytes >> 20,
            ms = started.elapsed().as_millis(),
            "buffer views of the heap made ready for shaders that pick them by index"
        );
    }
    found
}

impl State {
    pub(crate) fn reset(&mut self, pipeline: This) {
        for (heap, id, first, n) in self.dynamic.drain(..) {
            crate::descriptor::release_dynamic(heap, id, first, n, true);
        }
        self.dyn_slab = (0, 0, 0, 0);
        for (heap, id, first) in self.shared.drain(..) {
            SharedTables::let_go(heap, id, first, true);
        }
        self.pipeline = pipeline as usize;
        self.heaps = [0; 2];
        self.graphics.clear();
        self.compute.clear();
        self.vertex = Default::default();
        self.index = IndexView::default();
        self.targets.clear();
        self.depth = 0;
        self.depth_state = 0;
        self.targets_synced = false;
        self.last_depth_state = 0;
        self.topology = 0;
        self.topology_set = false;
        self.host_targets = None;
        self.target_bounds = None;
        self.viewports.clear();
        self.scissors.clear();
        self.host_scissors.clear();
        self.blend = None;
        self.stencil = None;
        self.depth_bounds = None;
        self.window = None;
        self.batch = None;
        #[cfg(feature = "diagnostics")]
        self.user.clear();
        self.ambient_tables.clear();
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        self.host_heaps_set = false;
        self.fresh_tables.trim();
        self.root_srv_slots.trim();
        self.root_uav_slots.clear();
        self.root_views.trim();
        self.root_tails.clear();
        self.tables_gone = false;
        self.recording = 0;
        self.rebinds = [0; 2];
    }

    pub(crate) fn clear_state(&mut self, pipeline: This) {
        self.pipeline = pipeline as usize;
        self.sample_mask = None;
        self.heaps = [0; 2];
        self.graphics.clear();
        self.compute.clear();
        self.vertex = Default::default();
        self.index = IndexView::default();
        self.targets.clear();
        self.depth = 0;
        self.depth_state = 0;
        self.targets_synced = false;
        self.last_depth_state = 0;
        self.topology = 0;
        self.topology_set = false;
        self.host_targets = None;
        self.target_bounds = None;
        self.viewports.clear();
        self.scissors.clear();
        self.host_scissors.clear();
        self.blend = None;
        self.stencil = None;
        self.depth_bounds = None;
        self.window = None;
        self.batch = None;
        #[cfg(feature = "diagnostics")]
        self.user.clear();
        self.ambient_tables.clear();
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        self.host_heaps_set = false;
    }

    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        self.topology = topology;
        self.topology_set = true;
        let host = match topology {
            RECTANGLES => 4,
            TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => {
                once!(topology, "console topology drawn as a triangle list");
                4
            }
            t => t,
        };
        unsafe {
            list.list
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
        };
    }

    pub(crate) fn set_sample_mask(&mut self, mask: u64) {
        self.sample_mask = (mask != u64::MAX).then_some(mask);
    }

    fn pixel_mask(&self) -> Option<u32> {
        let mask = self.sample_mask?;
        let pixels = (0..4).fold(0, |m, i| m | (((mask >> (16 * i)) & 1) as u32) << i);
        (pixels != 0xf).then_some(pixels)
    }

    fn rested(&mut self, list: &HostList) {
        let rests = list.rests();
        if self.host_rests == rests {
            return;
        }
        self.host_rests = rests;
        self.host_pipeline = 0;
        self.host_roots[0] = 0;
        if crate::mesh_rest::mode() == crate::mesh_rest::Mode::Draw && self.topology_set {
            self.set_topology(list, self.topology);
        }
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        self.rebound(OTHERS, self.pipeline != pipeline as usize);
        self.pipeline = pipeline as usize;
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        let was = std::mem::take(&mut self.heaps);
        for &h in heaps {
            if !h.is_null() {
                let samplers = crate::descriptor::heap(h).samplers();
                self.heaps[usize::from(samplers)] = h as usize;
            }
        }
        self.rebound(OTHERS, was != self.heaps);
    }

    fn rebound(&mut self, what: usize, changed: bool) {
        self.rebinds[what] += u64::from(changed);
    }

    pub(crate) fn rebinds(&self) -> [u64; 2] {
        self.rebinds
    }

    #[cfg(test)]
    pub(crate) fn host_roots(&self) -> [usize; 2] {
        self.host_roots
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        let changed = set(self.roots(compute), slot, Root::Table(handle));
        self.rebound(OTHERS, changed);
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64) {
        let changed = set(self.roots(compute), slot, Root::View(address));
        self.rebound(OTHERS, changed);
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        let roots = self.roots(compute);
        let s = slot as usize;
        let mut changed = false;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            changed = set(roots, slot, Root::Constants(Vec::new()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            let end = offset as usize + values.len();
            if c.len() < end {
                c.resize(end, 0);
                changed = true;
            }
            changed |= c[offset as usize..end] != *values;
            c[offset as usize..end].copy_from_slice(values);
        }
        self.rebound(CONSTANTS, changed);
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        let mut changed = false;
        for (i, v) in views.iter().enumerate() {
            if let Some(slot) = self.vertex.get_mut(start as usize + i) {
                changed |= *slot != *v;
                *slot = *v;
            }
        }
        self.rebound(OTHERS, changed);
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        let mut changed = false;
        for slot in self.vertex.iter_mut().skip(start as usize).take(count as usize) {
            changed |= *slot != VertexView::default();
            *slot = VertexView::default();
        }
        self.rebound(OTHERS, changed);
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        let index = view.copied().unwrap_or_default();
        self.rebound(OTHERS, self.index != index);
        self.index = index;
    }

    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        let Some(host) = crate::host::host() else {
            return;
        };
        self.targets_synced = false;
        self.last_depth_state = 0;
        self.targets.clear();
        let mut views = Few::<_, 8>::default();
        let mut keys = Few::<_, 8>::default();
        for &h in handles {
            let Some(record) = crate::descriptor::rtv_record(h) else {
                once!(
                    handle = format_args!("{h:#x}"),
                    "render target without a recorded view"
                );
                continue;
            };
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    views.push((None, Some(desc)));
                    keys.push((0, record.key()));
                }
                continue;
            };
            self.targets.push(record.resource as usize);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            views.push((Some(texture), record.desc()));
            keys.push((texture.as_raw() as usize, record.key()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let dsv = crate::descriptor::dsv_record(depth).and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            let desc = record.depth_desc();
            self.depth = record.resource as usize;
            self.depth_state = depth_state(texture, desc.as_ref());
            if crate::resource::depth_and_unordered(record.resource) {
                crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some((texture, record.key(), desc))
        });
        let depth_key = dsv.as_ref().map(|&(texture, key, _)| (texture.as_raw() as usize, key));
        static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *CACHE.get_or_init(|| std::env::var("LEILA_BIND_CACHE").map_or(true, |v| v != "0"))
            && self.host_targets.as_ref().is_some_and(|bound| {
                bound.keys.0.as_slice() == &*keys && bound.keys.1 == depth_key
            })
        {
            return;
        }
        let mut bounds: Option<(i32, i32)> = None;
        let mut fold_bounds = |(w, h): (i32, i32)| {
            bounds = Some(match bounds {
                Some((bw, bh)) => (bw.min(w), bh.min(h)),
                None => (w, h),
            });
        };
        for &(texture, ref desc) in views.iter() {
            if let Some(t) = texture
                && let Some(b) = rtv_bounds(t, desc.as_ref())
            {
                fold_bounds(b);
            }
        }
        if let Some((texture, _, desc)) = &dsv {
            fold_bounds(dsv_bounds(texture, desc.as_ref()));
        }
        let bounds_changed = self.target_bounds != bounds;
        self.target_bounds = bounds;
        let bound = BoundTargets {
            keys: (keys.to_vec(), depth_key),
            colour: views.iter().map(|&(texture, desc)| (texture.cloned(), desc)).collect(),
            depth: dsv.map(|(texture, _, desc)| (texture.clone(), desc)),
        };
        bound.restore(list, host);
        self.host_targets = Some(bound);
        if bounds_changed {
            self.sync_scissors(list, false);
        }
    }

    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        #[cfg(feature = "diagnostics")]
        if let Some(v) = viewports.first() {
            crate::host::spans::viewport(v.Width as u32, v.Height as u32);
        }
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        crate::draw::viewports(list, viewports);
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        if rects.is_empty() {
            self.host_scissors.clear();
            crate::draw::scissors(list, rects);
            return;
        }
        self.sync_scissors(list, true);
    }

    fn sync_scissors(&mut self, list: &HostList, force: bool) {
        if self.scissors.is_empty() {
            return;
        }
        let full = RECT {
            left: 0,
            top: 0,
            right: 16384,
            bottom: 16384,
        };
        let mut clamped: Few<RECT, 16> = Few::default();
        for &r in &self.scissors {
            let base = if scissor_test() { full } else { r };
            clamped.push(clamp_scissor(base, self.target_bounds));
        }
        if force || self.host_scissors.as_slice() != &*clamped {
            self.host_scissors.clear();
            self.host_scissors.extend_from_slice(&clamped);
            crate::draw::scissors(list, &clamped);
        }
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        self.blend = factor.copied();
        crate::draw::blend_factor(list, factor);
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        self.stencil = Some(reference);
        crate::draw::stencil_ref(list, reference);
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        self.depth_bounds = Some([min, max]);
        crate::draw::depth_bounds(list, min, max);
    }

    pub(crate) fn replay(&mut self, list: &HostList) {
        self.targets_synced = false;
        self.last_depth_state = 0;
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.root_args.clear();
        self.host_heaps = [0; 2];
        self.host_heaps_set = false;
        if self.topology_set {
            self.set_topology(list, self.topology);
        }
        self.host_scissors.clear();
        if let (Some(targets), Some(host)) = (&self.host_targets, crate::host::host()) {
            targets.restore(list, host);
        }
        if !self.viewports.is_empty() {
            crate::draw::viewports(list, &self.viewports);
        }
        if !self.scissors.is_empty() && self.host_scissors.is_empty() {
            self.sync_scissors(list, true);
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
                        "descriptor table outside the bound heaps"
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
                    "a shader reads a root argument the title did not set"
                );
                0
            }
        }
    }

    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use leila_shader::emit::{USER_MEMORY_BASE, USER_ROOT_ADDRESS, USER_VIEW_BIAS};
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        if kind == leila_shader::emit::USER_PIXEL_MASK {
            return self.pixel_mask().unwrap_or(0xf);
        }
        if kind == leila_shader::emit::USER_DISPATCH_THREADS_X {
            return 0;
        }
        if kind == USER_ROOT_ADDRESS || kind == USER_ROOT_ADDRESS + 1 {
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) if kind == USER_ROOT_ADDRESS => address as u32,
                Some(&Root::View(address)) => (address >> 32) as u32,
                _ => 0,
            };
        }
        if kind == USER_VIEW_BIAS {
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) => crate::shadow::find(address, 1).map_or(0, |s| {
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    ((s.gpu(address) - base) & 15) as u32
                }),
                _ => 0,
            };
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, "a shader reads a host value this build does not know");
            return 0;
        }
        let address = self.view_address_for_shader(compute, slot, dword);
        (address >> (32 * (kind - USER_VIEW_ADDRESS))) as u32
    }

    fn view_address_for_shader(&self, compute: bool, slot: u8, dword: u32) -> u64 {
        let address = self.view_address(compute, slot, dword);
        if address == 0 {
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                let view = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
                    _ => None,
                };
                tracing::warn!(slot, dword, ?view, "a shader takes the address of a buffer view that is not there: it reads 0");
            }
        }
        address
    }

    fn view_address(&self, compute: bool, slot: u8, dword: u32) -> u64 {
        match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4)
                .and_then(|view| crate::descriptor::host::view_address(&view))
                .unwrap_or(0),
            _ => 0,
        }
    }

    fn memory_ready(
        &self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        compute: bool,
        use_: crate::memory::Use,
        view_addresses: &ViewAddresses,
    ) -> Option<crate::memory::Ready> {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        let (mut addresses, mut constants) = (Vec::new(), Vec::new());
        let written: Vec<u64> = t
            .used
            .iter()
            .filter(|u| u.kind == ResourceType::Uav && u.root == RootType::Descriptor)
            .filter_map(|u| match self.roots_ref(compute).get(usize::from(u.slot)) {
                Some(&Root::View(address)) => Some(address),
                _ => None,
            })
            .collect();
        for root in self.roots_ref(compute) {
            match root {
                Root::View(address) if use_ != crate::memory::Use::Reads => addresses.push(*address),
                Root::Constants(values) => constants.extend_from_slice(values),
                _ => {}
            }
        }
        addresses.extend(view_addresses.iter().map(|&(_, address)| address));
        crate::memory::ready(list, heap, &addresses, &written, &constants, use_, t.threads)
    }

    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    fn mirror_colour(&self, p: &HostPipeline) {
        for stage in &p.stages {
            let t = stage.translated();
            for u in t.used.iter().filter(|u| u.kind == ResourceType::Srv && u.root == RootType::Table) {
                let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                    continue;
                };
                let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) else {
                    continue;
                };
                let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
                let View::Shader(resource, _) = view else {
                    continue;
                };
                let Some(texture) = crate::resource::host_resource(resource as This) else {
                    continue;
                };
                let d = unsafe { texture.GetDesc() };
                if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && matches!(d.Format.0, 27..=29) {
                    crate::mirror::note_colour(resource);
                    return;
                }
            }
        }
    }

    fn mirror_light(&self, list: &HostList) -> bool {
        const RENDER_TARGET: u32 = 0x4;
        let (Some(&lit), Some(colour)) = (self.targets.first(), crate::mirror::colour()) else {
            return false;
        };
        if crate::mirror::level() == 0.0 || colour == lit {
            return false;
        }
        let rect = match (self.scissors.first(), self.viewports.first()) {
            (Some(rect), _) => *rect,
            (None, Some(v)) => RECT {
                left: v.TopLeftX as i32,
                top: v.TopLeftY as i32,
                right: (v.TopLeftX + v.Width) as i32,
                bottom: (v.TopLeftY + v.Height) as i32,
            },
            (None, None) => return false,
        };
        if !list.layer_may_read(colour as This, crate::alias_rt::Site::MirrorLight) {
            return false;
        }
        crate::alias_rt::layer(crate::alias_rt::Site::MirrorLight, || {
            crate::list::ensure_state(list, lit as This, RENDER_TARGET);
            crate::list::ensure_state(list, colour as This, SHADER_RESOURCE);
        });
        crate::mirror::light(list, lit as This, colour as This, rect)
    }

    fn prepare(&mut self, list: &HostList, indexed: bool) -> bool {
        self.prepare_for(list, indexed, false)
    }

    fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return false;
        }
        let masked = self
            .pixel_mask()
            .filter(|_| sample_mask_on())
            .and_then(|_| crate::pipeline::host_pipeline_masked(self.pipeline as This));
        let Some(p) = masked.or_else(|| crate::pipeline::host_pipeline(self.pipeline as This)) else {
            return false;
        };
        self.follow_host_list(list);
        if p.compute || p.mesh != mesh {
            once!(mesh, "a draw or mesh dispatch with another kind of pipeline");
            return false;
        }
        if p.rects && self.topology != RECTANGLES {
            once!("a rectangle pipeline drawn with another topology");
        }
        if let Some(part) = p.stages.iter().find_map(|s| s.shader.mirror) {
            match part {
                crate::mirror::Part::Mask => self.mirror_colour(p),
                crate::mirror::Part::Sky => {
                    if self.mirror_light(list) {
                        self.replay(list);
                    }
                }
            }
        }
        if !self.bind(list, p, false) {
            return false;
        }
        let l = &list.list;
        let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
        let mut count = 0;
        for (slot, (view, &v)) in views.iter_mut().zip(&self.vertex).enumerate() {
            if p.slots & 1 << slot == 0 {
                continue;
            }
            count = slot + 1;
            if v.address == 0 || v.size == 0 {
                continue;
            }
            let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                continue;
            };
            shadow.refresh(list, v.address, u64::from(v.size));
            *view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX)),
                StrideInBytes: v.stride,
            };
        }
        unsafe {
            if count > 0 {
                l.IASetVertexBuffers(0, Some(&views[..count]));
            }
        }
        if indexed {
            let v = self.index;
            let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                return false;
            };
            shadow.refresh(list, v.address, u64::from(v.size));
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX)),
                Format: DXGI_FORMAT(v.format as i32),
            };
            unsafe { l.IASetIndexBuffer(Some(&view)) };
        }
        const RENDER_TARGET: u32 = 0x4;
        if !self.targets_synced {
            for &t in &self.targets {
                list.target_written(t as This);
                crate::alias_rt::via(crate::alias_rt::Via::Bind, || {
                    crate::list::ensure_state(list, t as This, RENDER_TARGET);
                });
                crate::readwatch::written(t as This, crate::readwatch::TARGET);
            }
            self.targets_synced = true;
        }
        if self.depth != 0 {
            list.twin_use(self.depth as This, false, true);
            let state = if self.depth_state == DEPTH_READ {
                let (tested, read) = TESTED_DEPTH.get();
                if read && tested == self.depth {
                    DEPTH_READ | SHADER_RESOURCE
                } else {
                    DEPTH_READ
                }
            } else {
                DEPTH_WRITE
            };
            if state == DEPTH_WRITE && state != self.last_depth_state {
                crate::readwatch::written(self.depth as This, crate::readwatch::DEPTH);
            }
            crate::alias_rt::via(crate::alias_rt::Via::Bind, || {
                crate::list::ensure_state(list, self.depth as This, state);
            });
            self.last_depth_state = state;
        }
        true
    }

    fn follow_host_list(&mut self, list: &HostList) {
        let list_now = (std::ptr::from_ref(list) as usize, list.epoch());
        if self.host_list != list_now {
            self.host_list = list_now;
            self.host_pipeline = 0;
            self.host_roots = [0; 2];
            self.host_heaps = [0; 2];
            self.host_heaps_set = false;
        }
    }

    pub(crate) fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        self.follow_host_list(list);
        #[cfg(feature = "diagnostics")]
        let _face = crate::facewatch::binding(p);
        #[cfg(feature = "diagnostics")]
        let mut mark = crate::copystat::stage_mark();
        let l = &list.list;
        let tested = if !compute && self.depth_state == DEPTH_READ {
            self.depth
        } else {
            if compute {
                self.targets_synced = false;
                self.last_depth_state = 0;
            }
            0
        };
        TESTED_DEPTH.set((tested, false));
        if !compute && crate::root_args::on() {
            crate::root_args::report();
        }
        self.early_textures(list, p, compute);
        if crate::host::walls_trace() {
            self.walls_census(p, compute);
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::stage("bind.early_textures", &mut mark);
        if self.heaps[0] == 0
            && p.stages.iter().any(|s| !s.root_uavs.is_empty() || !s.root_srvs.is_empty())
            && let Some(heap) = crate::descriptor::lent_heap()
        {
            once!("a dispatch without a view heap that needs one gets the title's");
            self.heaps[0] = heap;
        }
        if !self.host_heaps_set || self.host_heaps != self.heaps {
            let mut view_heap: Option<ID3D12DescriptorHeap> = None;
            let mut sampler_heap: Option<ID3D12DescriptorHeap> = None;
            for &h in &self.heaps {
                if h == 0 {
                    continue;
                }
                let title_heap = crate::descriptor::heap(h as This);
                if let Some(host_heap) = title_heap.host() {
                    if title_heap.samplers() {
                        sampler_heap = Some(host_heap.heap.clone());
                    } else {
                        view_heap = Some(host_heap.heap.clone());
                    }
                }
            }
            if view_heap.is_none() {
                view_heap = crate::host::host().and_then(|h| h.fallback_view_heap().cloned());
            }
            if sampler_heap.is_none() {
                sampler_heap = crate::host::host().and_then(|h| h.fallback_sampler_heap().cloned());
            }
            let (Some(view), Some(sampler)) = (view_heap, sampler_heap) else {
                self.host_heaps_set = false;
                once!("descriptor heap unavailable; skipping draw or dispatch until both heaps can be bound");
                return false;
            };
            list.keep(&view);
            list.keep(&sampler);
            unsafe { l.SetDescriptorHeaps(&[Some(view), Some(sampler)]) };
            self.host_heaps = self.heaps;
            self.host_heaps_set = true;
            self.host_roots = [0; 2];
        }
        if !p.mesh {
            list.leave_mesh();
        }
        self.rested(list);
        let root = p.root.as_raw() as usize;
        if self.host_roots[usize::from(compute)] != root {
            #[cfg(test)]
            {
                self.root_binds[usize::from(compute)] += 1;
            }
            unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                    self.root_args.clear();
                }
            }
            self.host_roots[usize::from(compute)] = root;
        }
        if self.host_pipeline != p.pso.as_raw() as usize {
            unsafe { l.SetPipelineState(&p.pso) };
            self.host_pipeline = p.pso.as_raw() as usize;
            if p.mesh {
                list.mesh_bound();
            }
            list.bind_pipeline(&p.name, &p.pso, &p.root);
        }
        list.metered_command();
        #[cfg(feature = "diagnostics")]
        crate::copystat::stage("bind.heaps_root_pso", &mut mark);
        for stage in &p.stages {
            let t = stage.translated();
            STORES.set(t.stores);
            CARD_TABLE.set(crate::host::card_copy::shader(&stage.shader.hash));
            if t.stores && crate::picked::on() && crate::picked::picks(&stage.shader, &t.picks) {
                crate::picked::runs_in(list);
            }
            let made = self.tables(list, &t.tables, compute);
            STORES.set(true);
            CARD_TABLE.set(false);
            #[cfg(feature = "diagnostics")]
            crate::copystat::stage("bind.tables", &mut mark);
            if made.iter().any(|m| m.1 == u32::MAX) {
                TABLE_SLOT_DROPS.fetch_add(1, Ordering::Relaxed);
                once!("a draw whose descriptor table found no free slots is dropped");
                return false;
            }
            if stage.shader.ambient.is_some() {
                self.ambient_tables.clear();
                self.ambient_tables.extend(made.iter().copied());
            }
            let writes = (t.stores || !write_skip())
                && !crate::pipeline::builder_quarantined(self.pipeline as This);
            let mut view_addresses = t.host.root_srvs.contains(&leila_shader::emit::SLOT_MEMORY).then(|| {
                snapshot_view_addresses(&t.host.user_data, |slot, dword| self.view_address_for_shader(compute, slot, dword))
            });
            let memory = if let Some(view_addresses) = &view_addresses {
                let use_ = if crate::pipeline::is_builder(self.pipeline as This) || writes && t.stores_by_address {
                    if let Some(b) = &mut self.batch {
                        b.anywhere = true;
                    }
                    crate::memory::Use::Builds { back: writes }
                } else {
                    crate::memory::Use::Reads
                };
                let Some(ready) = self.memory_ready(list, t, compute, use_, view_addresses) else {
                    once!("a shader that reads title memory by address without a view heap to hold its views: the draw is dropped");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            #[cfg(feature = "diagnostics")]
            crate::copystat::stage("bind.memory_ready", &mut mark);
            if let Some((param, dwords)) = stage.user_data {
                let mut room = [0u32; 64];
                let mut more = Vec::new();
                let values: &mut [u32] = match room.get_mut(..dwords as usize) {
                    Some(values) => values,
                    None => {
                        more.resize(dwords as usize, 0);
                        &mut more
                    }
                };
                for u in &t.host.user_data {
                    if let RootType::Other(kind) = u.root {
                        if (USER_VIEW_ADDRESS..=USER_VIEW_ADDRESS + 1).contains(&kind) {
                            let addresses = view_addresses.get_or_insert_with(|| {
                                snapshot_view_addresses(&t.host.user_data, |slot, dword| {
                                    self.view_address_for_shader(compute, slot, dword)
                                })
                            });
                            if let Some(&(_, address)) = addresses.iter().find(|&&(key, _)| key == (u.slot, u.dword)) {
                                values[u.index as usize] = (address >> (32 * (kind - USER_VIEW_ADDRESS))) as u32;
                                continue;
                            }
                        }
                        values[u.index as usize] =
                            self.host_word(compute, kind, u.slot, u.dword, memory.as_ref());
                        continue;
                    }
                    let fresh = made
                        .iter()
                        .find(|m| m.0 == u.slot && u.root == RootType::Table);
                    values[u.index as usize] = match fresh {
                        Some(&(_, offset)) => offset,
                        None => self.user_value(compute, u.slot, u.root, u.dword),
                    };
                }
                #[cfg(feature = "diagnostics")]
                {
                    self.user.clear();
                    self.user.extend_from_slice(values);
                }
                let skip = !compute && crate::root_args::on() && !self.root_args.constants(param, values);
                unsafe {
                    if compute {
                        l.SetComputeRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                    } else if !skip {
                        l.SetGraphicsRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                    }
                }
            }
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &RootViewBinding { slot, param, biased } in views {
                    if srv && slot == leila_shader::emit::SLOT_MEMORY {
                        if let Some(m) = &memory {
                            self.root_arg(l, compute, param, crate::root_args::Kind::Srv, m.directory);
                        }
                        continue;
                    }
                    if srv && slot == leila_shader::emit::SLOT_STRIDES {
                        match self.heap_buffers(list) {
                            Some(gpu) => self.root_arg(l, compute, param, crate::root_args::Kind::Srv, gpu),
                            None => once!("a shader picks buffers from a view heap that is not set"),
                        }
                        continue;
                    }
                    if srv && matches!(slot, leila_shader::emit::SLOT_TABLE_STRIDES | leila_shader::emit::SLOT_VIEW_ADDRESSES) {
                        let offset = if slot == leila_shader::emit::SLOT_VIEW_ADDRESSES {
                            crate::descriptor::host::VIEW_ADDRESSES_OFFSET
                        } else {
                            0
                        };
                        match self.heap_strides(list).map(|gpu| gpu + offset) {
                            Some(gpu) => self.root_arg(l, compute, param, crate::root_args::Kind::Srv, gpu),
                            None => {
                                once!("a shader reads descriptor metadata without a view heap set");
                                if slot == leila_shader::emit::SLOT_VIEW_ADDRESSES {
                                    return false;
                                }
                            }
                        }
                        continue;
                    }
                    #[cfg(windows)]
                    if srv
                        && (leila_shader::emit::SLOT_TLAS_BASE..=leila_shader::emit::SLOT_TLAS_MAX)
                            .contains(&slot)
                    {
                        let console_va = t
                            .host
                            .ray_queries
                            .tlas_srvs
                            .iter()
                            .find(|&&(s, _, _)| s == slot)
                            .map_or(0, |&(_, table, dword)| self.view_address(compute, table, dword));
                        let gpu = crate::hwrt::tlas_gpu_va(list, console_va);
                        if gpu == 0 {
                            once!(slot, "a ray query without hardware ray tracing on: the dispatch is dropped");
                            return false;
                        }
                        self.root_arg(l, compute, param, crate::root_args::Kind::Srv, gpu);
                        continue;
                    }
                    let tabled = srv && crate::pipeline::host::bounded_root_srvs();
                    let Some(&Root::View(address)) = self.roots_ref(compute).get(usize::from(slot))
                    else {
                        once!(slot, "a shader reads a root view the title did not set");
                        if tabled && !self.root_srv_table(list, None, param, compute, false) {
                            return false;
                        }
                        continue;
                    };
                    if tabled {
                        if !self.root_srv_table(list, Some(address), param, compute, biased) {
                            return false;
                        }
                        continue;
                    }
                    let Some(mut gpu) = self.root_view(list, address, srv) else {
                        continue;
                    };
                    if biased {
                        gpu -= u64::from(self.host_word(
                            compute,
                            leila_shader::emit::USER_VIEW_BIAS,
                            slot,
                            0,
                            None,
                        ));
                    }
                    let kind = if srv { crate::root_args::Kind::Srv } else { crate::root_args::Kind::Cbv };
                    self.root_arg(l, compute, param, kind, gpu);
                }
            }
            for &RootViewBinding { slot, param, .. } in &stage.root_uavs {
                if slot == leila_shader::emit::SLOT_PAIR_MISSES {
                    if let Some(gpu) = crate::pairmiss::address() {
                        self.root_arg(l, compute, param, crate::root_args::Kind::Uav, gpu);
                    }
                    continue;
                }
                if slot == leila_shader::emit::SLOT_MEET {
                    if let Some(gpu) = crate::host::bind_defrag_counter(&list.list) {
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, gpu);
                            }
                        }
                    }
                    continue;
                }
                if slot == leila_shader::emit::SLOT_FAULTS {
                    if let Some(m) = &memory {
                        self.root_arg(l, compute, param, crate::root_args::Kind::Uav, m.faults);
                    }
                    continue;
                }
                if slot == leila_shader::emit::SLOT_SAMPLED {
                    if let Some(gpu) = crate::sampled::gpu() {
                        self.root_arg(l, compute, param, crate::root_args::Kind::Uav, gpu);
                    }
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address)) => Some(address),
                    _ => {
                        once!(slot, "a shader writes through a root view the title did not set");
                        None
                    }
                };
                if !self.root_uav(list, address, param, compute, writes) {
                    return false;
                }
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::stage("bind.roots", &mut mark);
        }
        true
    }

    fn root_arg(&mut self, l: &ID3D12GraphicsCommandList, compute: bool, param: u32, kind: crate::root_args::Kind, value: u64) {
        use crate::root_args::Kind;
        if !compute && crate::root_args::on() && !self.root_args.view(param, kind, value) {
            return;
        }
        let table = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value };
        unsafe {
            match (compute, kind) {
                (false, Kind::Cbv) => l.SetGraphicsRootConstantBufferView(param, value),
                (false, Kind::Srv) => l.SetGraphicsRootShaderResourceView(param, value),
                (false, Kind::Uav) => l.SetGraphicsRootUnorderedAccessView(param, value),
                (false, Kind::Table) => l.SetGraphicsRootDescriptorTable(param, table),
                (true, Kind::Cbv) => l.SetComputeRootConstantBufferView(param, value),
                (true, Kind::Srv) => l.SetComputeRootShaderResourceView(param, value),
                (true, Kind::Uav) => l.SetComputeRootUnorderedAccessView(param, value),
                (true, Kind::Table) => l.SetComputeRootDescriptorTable(param, table),
            }
        }
    }

    fn root_uav(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        writes: bool,
    ) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let limit = *LIMIT.get_or_init(|| {
            std::env::var("LEILA_ROOT_UAV_MB")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .map_or(u64::MAX, |mb| mb << 20)
        });
        let find = |a: u64| {
            let s = crate::shadow::find(a, 1)?;
            let flags = unsafe { s.buffer.GetDesc() }.Flags;
            if flags.0 & UNORDERED == 0 {
                once!("a root UAV of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        let pipeline = self.pipeline;
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            let len = s.left(a).min(limit);
            s.refresh_wide(list, a, len);
            if writes {
                s.shader_writes(list, a, len, pipeline);
            }
        };
        if !crate::pipeline::host::bounded_root_srvs() {
            let Some((a, s)) = address.and_then(|a| Some((a, find(a)?))) else {
                once!("a root UAV with nothing to bind: the draw is dropped");
                return false;
            };
            ready(a, &s);
            let base = unsafe { s.buffer.GetGPUVirtualAddress() };
            let gpu = base + ((s.gpu(a) - base) & !15);
            self.root_arg(&list.list, compute, param, crate::root_args::Kind::Uav, gpu);
            return true;
        }
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("a root UAV without a bound view heap: the draw is dropped");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0));
        let index = if let Some(&(index, ref shadow)) = self.root_uav_slots.get(&key) {
            if let Some((a, s)) = address.zip(shadow.as_ref()) {
                ready(a, s);
            }
            index
        } else {
            let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
            let Some(index) = host.dynamic(1).or_else(|| unparked_room(key.0, host, 1)).or_else(|| {
                crate::host::settle_for_fence();
                host.dynamic(1)
            }) else {
                return false;
            };
            self.dynamic.push((key.0, host.id(), index, 1));
            if let Some((a, s)) = &shadow {
                let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                let offset = s.gpu(*a) - base;
                let bias = offset & 15;
                host.raw_uav_at(index, &s.buffer, offset - bias, s.left(*a).min(limit) + bias);
                ready(*a, s);
            } else {
                host.null_raw_uav_at(index);
            }
            self.root_uav_slots
                .insert(key, (index, shadow.map(|(_, s)| s)));
            index
        };
        let handle = host.gpu_handle(index);
        self.root_arg(&list.list, compute, param, crate::root_args::Kind::Table, handle.ptr);
        true
    }

    fn root_srv_table(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        biased: bool,
    ) -> bool {
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("a root SRV without a bound view heap: the draw is dropped");
            return false;
        };
        let key = (
            std::ptr::from_ref(heap) as usize,
            address.unwrap_or(0) | u64::from(biased) << 63,
        );
        let index = if let Some((index, shadow)) = self.root_srv_slots.get(&key).map(|(i, s)| (*i, s.clone())) {
            if let Some((a, s)) = address.zip(shadow.as_ref()) {
                self.refresh_tail(list, s, a);
            }
            index
        } else {
            let shadow = address.and_then(|a| crate::shadow::find(a, 1).map(|s| (a, s)));
            let Some(index) = host.dynamic(1).or_else(|| unparked_room(key.0, host, 1)).or_else(|| {
                crate::host::settle_for_fence();
                host.dynamic(1)
            }) else {
                return false;
            };
            self.dynamic.push((key.0, host.id(), index, 1));
            match &shadow {
                Some((a, s)) => {
                    let base = unsafe { s.buffer.GetGPUVirtualAddress() };
                    let offset = s.gpu(*a) - base;
                    if biased {
                        let bias = offset & 15;
                        host.raw_at(index, &s.buffer, offset - bias, s.left(*a) + bias);
                    } else if offset.is_multiple_of(16) {
                        host.raw_at(index, &s.buffer, offset, s.left(*a));
                    } else {
                        once!(
                            address = format_args!("{a:#x}"),
                            "a root SRV not on 16 bytes reads zeros"
                        );
                        host.null_raw_at(index);
                    }
                    self.refresh_tail(list, s, *a);
                }
                None => host.null_raw_at(index),
            }
            self.root_srv_slots
                .insert(key, (index, shadow.map(|(_, s)| s)));
            index
        };
        let handle = host.gpu_handle(index);
        self.root_arg(&list.list, compute, param, crate::root_args::Kind::Table, handle.ptr);
        true
    }

    fn root_view(&mut self, list: &HostList, address: u64, srv: bool) -> Option<u64> {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| crate::switch::on("LEILA_ROOT_SAME")) {
            return root_view(list, address, srv);
        }
        let key = (address, u64::from(srv));
        let at = (list.epoch(), crate::shadow::changes());
        if let Some(&(epoch, changes, gpu, _len)) = self.root_views.get(&key)
            && (epoch, changes) == at
        {
            #[cfg(feature = "diagnostics")]
            {
                crate::copystat::add(crate::copystat::C::RootSameHit, 1);
                crate::book::root(gpu, _len);
            }
            return Some(gpu);
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::RootSameMiss, 1);
        let (gpu, len) = root_view_len(list, address, srv)?;
        if let Some(len) = len {
            self.root_views.insert(key, (at.0, at.1, gpu, len));
        }
        Some(gpu)
    }

    fn refresh_tail(&mut self, list: &HostList, s: &std::sync::Arc<crate::shadow::Shadow>, address: u64) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let left = s.left(address);
        if !*ON.get_or_init(|| crate::switch::on("LEILA_ROOT_TAILS")) {
            s.refresh_wide(list, address, left);
            return;
        }
        let epoch = list.epoch();
        let low = match self.root_tails.get(&(std::sync::Arc::as_ptr(s) as usize)) {
            Some(&(e, low)) if e == epoch => low,
            _ => u64::MAX,
        };
        let len = left.min(low.saturating_sub(address));
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::RootTailAsked, left);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::RootTailCovered, left - len);
        if len > 0 {
            s.refresh_wide(list, address, len);
            self.root_tails.insert(std::sync::Arc::as_ptr(s) as usize, (epoch, address));
        }
    }

    fn heap_buffers(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        if let Some(_pass) = host.hurry_pass(crate::frame::current()) {
            let _ = self.heap_textures(list, heap, host, None);
        }
        if !list.first_use(gpu as usize | 1) {
            return Some(gpu);
        }
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        let frame = crate::frame::current();
        let ordered = crate::host::heap_order::on().then(crate::host::heap_order::open);
        if host.buffer_frame.swap(frame, Ordering::Relaxed) == frame {
            return Some(gpu);
        }
        let started = std::time::Instant::now();
        let mut stage = crate::timeline::span("the heap pass: begun, or done here");
        if crate::host::aside::on() {
            let at = std::ptr::from_ref(heap) as usize;
            list.refreshes_coming(move || {
                let found = crate::descriptor::with_heap(at, |heap| {
                    heap.host().filter(|h| h.strides_gpu() == Some(gpu)).map(|h| heap_buffer_pass(heap, h, frame))
                })
                    .flatten()
                    .unwrap_or_default();
                if let Some(open) = ordered {
                    crate::host::heap_order::push(open, &found);
                }
                found
            });
        } else {
            let found = heap_buffer_pass(heap, host, frame);
            if let Some(open) = ordered {
                crate::host::heap_order::push(open, &found);
            }
            for (shadow, from, to) in found {
                shadow.refresh_counted(list, from, to - from);
            }
        }
        #[cfg(feature = "diagnostics")]
        let refreshed = std::time::Instant::now();
        stage.next("the heap pass: textures");
        let pass = host.texture_pass_guard();
        let _ = self.heap_textures(list, heap, host, None);
        drop(pass);
        stage.end();
        #[cfg(feature = "diagnostics")]
        HEAP_SPLIT[2].fetch_add(refreshed.elapsed().as_nanos() as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        HEAP_BUFFER_MICROS.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        crate::cores::log::note(crate::cores::log::HEAP, started.elapsed().as_micros() as u64);
        Some(gpu)
    }

    fn heap_strides(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        if list.first_use(gpu as usize | 2)
            && let Some(buffer) = host.strides_buffer()
        {
            list.keep(buffer);
        }
        Some(gpu)
    }

    fn flush_for_bake(
        &self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        mut sync: Option<&mut BakeSync>,
    ) {
        static RESCUED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
        let drained = crate::texture::ahead::drain();
        let mut settled = false;
        let mut flipped = 0usize;
        for _ in 0..4 {
            let need_settle = host.needs_gpu_settle_for_bake();
            if need_settle {
                settled = true;
                crate::host::settle_for_fence();
            }
            flipped += host.texture_views_remade();
            flipped += host.texture_slots_flip();
            if !need_settle || !host.needs_gpu_settle_for_bake() {
                break;
            }
        }
        let pending = host.take_pending_list_flips();
        let mut promoted = 0usize;
        if !pending.is_empty() {
            let this_list = (std::ptr::from_ref(list) as usize, list.epoch());
            let sampled = UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot: 0,
            };
            for item in pending {
                let (origin, index, handle, key) = (item.origin, item.index(), item.handle(), item.key());
                if !host.slot_still_at(handle, key) {
                    continue;
                }
                let Some(view) = crate::descriptor::view(handle) else {
                    continue;
                };
                if let View::Placed(_, resource, desc) = &view {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    let len = crate::resource::placed_bytes(resource).unwrap_or(1);
                    if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                        host.restore_pending_list_flip(item);
                        continue;
                    }
                }
                if sync.is_some() || origin != this_list {
                    let placed = crate::descriptor::host::placed_texture(&view);
                    if let Some(&View::Shader(resource, _)) = placed.as_ref().or(Some(&view)) {
                        let resource = resource as This;
                        let Ok(texture) = crate::resource::with_bake_fallback(|| {
                            crate::resource::host_resource_for_upload(resource)
                        }) else {
                            host.restore_pending_list_flip(item);
                            continue;
                        };
                        let title_fills = texture.is_some_and(crate::texture::title_written);
                        let first = match (&placed, &view) {
                            (Some(_), View::Placed(_, _, desc)) => crate::resource::first_mip(desc),
                            _ => 0,
                        };
                        if let (Some(sync), Some(copy)) = (sync.as_deref_mut(), crate::resource::host_copy(resource)) {
                            sync.keep.push(copy);
                        }
                        if title_fills
                            && !crate::texture::ahead::there(resource)
                            && (sync.is_some() || !crate::texture::unchanged(resource, first))
                        {
                            let was_staged = crate::texture::is_staged(resource);
                            let _ = crate::residency::take_staging_deferred();
                            readable(list, sampled.kind, &view);
                            let failed = crate::residency::take_staging_deferred() || crate::residency::upload_refused();
                            if !was_staged {
                                crate::texture::unstage(resource);
                            }
                            if failed {
                                host.restore_pending_list_flip(item);
                                continue;
                            }
                        }
                    }
                }
                if let Some(sync) = sync.as_deref_mut() {
                    sync.publish.push((index, handle, key));
                } else {
                    let _ = host.mirror(index, handle, true);
                }
                promoted += 1;
            }
        }
        if drained > 0 || settled || flipped > 0 || promoted > 0 {
            let n = RESCUED[0].fetch_add(1, Ordering::Relaxed) + 1;
            let all_drained = RESCUED[1].fetch_add(drained as u64, Ordering::Relaxed) + drained as u64;
            let all_flipped = RESCUED[2].fetch_add(flipped as u64, Ordering::Relaxed) + flipped as u64;
            let all_promoted = RESCUED[3].fetch_add(promoted as u64, Ordering::Relaxed) + promoted as u64;
            if n.is_power_of_two() {
                tracing::info!(
                    frame = crate::frame::current(),
                    flushes = n,
                    drained_ahead = all_drained,
                    flipped = all_flipped,
                    promoted_from_lists = all_promoted,
                    settled,
                    "flushed deferred texture stand-ins before decoration bake"
                );
            }
        }
    }

    fn is_bake_draw(&self, p: &HostPipeline) -> bool {
        if p.stages.iter().any(|s| bake_shader(&s.shader)) {
            return true;
        }
        self.depth == 0
            && self.targets.len() >= 4
            && self
                .targets
                .first()
                .and_then(|&t| crate::resource::texture_kind(t as This))
                .is_some_and(|(w, h, _)| w >= 512 && w == u64::from(h))
    }

    fn bake_sources(&self, p: &HostPipeline, heap: &crate::descriptor::Heap) -> Vec<u32> {
        const MOST_BYTES: u64 = 64 << 10;
        let read = |address: u64, len: u64, words: &mut Vec<u32>| {
            let mut bytes = vec![0u8; (len.min(MOST_BYTES) as usize) & !3];
            if !bytes.is_empty() && crate::host::read_into(address as *const u8, &mut bytes) {
                words.extend(bytes.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])));
            }
        };
        let roots = self.roots_ref(false);
        let entry = |slot: u8, dwords: u32| -> Option<View> {
            let Some(Root::Table(table)) = roots.get(usize::from(slot)) else {
                return None;
            };
            crate::descriptor::view(table + u64::from(dwords) * 4)
        };
        let mut words = Vec::new();
        let last = p.stages.len().saturating_sub(1);
        for (i, stage) in p.stages.iter().enumerate() {
            let t = stage.translated();
            let mut range = None;
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Cbv) {
                let Some(View::Constant(address, size)) = entry(u.slot, u.table_offset_dwords) else {
                    continue;
                };
                let from = words.len();
                read(address, u64::from(size), &mut words);
                range = bake_record_range(&words[from..]).or(range);
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Constants) {
                if let Some(Root::Constants(constants)) = roots.get(usize::from(u.slot)) {
                    words.extend_from_slice(constants);
                }
            }
            if i != last {
                continue;
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Srv) {
                let Some((address, len)) = entry(u.slot, u.table_offset_dwords)
                    .as_ref()
                    .and_then(crate::descriptor::host::buffer_range)
                else {
                    continue;
                };
                let stride = u64::from(u.stride);
                match range {
                    Some((first, end)) if stride > 0 && u64::from(end) * stride <= len => {
                        let at = u64::from(first) * stride;
                        read(address + at, u64::from(end - first) * stride, &mut words);
                    }
                    _ => read(address, len, &mut words),
                }
            }
        }
        bake_candidates(words, |w| {
            heap.handle(w).and_then(crate::descriptor::view).as_ref().is_some_and(|view| {
                crate::descriptor::host::is_texture_view(view) && !matches!(view, View::Shader(0, _))
            })
        })
    }

    fn bring_bake_sources(
        &self,
        list: &HostList,
        p: &HostPipeline,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        sync: &mut BakeSync,
    ) -> Option<[u64; BAKE_SOURCE_COUNTS]> {
        if !bake_sources_on() {
            return None;
        }
        let mut n = [0u64; BAKE_SOURCE_COUNTS];
        n[0] = 1;
        for index in self.bake_sources(p, heap) {
            let Some(handle) = heap.handle(index) else { continue };
            let Some((view, key)) = host.prepare_texture_slot(index, handle) else { continue };
            n[1] += 1;
            let placed = crate::descriptor::host::placed_texture(&view);
            let resource = match placed.as_ref().or(Some(&view)) {
                Some(&View::Shader(resource, _)) => resource as This,
                _ => continue,
            };
            let mut first = 0;
            if let View::Placed(false, desc_words, desc) = &view {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                first = crate::resource::first_mip(desc);
                let len = crate::resource::placed_bytes_from(desc_words, first).unwrap_or(1);
                if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                    n[6] += 1;
                    continue;
                }
            }
            let shown = host.texture_slot_made_from(index, handle);
            let had_copy = crate::resource::made_copy(resource).is_some();
            let Some(texture) = crate::resource::with_bake_fallback(|| crate::resource::host_resource(resource)) else {
                n[8] += 1;
                bake_source_failed(index, &view, "the host has no copy of it (refused)");
                continue;
            };
            if crate::resource::is_aliased(resource) {
                readable(list, ResourceType::Srv, &view);
                n[if shown { 2 } else { 5 }] += 1;
                if !shown {
                    sync.publish.push((index, handle, key));
                }
                continue;
            }
            if !crate::texture::title_written(texture) || crate::texture::host_wrote(resource as usize) {
                if shown {
                    n[2] += 1;
                } else {
                    n[5] += 1;
                    sync.publish.push((index, handle, key));
                }
                continue;
            }
            if shown && crate::texture::unchanged(resource, first) {
                n[2] += 1;
                continue;
            }
            n[if !shown { 3 } else if !had_copy { 4 } else { 7 }] += 1;
            if crate::texture::upload_listed(list, resource, first) {
                sync.publish.push((index, handle, key));
                continue;
            }
            let was_staged = crate::texture::is_staged(resource);
            let _ = crate::residency::take_staging_deferred();
            crate::texture::UPLOAD_STAGED.set(false);
            readable(list, ResourceType::Srv, &view);
            let why = if crate::residency::take_staging_deferred() {
                Some("its staging buffer was deferred")
            } else if crate::residency::upload_refused() {
                Some("uploads are refused for a moment after the host ran out of memory")
            } else if !crate::texture::UPLOAD_STAGED.get() {
                Some("no upload was recorded (no console layout, an XOR mode, or no staging buffer)")
            } else {
                None
            };
            if !was_staged {
                crate::texture::unstage(resource);
            }
            if let Some(why) = why {
                n[8] += 1;
                bake_source_failed(index, &view, why);
                continue;
            }
            if let Some(copy) = crate::resource::host_copy(resource) {
                sync.keep.push(copy);
            }
            sync.publish.push((index, handle, key));
        }
        Some(n)
    }

    fn early_textures(&self, list: &HostList, p: &HostPipeline, compute: bool) {
        let (early_ms, bake_ms) = early_budgets();
        let bake_active = bake_ms > 0 || bake_sources_on();
        if compute || (early_ms == 0 && !bake_active) {
            return;
        }
        let is_bake = bake_active && self.is_bake_draw(p);
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        static BAKED_MS: AtomicU64 = AtomicU64::new(0);
        let frame = crate::frame::current();
        let first = FRAME.swap(frame, Ordering::Relaxed) != frame;
        if first {
            BAKED_MS.store(0, Ordering::Relaxed);
        }
        if !is_bake && !(first && early_ms > 0) {
            return;
        }
        let Some(heap) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())
        else {
            return;
        };
        let Some(host) = heap.host() else {
            return;
        };
        if is_bake {
            let began = std::time::Instant::now();
            let mut bake_slot = BAKE_UPLOAD.lock().unwrap_or_else(|e| e.into_inner());
            let gpu = crate::host::host();
            if bake_slot.is_none()
                && let Some(gpu) = gpu
            {
                match gpu.new_list() {
                    Ok(upload_list) => *bake_slot = Some(BakeList(upload_list)),
                    Err(e) => tracing::warn!(error = %e, "no host list for synchronous bake uploads"),
                }
            }
            let exact = bake_exact();
            if let (Some(gpu), Some(BakeList(bake_list))) = (gpu, bake_slot.as_ref()) {
                let mut sync = BakeSync { publish: Vec::new(), keep: Vec::new() };
                if bake_settle() {
                    crate::host::settle_for_fence();
                }
                crate::texture::BAKING.set(exact);
                self.flush_for_bake(bake_list, host, Some(&mut sync));
                let left = bake_ms.saturating_sub(BAKED_MS.load(Ordering::Relaxed));
                let run_pass = left > 0
                    && (first
                        || !exact
                        || {
                            let (writes, noted) = host.texture_news();
                            noted || BAKE_SERVED.load(Ordering::Relaxed) != writes + 1
                        });
                let mut served = false;
                if run_pass {
                    let n = EARLY_TEXTURE_PASSES[1].fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_power_of_two() {
                        let [slots, due, ..] = HEAP_TEXTURES_QUEUE.each_ref().map(|c| c.load(Ordering::Relaxed));
                        tracing::info!(
                            frame,
                            bakes = n,
                            queued_at_the_last_pass = slots,
                            due_at_the_last_pass = due,
                            uploaded_so_far = HEAP_TEXTURES.load(Ordering::Relaxed),
                            "a draw of the title's decoration bake: textures picked by index are uploaded synchronously first (LEILA_BAKE_TEXTURES_MS=0: not)"
                        );
                    }
                    BAKE_SERVED.store(0, Ordering::Relaxed);
                    PASS_BUDGET.set(Some((left, 2 << 30, true)));
                    served = self.heap_textures(bake_list, heap, host, Some(&mut sync));
                    PASS_BUDGET.set(None);
                }
                if let Some(n) = self.bring_bake_sources(bake_list, p, heap, host, &mut sync) {
                    note_bake_sources(frame, n);
                }
                crate::texture::BAKING.set(false);
                if bake_list.has_recorded_work() {
                    bake_list.close();
                    gpu.execute_sync_internal(bake_list);
                    bake_list.reset();
                } else if !sync.publish.is_empty() {
                    crate::host::settle_for_fence();
                }
                for (index, handle, key) in sync.publish {
                    let _ = host.publish_uploaded_slot(index, handle, key);
                }
                host.texture_views_remade();
                host.texture_slots_flip();
                drop(sync.keep);
                if run_pass && served && exact {
                    BAKE_SERVED.store(host.texture_news().0 + 1, Ordering::Relaxed);
                }
                BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
                return;
            }
            crate::texture::BAKING.set(exact);
            self.flush_for_bake(list, host, None);
            crate::texture::BAKING.set(false);
            let left = bake_ms.saturating_sub(BAKED_MS.load(Ordering::Relaxed));
            if left == 0 {
                return;
            }
            if !first && exact {
                let (writes, noted) = host.texture_news();
                if !noted && BAKE_SERVED.load(Ordering::Relaxed) == writes + 1 {
                    return;
                }
            }
            EARLY_TEXTURE_PASSES[1].fetch_add(1, Ordering::Relaxed);
            PASS_BUDGET.set(Some((left, 2 << 30, true)));
            crate::texture::BAKING.set(exact);
            let _ = self.heap_textures(list, heap, host, None);
            crate::texture::BAKING.set(false);
            PASS_BUDGET.set(None);
            BAKED_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
            return;
        }
        let budget = if first && early_ms > 0 {
            (early_ms, 64 << 20)
        } else {
            return;
        };
        EARLY_TEXTURE_PASSES[0].fetch_add(1, Ordering::Relaxed);
        PASS_BUDGET.set(Some((budget.0, budget.1, false)));
        let _ = self.heap_textures(list, heap, host, None);
        PASS_BUDGET.set(None);
    }

    fn card_accounting(
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        frame: u64,
        room: bool,
    ) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("LEILA_CARD_ACCOUNTING").is_some_and(|v| v == "1")) {
            return;
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms().max(1);
        let next = NEXT.load(Ordering::Relaxed);
        let by_level = crate::tiles::STATS[4].load(Ordering::Relaxed) > 0;
        let due_now = if next == 0 { !room || by_level } else { now >= next };
        if !due_now || NEXT.compare_exchange(next, now + 5000, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
        let mut due = [0u64; 5];
        let (mut never, mut gone) = (Vec::new(), Vec::new());
        let mut seen = std::collections::BTreeSet::new();
        for (index, uploaded) in host.texture_slots_all_due(frame) {
            due[0] += 1;
            due[1] += u64::from(uploaded);
            let state = match heap.handle(index).and_then(crate::descriptor::view) {
                Some(View::Placed(false, resource, desc)) if resource[0] != 1 => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    match crate::resource::placed_known(address, &resource) {
                        Some(texture) => crate::resource::copy_state(texture),
                        None => Some((0, crate::resource::placed_bytes(&resource).unwrap_or(0), address)),
                    }
                }
                Some(View::Shader(object, _)) if crate::resource::title_fills(object as This) => {
                    crate::resource::copy_state(object as This)
                }
                _ => None,
            };
            let Some((state, bytes, memory)) = state else {
                due[2] += 1;
                continue;
            };
            if !seen.insert(memory) {
                continue;
            }
            match state {
                2 => {
                    due[3] += 1;
                    due[4] += bytes;
                }
                1 => gone.push((memory, bytes)),
                _ => never.push((memory, bytes)),
            }
        }
        crate::resource::card_accounting(room, due, never, gone);
    }

    fn heap_textures(
        &self,
        list: &HostList,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        mut sync: Option<&mut BakeSync>,
    ) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("LEILA_HEAP_TEXTURES").is_none_or(|v| v != "0")) {
            return true;
        }
        struct InPass(bool);
        impl Drop for InPass {
            fn drop(&mut self) {
                crate::descriptor::IN_TEXTURE_PASS.set(self.0);
            }
        }
        let _in_pass = InPass(crate::descriptor::IN_TEXTURE_PASS.replace(true));
        let entered = std::time::Instant::now();
        let mut memory = crate::host::host().and_then(|h| h.video_memory());
        static PER_FRAME_MB: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let asked = *PER_FRAME_MB.get_or_init(|| {
            std::env::var("LEILA_TEXTURE_STAGE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok())
        });
        let per_frame = match asked {
            Some(mb) => mb << 20,
            None => {
                let base = staging_budget_per_frame(memory.map(|[budget, ..]| budget));
                if crate::residency::limited_host_ram() {
                    base.min(128 << 20)
                } else {
                    base
                }
            }
        };
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        static SPENT: AtomicU64 = AtomicU64::new(0);
        let frame = crate::frame::current();
        if FRAME.swap(frame, Ordering::Relaxed) != frame {
            SPENT.store(0, Ordering::Relaxed);
        }
        let mut room = crate::resource::room(memory);
        if !room {
            request_idle_reclaim();
        }
        let mut park_bytes = 0u64;
        if crate::pool::park_on() {
            crate::pool::park_card_room(room, memory);
            crate::pool::park_report(frame, memory);
        }
        crate::resource::quality::report(frame);
        let mut since_asked = 0u64;
        if !room {
            HEAP_TEXTURES_FULL.fetch_add(1, Ordering::Relaxed);
            once!("textures picked by index: the card has no room for more; they wait");
        }
        let mut refused = 0;
        let mut small_made = 0u32;
        let baking = crate::texture::BAKING.get();
        let required = PASS_BUDGET.get().is_some_and(|(_, _, bake)| bake);
        let frame_pass = !required && !baking && sync.is_none();
        static CATCHUP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let catchup = *CATCHUP.get_or_init(|| std::env::var_os("LEILA_TEXTURE_CATCHUP").is_none_or(|v| v != "0"));
        static CATCHUP_FULL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let catchup_full =
            *CATCHUP_FULL.get_or_init(|| std::env::var_os("LEILA_TEXTURE_CATCHUP_FULL").is_some_and(|v| v == "1"));
        let pressured = crate::residency::pressured();
        let vram_budget = memory.map(|[budget, ..]| budget);
        if crate::descriptor::host::due_index()
            && frame_pass
            && let Some(cap) = texspk_pass_ms()
            && PASS_FRAME.load(Ordering::Relaxed) == frame
        {
            let catching = catchup && (room || catchup_full) && !pressured;
            let max_cap = texspk_cap_ms(cap, vram_budget, room || catching, pressured, catching);
            if PASS_FRAME_NANOS.load(Ordering::Relaxed) >= max_cap.saturating_mul(1_000_000) {
                before(1, || {
                    host.texture_views_remade();
                    host.texture_slots_flip();
                });
                return false;
            }
        }
        before(0, || {
            if crate::resource::tex_residency_three() {
                crate::resource::tex_residency_grow(memory, frame);
                if room {
                    host.texture_slots_room(frame);
                }
            } else if room && crate::resource::tex_residency_on() {
                crate::resource::grow_small(GROW_PER_PASS_RESIDENCY);
                host.texture_slots_room(frame);
            } else if room {
                host.texture_slots_room(frame);
                crate::resource::grow_small(GROW_PER_PASS);
            } else if let Some(free) = crate::pool::texture_room().checked_sub(GROW_KEEP_FREE).filter(|&f| f > 0) {
                crate::resource::grow_small(free.min(GROW_PER_PASS));
            }
            host.texture_slots_remapped(frame);
            if baking {
                host.texture_slots_bake_written(frame);
            }
            host.texture_slots_short(frame);
        });
        before(1, || {
            host.texture_views_remade();
            host.texture_slots_flip();
        });
        if room {
            before(0, || host.texture_slots_waiting(frame));
        }
        let mut hoisting = (!baking && crate::texture::hoist::on()).then(crate::texture::hoist::open);
        let (mut due, mut known, census) =
            before(2, || host.texture_slots_due_known(frame, if baking { 1 << 16 } else { 4096 }));
        if due.is_empty() {
            drop(hoisting.take());
        }
        let on_time = due.len();
        if baking {
            before(2, || {
                let taken: std::collections::HashSet<u32> = due.iter().map(|&(index, _)| index).collect();
                static AHEAD: AtomicU64 = AtomicU64::new(u64::MAX);
                let again = AHEAD.swap(frame, Ordering::Relaxed) == frame;
                let (ahead, ahead_known, _) = host.texture_slots_due_known(frame + BAKE_AHEAD[usize::from(again)], 1 << 16);
                for (slot, knew) in ahead.into_iter().zip(ahead_known) {
                    if !taken.contains(&slot.0) {
                        due.push(slot);
                        known.push(knew);
                    }
                }
            });
        }
        let mut urgent: std::collections::HashSet<u32> = std::collections::HashSet::new();
        if crate::resource::tex_residency_two() && sync.is_none() {
            let wanted = crate::resource::tex_residency_urgent(host.id());
            if !wanted.is_empty() {
                let wanted_set: std::collections::HashSet<u32> = wanted.iter().copied().collect();
                let (mut first, mut first_known) = (Vec::new(), Vec::new());
                let (mut rest, mut rest_known) = (Vec::with_capacity(due.len()), Vec::with_capacity(due.len()));
                for (slot, knew) in due.drain(..).zip(known.drain(..)) {
                    if wanted_set.contains(&slot.0) && urgent.insert(slot.0) {
                        first.push(slot);
                        first_known.push(knew);
                    } else {
                        rest.push(slot);
                        rest_known.push(knew);
                    }
                }
                first.extend(rest);
                first_known.extend(rest_known);
                (due, known) = (first, first_known);
                let missed: Vec<u32> = wanted.into_iter().filter(|index| !urgent.contains(index)).collect();
                if !missed.is_empty() && crate::resource::tex_residency_three() {
                    let now = host.texture_slots_due_now(&missed, frame);
                    if !now.is_empty() {
                        let n = now.len();
                        for &(index, _) in &now {
                            urgent.insert(index);
                        }
                        let mut first: Vec<(u32, u64)> = now;
                        first.append(&mut due);
                        let mut first_known: Vec<_> = (0..n).map(|_| None).collect();
                        first_known.append(&mut known);
                        (due, known) = (first, first_known);
                    }
                    let still: Vec<u32> = missed.into_iter().filter(|index| !urgent.contains(index)).collect();
                    if !still.is_empty() {
                        crate::resource::tex_residency_urgent_again(host.id(), still);
                    }
                } else if !missed.is_empty() {
                    crate::resource::tex_residency_urgent_again(host.id(), missed);
                }
            }
        }
        HEAP_TEXTURES_WAITING.store(census[0], Ordering::Relaxed);
        for (count, now) in HEAP_TEXTURES_QUEUE.iter().zip(census) {
            count.store(now, Ordering::Relaxed);
        }
        if crate::bench::on() {
            HEAP_TEXTURES_CENSUS_PACE.store(frame.wrapping_add(1), Ordering::Release);
        }
        Self::card_accounting(heap, host, frame, room);
        static PASSED: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms();
        let took = now.saturating_sub(PASSED.swap(now, Ordering::Relaxed)).max(1);
        let most = (4000 / took).clamp(16, 256);
        let sampled = UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data: 0,
            slot: 0,
        };
        static SPAN_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let span = std::time::Duration::from_millis(*SPAN_MS.get_or_init(|| {
            std::env::var("LEILA_TEXTURE_STAGE_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(250)
        }));
        let catchup_active = catchup && on_time >= 1024 && (room || catchup_full) && !pressured;
        let (per_frame, span) = if catchup_active { (per_frame * 3, span * 3) } else { (per_frame, span) };
        let (span, bytes_at_most) = match PASS_BUDGET.get() {
            Some((ms, bytes, _)) => {
                (std::time::Duration::from_millis(ms), SPENT.load(Ordering::Relaxed).saturating_add(bytes))
            }
            None => (span, per_frame),
        };
        let bytes_at_most = if required || asked.is_some() {
            bytes_at_most
        } else {
            crate::residency::prefetch_limit(
                bytes_at_most,
                crate::residency::texture_pressured(),
                crate::residency::critical_commit(),
                crate::residency::limited_host_ram(),
                crate::texture::live_staging_bytes(),
            )
        };

        let span = match texspk_pass_ms() {
            Some(cap) if frame_pass => {
                if PASS_FRAME.swap(frame, Ordering::Relaxed) != frame {
                    PASS_FRAME_NANOS.store(0, Ordering::Relaxed);
                }
                let cap = texspk_cap_ms(cap, vram_budget, room || catchup_active, pressured, catchup_active);
                pass_span_left(span, cap, PASS_FRAME_NANOS.load(Ordering::Relaxed))
            }
            _ => span,
        };
        let began = std::time::Instant::now();
        let before_loop = began.duration_since(entered).as_nanos() as u64;
        HEAP_TEXTURE_REST[7].fetch_add(before_loop, Ordering::Relaxed);
        let kind = match PASS_BUDGET.get() {
            None => 0,
            Some((_, _, false)) => 1,
            Some((_, _, true)) => 2,
        };
        HEAP_TEXTURE_PASSES[kind].fetch_add(1, Ordering::Relaxed);
        if sync.is_none() {
            BAKE_SERVED.store(0, Ordering::Relaxed);
        }
        let mut served = true;
        let mut tells = Tells { host, told: Vec::with_capacity(Tells::BATCH), rechecks: Vec::new() };
        let mut claim_cache: std::collections::VecDeque<(usize, Option<crate::descriptor::host::TextureRecheck<'_>>)> =
            std::collections::VecDeque::new();
        use crate::descriptor::host::Told;
        let mut slot_claims = (frame_pass && crate::texture::claim::on())
            .then(|| crate::texture::claim::RunClaims::new(&crate::texture::claim::CLAIMS, std::ptr::from_ref(host) as usize));
        for pos in 0..due.len() {
            let cached_claim = if claim_cache.front().is_some_and(|&(p, _)| p == pos) {
                claim_cache.pop_front().map(|(_, c)| c)
            } else {
                None
            };
            let (index, write) = due[pos];
            let knew = known[pos];
            let at_time = began.elapsed() > span;
            let is_urgent = !urgent.is_empty() && urgent.contains(&index);
            if (at_time || SPENT.load(Ordering::Relaxed) >= bytes_at_most) && !is_urgent {
                HEAP_TEXTURE_PASSES[if at_time { 6 } else { 7 }].fetch_add(1, Ordering::Relaxed);
                served = false;
                break;
            }
            let mark = if queue_batch() { host.texture_slot_write(index) } else { None };
            if !baking && sync.is_none() && mark == Some(0) {
                continue;
            }
            if let Some(slot_claims) = slot_claims.as_mut()
                && !slot_claims.take(index)
            {
                continue;
            }
            outcome(slot_outcome::TAKEN);
            let mut again_in = RECHECK_FRAMES[0];
            let mut looks_next = 0;
            let checked = match mark {
                Some(cur) if cur == write => knew,
                Some(0) => None,
                _ => rest(0, || host.texture_slot_checked(index)),
            };
            if let Some(expected @ (at, len, print, looks, uploaded)) = checked {
                if frame_pass && queue_batch() {
                    let claim = match cached_claim {
                        Some(claim) if mark == Some(write) && knew == Some(expected) => claim,
                        other => {
                            drop(other);
                            if claim_cache.is_empty() && mark == Some(write) && knew == Some(expected) {
                                let mut cands = Vec::with_capacity(Tells::BATCH);
                                let mut cand_pos = Vec::with_capacity(Tells::BATCH);
                                cands.push((index, write, expected));
                                cand_pos.push(pos);
                                let look_end = (pos + 1 + Tells::BATCH * 2).min(due.len());
                                for j in (pos + 1)..look_end {
                                    if cands.len() >= Tells::BATCH {
                                        break;
                                    }
                                    if let Some(exp) = known[j] {
                                        let (idx, w) = due[j];
                                        if host.texture_slot_write(idx) == Some(w) {
                                            cands.push((idx, w, exp));
                                            cand_pos.push(j);
                                        }
                                    }
                                }
                                let mut claims = host.claim_texture_rechecks(&cands, frame).into_iter();
                                let first = claims.next().flatten();
                                for (j, claim) in cand_pos.into_iter().skip(1).zip(claims) {
                                    claim_cache.push_back((j, claim));
                                }
                                first
                            } else {
                                host.claim_texture_recheck(index, write, frame, expected)
                            }
                        }
                    };
                    let Some(claim) = claim else {
                        continue;
                    };
                    tells.rechecks.push(claim);
                }
                let looked = timed(0, || crate::texture::fingerprint(at, len));
                if looked == print {
                    HEAP_TEXTURES_RECHECKED[0].fetch_add(1, Ordering::Relaxed);
                    outcome(slot_outcome::UNCHANGED);
                    let next = if looks == PAINTED && painted_every() > 0 {
                        Some((painted_every(), PAINTED))
                    } else {
                        RECHECK_FRAMES.get(usize::from(looks) + 1).map(|&wait| (wait, looks + 1))
                    };
                    tells.tell(index, write, match next {
                        Some((wait, looks)) => Told::Recheck(frame + wait, (at, len), print, looks, uploaded),
                        None => Told::Done(None),
                    });
                    continue;
                }
                if pulse_bound()
                    && !baking
                    && !required
                    && sync.is_none()
                    && let Some(until) = flicker_look(index, print, looked, frame, most)
                {
                    outcome(slot_outcome::UNCHANGED);
                    tells.tell(index, write, Told::Recheck(until, (at, len), print, looks, uploaded));
                    continue;
                }
                if recheck_soon() {
                    again_in = 1;
                }
                if painted_every() > 0 {
                    (again_in, looks_next) = (painted_every(), PAINTED);
                    painted_at(at);
                }
                let n = HEAP_TEXTURES_RECHECKED[1].fetch_add(1, Ordering::Relaxed);
                if n < 200 || n.is_multiple_of(1000) {
                    let elsewhere = crate::inplace::shown_elsewhere(at as usize & !0xffff, (at + len) as usize);
                    let first = heap.handle(index).and_then(crate::descriptor::view).map_or(0, |view| match view {
                        View::Placed(false, _, desc) => crate::resource::first_mip(&desc),
                        _ => 0,
                    });
                    tracing::warn!(
                        first_level = first,
                        blocks_shown_elsewhere = elsewhere.len(),
                        slot = index,
                        address = format_args!("{at:#x}"),
                        bytes = len,
                        frames_after_upload = frame.saturating_sub(uploaded),
                        looks,
                        changed = n + 1,
                        "a texture picked by index changed after its upload with nothing to tell of it: uploaded again"
                    );
                }
            }
            let mut partly = None;
            let mut there = None;
            let mut placed_len = 1u64;
            let mut is_texture = false;
            let mut first_upload = false;
            let (held, held_key) = rest(1, || {
                heap.handle(index).and_then(|handle| host.prepare_texture_slot(index, handle))
                    .map_or((None, None), |(view, key)| (Some(view), Some(key)))
            });
            if let Some(View::Placed(false, resource, desc)) = &held && resource[0] != 1 {
                is_texture = true;
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let first = crate::resource::first_mip(desc);
                let len = crate::resource::placed_bytes_from(resource, first).unwrap_or(1);
                placed_len = len;
                let mapped = timed(1, || crate::texture::mapped_bytes(address as *const u8, len as usize));
                if mapped == 0 {
                    HEAP_TEXTURES_AWAY.fetch_add(1, Ordering::Relaxed);
                    outcome(slot_outcome::AWAY);
                    rest(0, || host.texture_slot_gone(index));
                    tells.tell(index, write, Told::Later(frame, most));
                    continue;
                }
                rest(0, || host.texture_slot_here(index));
                there = Some(mapped);
                if mapped < len {
                    if mapped <= rest(0, || host.texture_slot_mapped(index)) {
                        HEAP_TEXTURES_PARTLY[0].fetch_add(1, Ordering::Relaxed);
                        outcome(slot_outcome::NO_MORE);
                        tells.tell(index, write, Told::Later(frame, most));
                        continue;
                    }
                    if !crate::texture::committed(address as *const u8, 1) {
                        HEAP_TEXTURES_PARTLY[2].fetch_add(1, Ordering::Relaxed);
                    }
                    partly = Some(mapped);
                }
            } else if let Some(View::Shader(object, _)) = &held
                && let Some(len) = crate::resource::object_texture_bytes(*object as This)
            {
                placed_len = len.max(1);
            }
            if let Some(View::Shader(object, _)) = held
                && crate::resource::buffer_bytes(object as This).is_none()
            {
                if !crate::resource::title_fills(object as This) {
                    outcome(slot_outcome::NOTHING);
                    HEAP_TEXTURE_NOTHING[0].fetch_add(1, Ordering::Relaxed);
                    tells.tell(index, write, Told::Done(None));
                    continue;
                }
                is_texture = true;
                placed_len = crate::resource::texture_bytes(object as This).unwrap_or(1);
            }
            if !room && is_texture {
                let made = rest(1, || heap.handle(index).is_some_and(|handle| host.texture_slot_made_from(index, handle)));
                let has_its_texture = reupload_when_full() && made;
                if !has_its_texture {
                    let reserve = placed_len;
                    let park_room = !crate::pool::park_on() || rest(6, || crate::pool::park_has_room(reserve));
                    let visible = crate::sampled::sampled_lately(index, 120).unwrap_or(true);
                    if visible && park_room && rest(6, || crate::resource::room_for_first_upload(memory, reserve)) {
                        let has_commit = rest(6, || crate::residency::admit_texture_pass(required));
                        match first_upload_reserve(reserve, memory, has_commit) {
                            WindowAdmission::Admitted => first_upload = true,
                            WindowAdmission::Full => {}
                            WindowAdmission::CommitDeferred => {
                                served = false;
                                break;
                            }
                        }
                    }
                    let tiny = !first_upload
                        && (is_urgent || crate::resource::tex_residency_watching()
                        && match &held {
                            Some(View::Shader(object, _)) => crate::resource::tex_residency_evicted(*object as This),
                            Some(View::Placed(false, resource, desc)) if resource[0] != 1 => rest(1, || {
                                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                                crate::resource::texture_at(address, resource)
                                    .is_some_and(crate::resource::tex_residency_evicted)
                            }),
                            _ => false,
                        });
                    let admitted = if first_upload || tiny || !crate::pool::park_on() || !park_room {
                        None
                    } else if park_bytes >= PARK_PER_PASS {
                        PARK_PASS_FULL.fetch_add(1, Ordering::Relaxed);
                        None
                    } else {
                        match &held {
                            Some(View::Shader(object, _)) => {
                                let object = *object as This;
                                rest(1, || crate::resource::park_admit(object).then_some(object))
                            }
                            Some(View::Placed(false, resource, desc)) if resource[0] != 1 => rest(1, || {
                                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                                crate::resource::texture_at(address, resource).filter(|&t| crate::resource::park_admit(t))
                            }),
                            _ => None,
                        }
                    };
                    let pass_full = !first_upload && !tiny && crate::pool::park_on() && park_room && park_bytes >= PARK_PER_PASS;
                    let through = !first_upload && !tiny && crate::pool::park_on() && park_room && !pass_full && admitted.is_none();
                    if through {
                        PARK_THROUGH.fetch_add(1, Ordering::Relaxed);
                        park_bytes += placed_len;
                    }
                    let parked = admitted.is_some() || through;
                    if let Some(texture) = admitted {
                        park_bytes += crate::resource::quality::scaled_len(texture, placed_len);
                    }
                    let small = !first_upload
                        && !tiny
                        && !parked
                        && !crate::pool::park_on()
                        && if small_made >= SMALL_PER_PASS {
                            crate::resource::SMALL_WHY[7].fetch_add(1, Ordering::Relaxed);
                            false
                        } else if !crate::resource::small_room(memory) {
                            crate::resource::SMALL_WHY[8].fetch_add(1, Ordering::Relaxed);
                            false
                        } else {
                            match held {
                                Some(View::Shader(object, _)) => rest(1, || crate::resource::make_small(object as This)),
                                Some(View::Placed(false, resource, desc)) if resource[0] != 1 => rest(1, || {
                                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                                    crate::resource::texture_at(address, &resource).is_some_and(crate::resource::make_small)
                                }),
                                ref other => {
                                    crate::resource::SMALL_WHY[9].fetch_add(1, Ordering::Relaxed);
                                    let kind = match other {
                                        None => 0,
                                        Some(View::Placed(false, ..)) => 1,
                                        Some(View::Unordered(..) | View::Placed(true, ..)) => 2,
                                        Some(_) => 3,
                                    };
                                    crate::resource::SMALL_NO_VIEW[kind].fetch_add(1, Ordering::Relaxed);
                                    false
                                }
                            }
                        };
                    if small {
                        small_made += 1;
                    } else if pass_full {
                        break;
                    } else if !first_upload && !tiny && !parked {
                        refused += 1;
                        SLOTS_HELD.fetch_add(1, Ordering::Relaxed);
                        outcome(slot_outcome::HELD);
                        if full_card_pass() {
                            tells.tell(index, write, Told::Held(frame + most));
                            if refused > 1024 {
                                break;
                            }
                        } else if refused > 256 {
                            break;
                        }
                        continue;
                    }
                    let n = if first_upload { HEAP_TEXTURES_FIRST_FULL.fetch_add(1, Ordering::Relaxed) + 1 } else { 0 };
                    if n == 1 || n > 0 && n.is_multiple_of(250) {
                        tracing::info!(
                            so_far = n,
                            slot = index,
                            bytes = reserve,
                            "a first host texture was admitted just over the room line (black face fix)"
                        );
                    }
                } else {
                    let n = HEAP_TEXTURES_REUPLOADED_FULL.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 1 || n.is_multiple_of(500) {
                        tracing::info!(
                            so_far = n,
                            slot = index,
                            "a texture already on the card is brought up to date although the card has no room for new ones"
                        );
                    }
                }
            }
            if !first_upload && !rest(6, || crate::residency::admit_texture_pass(required)) {
                served = false;
                break;
            }
            let sync_bake = sync.is_some();
            let moved = !baking
                && !sync_bake
                && crate::pool::park_on()
                && match &held {
                    Some(View::Shader(object, _)) => crate::resource::park_moved(*object as This),
                    Some(View::Placed(false, resource, desc)) if resource[0] != 1 => rest(1, || {
                        let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                        crate::resource::texture_at(address, resource).is_some_and(crate::resource::park_moved)
                    }),
                    _ => false,
                };
            let shows_other = moved
                || !baking
                    && !sync_bake
                    && crate::resource::held_only()
                    && rest(1, || heap.handle(index).is_some_and(|handle| host.texture_slot_shows_other(index, handle)));
            let late = !shows_other
                && !baking
                && !sync_bake
                && crate::descriptor::host::show_after()
                && rest(1, || heap.handle(index).is_some_and(|handle| !host.texture_slot_made_from(index, handle)));
            let (view, upload_key) = timed(6, || {
                if sync_bake {
                    match heap.handle(index).and_then(|handle| host.prepare_texture_slot(index, handle)) {
                        Some((view, key)) => (Some(view), Some(key)),
                        None => (None, None),
                    }
                } else if shows_other || late {
                    (held, held_key)
                } else {
                    (heap.handle(index).and_then(|handle| host.mirror(index, handle, true)), None)
                }
            });
            let bake_key = if sync_bake { upload_key } else { None };
            let at_once = |nothing: bool| {
                if (late || bake_key.is_some()) && let Some(handle) = heap.handle(index) {
                    HEAP_TEXTURE_NOTHING[3].fetch_add(u64::from(nothing), Ordering::Relaxed);
                    shown(0, || {
                        let _ = host.mirror(index, handle, true);
                    });
                }
            };
            let placed = timed(6, || view.as_ref().and_then(crate::descriptor::host::placed_texture));
            if crate::residency::upload_refused() {
                served = false;
                break;
            }
            let resource = match placed.as_ref().or(view.as_ref()) {
                Some(&View::Shader(resource, _)) => resource as This,
                _ => {
                    at_once(true);
                    outcome(slot_outcome::NOTHING);
                    HEAP_TEXTURE_NOTHING[1].fetch_add(1, Ordering::Relaxed);
                    tells.tell(index, write, Told::Done(None));
                    continue;
                }
            };
            if !shows_other && !late && park_check() {
                crate::resource::park_check_at_once(resource);
            }
            crate::texture::seed_pending(list, resource);
            let Ok(texture) = timed(5, || crate::resource::host_resource_for_upload(resource)) else {
                served = false;
                break;
            };
            if crate::residency::upload_refused() {
                served = false;
                break;
            }
            let title_fills = rest(6, || texture.is_some_and(crate::texture::title_written));
            if !title_fills {
                at_once(true);
                outcome(slot_outcome::NOTHING);
                HEAP_TEXTURE_NOTHING[2].fetch_add(1, Ordering::Relaxed);
                tells.tell(index, write, Told::Done(None));
                continue;
            }
            let tabled = rest(6, || crate::texture::is_staged(resource));
            let first = match (&placed, &view) {
                (Some(_), Some(View::Placed(_, _, desc))) => crate::resource::first_mip(desc),
                _ => 0,
            };
            let same = !tabled && timed(2, || crate::texture::unchanged(resource, first));
            if same {
                HEAP_TEXTURES_SAME.fetch_add(1, Ordering::Relaxed);
                outcome(slot_outcome::SAME);
                if let (Some(sync), Some(key), Some(handle)) = (sync.as_deref_mut(), bake_key, heap.handle(index)) {
                    if let Some(copy) = crate::resource::host_copy(resource) {
                        sync.keep.push(copy);
                    }
                    sync.publish.push((index, handle, key));
                } else {
                    if shows_other && let Some(handle) = heap.handle(index) {
                        shown(2, || {
                            let _ = host.mirror(index, handle, true);
                        });
                    }
                    if late && texture.is_some_and(crate::pool::fresh) && !crate::texture::ahead::there(resource) {
                        if let (Some(handle), Some(key)) = (heap.handle(index), upload_key) {
                            shown(1, || host.texture_slot_show_after(list, index, handle, key));
                        }
                    } else {
                        at_once(false);
                    }
                }
                let again = partly.map(|mapped| (frame + 1, mapped));
                let memory = rest(2, || {
                    let memory = if again.is_none() && heap_recheck() { crate::texture::title_span(resource, first) } else { None };
                    memory.map(|(at, len)| (at, len, crate::texture::fingerprint(at, len)))
                });
                tells.tell(index, write, match memory {
                    Some((at, len, print)) => {
                        let (wait, looks) = first_look(at, again_in, looks_next);
                        Told::Recheck(frame + wait, (at, len), print, looks, frame)
                    }
                    None => Told::Done(again),
                });
                continue;
            }
            let ahead = if late && !tabled && texture.is_some_and(crate::pool::fresh) {
                rest(3, || {
                    crate::texture::ahead::take(resource, first, there.filter(|_| partly.is_none()).unwrap_or(u64::MAX))
                })
            } else {
                None
            };
            if let Some(ahead) = &ahead {
                use crate::texture::ahead::Taken;
                let (Taken::New(job) | Taken::Known(job)) = ahead;
                rest(3, || {
                    if let (Some(handle), Some(key)) = (heap.handle(index), upload_key) {
                        host.texture_slot_show_ahead(job, index, handle, key);
                    }
                    if let Taken::New(job) = ahead {
                        crate::texture::ahead::send(job);
                    }
                });
            }
            if ahead.is_none() && crate::residency::upload_refused() {
                served = false;
                break;
            }
            let late = late && ahead.is_none();
            let _ = crate::residency::take_staging_deferred();
            if let Some(view) = &view
                && ahead.is_none()
            {
                crate::texture::PICKING.set(Some(there.filter(|_| partly.is_none()).unwrap_or(u64::MAX)));
                timed(3, || readable(list, sampled.kind, view));
                crate::texture::PICKING.set(None);
            }
            if ahead.is_none()
                && (crate::residency::take_staging_deferred() || crate::residency::upload_refused())
            {
                served = false;
                break;
            }
            if let (Some(sync), Some(key), Some(handle)) = (sync.as_deref_mut(), bake_key, heap.handle(index)) {
                if let Some(copy) = crate::resource::host_copy(resource) {
                    sync.keep.push(copy);
                }
                sync.publish.push((index, handle, key));
            }
            if moved && let (Some(handle), Some(key)) = (heap.handle(index), upload_key) {
                crate::resource::PARK_CHECK[crate::resource::CHECK_DEFERRED].fetch_add(1, Ordering::Relaxed);
                shown(2, || host.texture_slot_flip_moved(list, index, handle, key));
            } else if shows_other && let (Some(handle), Some(key)) = (heap.handle(index), upload_key) {
                shown(2, || host.texture_slot_flip(list, index, handle, key));
            }
            if late && let (Some(handle), Some(key)) = (heap.handle(index), upload_key) {
                shown(1, || host.texture_slot_show_after(list, index, handle, key));
            }
            #[cfg(feature = "diagnostics")]
            if crate::book::on()
                && let Some(texture) = texture.filter(|t| crate::pool::fresh(t))
            {
                use windows::core::Interface;
                let raw = texture.as_raw() as usize;
                let asked = crate::host::submissions();
                list.defer_host(move || {
                    let (started, finished) = crate::host::submissions();
                    crate::book::note(raw, || {
                        format!(
                            "; upload for slot {index} recorded at submissions {asked:?}, sent as submission {started} (finished {finished}) at {:.3} s",
                            crate::host::now_ms() as f64 / 1e3
                        )
                    });
                });
            }
            static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !GONE.load(Ordering::Relaxed)
                && let Some(why) = rest(6, crate::descriptor::host::device_removed)
            {
                GONE.store(true, Ordering::Relaxed);
                let text: String = format!("{view:?}").chars().take(300).collect();
                tracing::error!(why, slot = index, "the host device went while textures picked by index were made ready; last: {text}");
                crate::host::log_removal_context();
                return false;
            }
            let (bytes, whole) = rest(5, || crate::texture::staged(resource, there.is_none())).unwrap_or((0, true));
            let again = match partly {
                Some(mapped) => Some((frame + 1, mapped)),
                None => (!whole).then_some((frame + 120, 0)),
            };
            if again.is_some() {
                HEAP_TEXTURES_PARTLY[1].fetch_add(1, Ordering::Relaxed);
            }
            if tabled {
                HEAP_TEXTURES_TABLED.fetch_add(1, Ordering::Relaxed);
                outcome(slot_outcome::TABLED);
                tells.tell(index, write, Told::Done(again));
                continue;
            }
            outcome(if ahead.is_some() { slot_outcome::AHEAD } else { slot_outcome::LISTED });
            let staged_fingerprint = rest(2, || {
                let memory = if again.is_none() && heap_recheck() { crate::texture::staged_memory(resource) } else { None };
                memory.map(|(at, len)| (at, len, crate::texture::fingerprint(at, len)))
            });
            rest(6, || crate::texture::unstage(resource));
            SPENT.fetch_add(bytes, Ordering::Relaxed);
            since_asked += bytes;
            if first_upload || (room && since_asked >= 32 << 20) {
                since_asked = 0;
                (memory, room) = rest(6, || {
                    let current = crate::host::host().and_then(|h| h.video_memory());
                    (current, crate::resource::room(current))
                });
                if crate::pool::park_on() {
                    crate::pool::park_card_room(room, memory);
                }
            }
            HEAP_TEXTURE_BYTES.fetch_add(bytes, Ordering::Relaxed);
            HEAP_TEXTURES.fetch_add(1, Ordering::Relaxed);
            tells.tell(index, write, match staged_fingerprint {
                Some((at, len, print)) => {
                    let (wait, looks) = first_look(at, again_in, looks_next);
                    Told::Recheck(frame + wait, (at, len), print, looks, frame)
                }
                None => Told::Done(again),
            });
        }
        tells.flush();
        if let Some(mut slot_claims) = slot_claims.take() {
            slot_claims.release();
            crate::texture::claim::PASSED.fetch_add(slot_claims.passed, Ordering::Relaxed);
        }
        if sync.is_none() && baking && served {
            BAKE_SERVED.store(host.texture_news().0 + 1, Ordering::Relaxed);
        }
        let took = began.elapsed().as_nanos() as u64;
        HEAP_TEXTURE_NANOS[4].fetch_add(took, Ordering::Relaxed);
        HEAP_TEXTURE_PASSES[3 + kind].fetch_add(took, Ordering::Relaxed);
        if crate::bench::on() {
            TEX_PASS[0].fetch_add(before_loop.saturating_add(took), Ordering::Relaxed);
            TEX_PASS[1].fetch_add(1, Ordering::Relaxed);
        }
        if frame_pass && texspk_pass_ms().is_some() {
            PASS_FRAME_NANOS.fetch_add(took, Ordering::Relaxed);
        }
        served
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
                    Root::View(a) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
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

    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, flags: u32) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            crate::pipeline::note_drop(self.pipeline as This);
            return;
        }
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            SKIPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_why("a stage of the ray-tracing structure builder, which is off".to_owned());
                self.list_dropped_roots([x, y, z]);
            }
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            once!(
                pipeline = format_args!("{:#x}", self.pipeline),
                "a dispatch without a host pipeline dropped"
            );
            not_run(self.pipeline as This);
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                self.list_dropped_roots([x, y, z]);
            }
            return;
        };
        if !p.compute {
            once!("a dispatch with a graphics pipeline");
            return;
        }
        if self.sky_miss_left_out(p) {
            return;
        }
        if !self.bind(list, p, true) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            if crate::pipeline::is_builder(self.pipeline as This) {
                crate::pipeline::builder_rests("one of its dispatches could not be bound");
            }
            return;
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_builder(self.pipeline as This) {
            crate::capture::op(list as *const _ as usize, || format!("builder {}", p.name));
            self.list_dropped_roots([x, y, z]);
        }
        let size = (flags & THREAD_DIMENSIONS != 0 && thread_dimensions())
            .then(|| p.stages.first().and_then(|s| s.translated().threads))
            .flatten();
        let threads = [x, y, z];
        let [x, y, z] = size.map_or(threads, |size| dispatch_groups(threads, size));
        if size.is_some() {
            if !crate::pipeline::is_builder(self.pipeline as This) {
                once!(pipeline = p.name, "a dispatch counted in threads that is not the structure builder's");
            }
            if let Some((param, word)) = compute_word(p, leila_shader::emit::USER_DISPATCH_THREADS_X) {
                unsafe { list.list.SetComputeRoot32BitConstant(param, threads[0], word) };
            }
        }
        note_defrag(p, Some(u64::from(x) * u64::from(y) * u64::from(z)));
        #[cfg(windows)]
        if crate::hwrt::requested()
            && let Some(s) = p.stages.first()
        {
            crate::hwrt::note_dispatch(&s.translated().host.ray_queries);
        }
        unsafe { list.list.Dispatch(x, y, z) };
        if crate::barstat::on() {
            let access = self.barstat_access(p, true);
            self.bar.dispatch(access, false);
        }
        self.buffers_written();
        DISPATCHED.fetch_add(1, Ordering::Relaxed);
        if let Some(role) = p.stages.first().and_then(|s| s.shader.ambient)
            && crate::ambient::on(role)
            && ![x, y, z].contains(&0)
            && self.ambient(list, p, role)
        {
            self.host_pipeline = 0;
            self.host_roots[1] = 0;
        }
        self.finish_depth_writes(list);
    }

    fn miss_layer(&self, p: &HostPipeline) -> u32 {
        p.stages
            .first()
            .map(|s| s.translated())
            .and_then(|t| t.used.iter().find(|u| u.root == RootType::Constants))
            .and_then(|u| match self.roots_ref(true).get(usize::from(u.slot)) {
                Some(Root::Constants(c)) => c.first().copied(),
                _ => None,
            })
            .unwrap_or(u32::MAX)
    }

    fn sky_miss_left_out(&self, p: &HostPipeline) -> bool {
        static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
        p.stages.first().and_then(|s| s.shader.ambient) == Some(crate::ambient::Role::Miss)
            && self.miss_layer(p) == crate::ambient::MISS_OPAQUE
            && !ASKED
                .get_or_init(|| std::env::var_os("LEILA_RAYMISS_KEEP").map(|v| v != "0"))
                .unwrap_or_else(crate::pipeline::rays_found)
    }

    fn ambient(&self, list: &HostList, p: &HostPipeline, role: crate::ambient::Role) -> bool {
        use crate::ambient::{AIR, ALPHA, DEPTH, LIGHT, MISS_DEPTH, MISS_LIGHT, MissNote, RADIANCE, Role, Views};
        let Some(t) = p.stages.first().map(|s| s.translated()) else {
            return false;
        };
        let layer = match role {
            Role::Miss => self.miss_layer(p),
            _ => 0,
        };
        let alpha_too = !std::env::var("LEILA_AMBIENT_SPECULAR_ALPHA").is_ok_and(|v| v.trim() == "0");
        if role == Role::Miss
            && !(layer == crate::ambient::MISS_OPAQUE || (alpha_too && layer == crate::ambient::MISS_ALPHA))
        {
            crate::ambient::note_miss(MissNote::Water);
            return false;
        }
        let Some(heap) = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This).host()).flatten()
        else {
            return false;
        };
        let found_views: std::cell::RefCell<Vec<(u64, usize)>> = std::cell::RefCell::default();
        let entry = |kind: ResourceType, (slot, offset): (u8, u32)| {
            t.used.iter().find(|u| {
                u.kind == kind && u.root == RootType::Table && (u.slot, u.table_offset_dwords) == (slot, offset)
            })?;
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return None;
            };
            let view = crate::descriptor::view(table + u64::from(offset) * 4)?;
            let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
            let resource = match view {
                View::Shader(r, _) | View::Unordered(r, ..) => r,
                _ => return None,
            };
            let start = match self.ambient_tables.iter().find(|m| m.0 == slot) {
                Some(m) => m.1,
                None => self.user_value(true, slot, RootType::Table, 0),
            };
            let host = crate::resource::host_resource(resource as This)?;
            let desc = unsafe { host.GetDesc() };
            let handle = heap.gpu_handle((start + offset * 4) / 32);
            if kind == ResourceType::Srv {
                found_views.borrow_mut().push((handle.ptr, resource));
            }
            Some((desc, handle))
        };
        let at = match role {
            Role::Resolve => LIGHT,
            Role::Radiance => RADIANCE,
            Role::Air => AIR,
            Role::Alpha => ALPHA,
            Role::Miss => MISS_LIGHT,
        };
        fn stencil_view(view: Option<View>) -> bool {
            let view = view.map(|v| crate::descriptor::host::placed_texture(&v).unwrap_or(v));
            match view {
                Some(View::Shader(_, Some(d))) => {
                    matches!(crate::resource::pc_format(d[0]), 22 | 47) || (d[1] == 4 && d[6] == 1)
                }
                _ => false,
            }
        }
        let stencil_at = |(slot, offset): (u8, u32)| {
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(slot)) else {
                return false;
            };
            stencil_view(crate::descriptor::view(table + u64::from(offset) * 4))
        };
        let depth_like = |d: &D3D12_RESOURCE_DESC| {
            use windows::Win32::Graphics::Dxgi::Common::{
                DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                DXGI_FORMAT_R24G8_TYPELESS, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
            };
            d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && matches!(
                    d.Format,
                    DXGI_FORMAT_R32_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT
                        | DXGI_FORMAT_R32G8X24_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                        | DXGI_FORMAT_R24G8_TYPELESS
                        | DXGI_FORMAT_D24_UNORM_S8_UINT
                )
        };
        let scan = |kind: ResourceType, fits: &dyn Fn(&D3D12_RESOURCE_DESC) -> bool| {
            t.used
                .iter()
                .filter(|u| u.kind == kind && u.root == RootType::Table)
                .filter(|u| kind != ResourceType::Srv || !stencil_at((u.slot, u.table_offset_dwords)))
                .filter_map(|u| entry(kind, (u.slot, u.table_offset_dwords)))
                .find(|(desc, _)| fits(desc))
        };
        let image = match role {
            Role::Miss => entry(ResourceType::Uav, at).or_else(|| {
                scan(ResourceType::Uav, &|d| {
                    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.Format.0 == 26
                })
            }),
            _ => entry(ResourceType::Uav, at),
        };
        let neutral_view = || {
            let Some(Root::Table(table)) = self.roots_ref(true).get(usize::from(at.0)) else { return false };
            let Some(view) = crate::descriptor::view(table + u64::from(at.1) * 4) else { return false };
            match crate::descriptor::host::placed_texture(&view).unwrap_or(view) {
                View::Unordered(_, _, words) => crate::ambient::neutral_uav(words.as_ref()),
                _ => false,
            }
        };
        if role == Role::Resolve && crate::ambient::neutral_level().is_some() && neutral_view()
            && let Some((desc, handle)) = image.as_ref()
            && crate::ambient::neutral_after(list, role, desc, *handle)
        {
            return true;
        }
        let usual_depth = |at: (u8, u32)| {
            if stencil_at(at) {
                static STENCIL: AtomicU64 = AtomicU64::new(0);
                if STENCIL.fetch_add(1, Ordering::Relaxed) == 0 {
                    tracing::info!(?role, ?at, "stand-in: the depth place names a stencil plane; another depth view of the tables is taken (counted once)");
                }
                None
            } else {
                entry(ResourceType::Srv, at)
            }
        };
        let depth = match role {
            Role::Resolve => usual_depth(DEPTH).or_else(|| {
                let size = image.as_ref().map(|(d, _)| (d.Width, d.Height));
                scan(ResourceType::Srv, &|d| depth_like(d) && size == Some((d.Width, d.Height)))
            }),
            Role::Miss => usual_depth(MISS_DEPTH)
                .filter(|(d, _)| {
                    image.as_ref().is_some_and(|(i, _)| {
                        d.Width.abs_diff(i.Width * 2) <= 1 && u64::from(d.Height).abs_diff(u64::from(i.Height) * 2) <= 1
                    })
                })
                .or_else(|| {
                let half = image.as_ref().map(|(d, _)| (d.Width, d.Height));
                scan(ResourceType::Srv, &|d| {
                    use windows::Win32::Graphics::Dxgi::Common::{
                        DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_TYPELESS,
                        DXGI_FORMAT_R32G8X24_TYPELESS,
                    };
                    depth_like(d)
                        && matches!(
                            d.Format,
                            DXGI_FORMAT_R32_TYPELESS
                                | DXGI_FORMAT_D32_FLOAT
                                | DXGI_FORMAT_R32G8X24_TYPELESS
                                | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                        )
                        && half.is_some_and(|(w, h)| {
                            d.Width.abs_diff(w * 2) <= 1 && u64::from(d.Height).abs_diff(u64::from(h) * 2) <= 1
                        })
                })
            })
            .or_else(|| {
                use windows::Win32::Graphics::Dxgi::Common::{
                    DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_TYPELESS,
                    DXGI_FORMAT_R32G8X24_TYPELESS,
                };
                let (w, h) = image.as_ref().map(|(d, _)| (d.Width, d.Height))?;
                let Some(Root::Table(table)) = self.roots_ref(true).first() else { return None };
                let start = match self.ambient_tables.iter().find(|m| m.0 == 0) {
                    Some(m) => m.1,
                    None => self.user_value(true, 0, RootType::Table, 0),
                };
                let mut plain = None;
                for offset in (0..1600u32).step_by(8) {
                    let Some(view) = crate::descriptor::view(table + u64::from(offset) * 4) else { continue };
                    if stencil_view(Some(view.clone())) {
                        continue;
                    }
                    let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
                    let View::Shader(resource, _) = view else { continue };
                    let Some(host) = crate::resource::host_resource(resource as This) else { continue };
                    let d = unsafe { host.GetDesc() };
                    let fits = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                        && d.Width.abs_diff(w * 2) <= 1
                        && u64::from(d.Height).abs_diff(u64::from(h) * 2) <= 1;
                    if !fits {
                        continue;
                    }
                    let found = (d, heap.gpu_handle((start + offset * 4) / 32));
                    found_views.borrow_mut().push((found.1.ptr, resource));
                    match d.Format {
                        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => {
                            static WIDE: AtomicU64 = AtomicU64::new(0);
                            if WIDE.fetch_add(1, Ordering::Relaxed) == 0 {
                                tracing::info!(offset, "reflections stand-in: the picture's depth taken from the frame's table, a place the miss program does not read (counted once)");
                            }
                            return Some(found);
                        }
                        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT if plain.is_none() => plain = Some(found),
                        _ => {}
                    }
                }
                plain
            }),
            Role::Radiance | Role::Air | Role::Alpha => image,
        };
        let without_depth = |of: &D3D12_RESOURCE_DESC, image: D3D12_GPU_DESCRIPTOR_HANDLE| {
            role == Role::Miss
                && of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && of.Format.0 == 26
                && crate::ambient::without_depth(list, &Views {
                    image,
                    depth: image,
                    size: [of.Width as u32, of.Height],
                    slices: 1,
                    depth_size: [of.Width as u32, of.Height],
                })
        };
        let (Some((of, image)), Some((seen, depth))) = (image, depth) else {
            once!(?role, "no stand-in for the indirect light: other tables");
            let bound = image.is_some_and(|(of, image)| without_depth(&of, image));
            if role == Role::Miss {
                crate::ambient::note_miss(if bound { MissNote::Bound } else { MissNote::NotReady });
                static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
                let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                if seen.len() < 16 && !seen.contains(&p.name) {
                    seen.push(p.name.clone());
                    let held: Vec<String> = t
                        .used
                        .iter()
                        .filter(|u| u.root == RootType::Table && matches!(u.kind, ResourceType::Uav | ResourceType::Srv))
                        .map(|u| {
                            let at = (u.slot, u.table_offset_dwords);
                            match entry(u.kind, at) {
                                Some((d, _)) => format!(
                                    "{:?}{:?} {}x{} f{} dim{}{}",
                                    u.kind,
                                    at,
                                    d.Width,
                                    d.Height,
                                    d.Format.0,
                                    d.Dimension.0,
                                    if stencil_at(at) { " stencil" } else { "" }
                                ),
                                None => format!("{:?}{:?} -", u.kind, at),
                            }
                        })
                        .collect();
                    tracing::info!(program = %p.name, tables = %held.join("; "), "reflections stand-in: a miss program whose rays' image or depth was not found");
                }
            }
            return bound;
        };
        let format = if role == Role::Resolve { 42 } else { 26 };
        let volume = of.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        let sizes = match role {
            Role::Miss => {
                use windows::Win32::Graphics::Dxgi::Common::{
                    DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R32_FLOAT,
                    DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS,
                };
                matches!(
                    seen.Format,
                    DXGI_FORMAT_R32_TYPELESS
                        | DXGI_FORMAT_R32_FLOAT
                        | DXGI_FORMAT_D32_FLOAT
                        | DXGI_FORMAT_R32G8X24_TYPELESS
                        | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                ) && seen.Width >= of.Width
                    && seen.Height >= of.Height
                    && seen.Width <= of.Width * 4
            }
            _ => (seen.Width, seen.Height) == (of.Width, of.Height),
        };
        if of.Format.0 != format || !sizes || volume != matches!(role, Role::Air | Role::Alpha) {
            once!(?role, format = of.Format.0, "no stand-in for the indirect light: another image");
            if without_depth(&of, image) {
                crate::ambient::note_miss(MissNote::Bound);
                return true;
            }
            if role == Role::Miss {
                crate::ambient::note_miss(MissNote::NotReady);
            }
            return false;
        }
        let depth_title = found_views.borrow().iter().find(|(h, _)| *h == depth.ptr).map(|&(_, r)| r);
        if let Some(resource) = depth_title {
            let state = if seen.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) {
                DEPTH_READ | SHADER_RESOURCE
            } else {
                SHADER_RESOURCE
            };
            if !list.layer_may_read(resource as This, crate::alias_rt::Site::Ambient) {
                return false;
            }
            crate::alias_rt::layer(crate::alias_rt::Site::Ambient, || {
                crate::list::ensure_state(list, resource as This, state);
            });
        }
        let ran = crate::ambient::after(list, role, &Views {
            image,
            depth,
            size: [of.Width as u32, of.Height],
            slices: u32::from(of.DepthOrArraySize),
            depth_size: [seen.Width as u32, seen.Height],
        });
        if ran && role == Role::Miss {
            crate::ambient::note_miss(MissNote::Ran(layer));
        }
        ran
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
            for (&RootViewBinding { slot, .. }, is_cbv) in stage
                .root_cbvs
                .iter()
                .map(|b| (b, true))
                .chain(stage.root_srvs.iter().chain(&stage.root_uavs).map(|b| (b, false)))
            {
                if let Some(Root::View(address)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = if is_cbv {
                        match crate::shadow::find_root_cbv(*address) {
                            Some(crate::shadow::RootCbv::Shadow(s)) => Some((s.gpu(*address), s.left(*address))),
                            _ => None,
                        }
                    } else {
                        crate::shadow::find(*address, 1).map(|s| (s.gpu(*address), s.left(*address)))
                    };
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        if !compute && !list_slots().is_empty() {
            text.push_str(&self.slots_text());
        }
        text
    }

    #[cfg(feature = "diagnostics")]
    fn slots_text(&self) -> String {
        use std::fmt::Write;
        const MATERIALS: u32 = 160;
        const GLOBAL: u32 = 688;
        const DRAW_CONSTANTS: u32 = 56;
        let wanted = list_slots();
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return String::new();
        };
        let Some(stage) = p.stages.iter().find(|s| wanted.iter().any(|w| s.shader.hash.starts_with(w.as_str())))
        else {
            return String::new();
        };
        let Some(heap) = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())
        else {
            return String::new();
        };
        let t = stage.translated();
        let mut text = String::new();
        let entry = |slot: u8, dwords: u32| -> Option<View> {
            let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(slot)) else {
                return None;
            };
            crate::descriptor::view(table + u64::from(dwords) * 4)
        };
        let mut material = None;
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let label = format!("s{}+{}", u.slot, u.table_offset_dwords);
            let Some(view) = entry(u.slot, u.table_offset_dwords) else {
                let _ = write!(text, "\n    ~table {label} no view");
                continue;
            };
            let range = match &view {
                View::Constant(address, size) => Some((*address, u64::from(*size))),
                other => crate::descriptor::host::buffer_range(other),
            };
            match range {
                Some((address, len)) if len <= 2048 => {
                    Self::slot_words(&mut text, heap, &label, address, len as usize);
                    if u.slot == 1 && u.table_offset_dwords == DRAW_CONSTANTS && len >= 0x20 {
                        let mut word = [0u8; 4];
                        if crate::host::read_into((address + 0x1c) as *const u8, &mut word) {
                            material = Some(u32::from_le_bytes(word));
                        }
                    }
                }
                Some(_) => {}
                None => {
                    let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                        continue;
                    };
                    match heap.index(table + u64::from(u.table_offset_dwords) * 4) {
                        Some(index) => text.push_str(&Self::slot_line(heap, &format!("table:{label}"), 0, index)),
                        None => {
                            let _ = write!(text, "\n    ~table {label} title=[{}]", view_state(Some(&view)));
                        }
                    }
                }
            }
        }
        let uses = |slot: u8, dwords: u32| {
            t.used.iter().any(|u| u.root == RootType::Table && u.slot == slot && u.table_offset_dwords == dwords)
        };
        if let Some(at) = material
            && uses(0, MATERIALS)
            && let Some((base, len)) = entry(0, MATERIALS).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            let at = u64::from(at);
            let _ = write!(text, "\n    ~material record at {at:#x} of the buffer at {base:#x} bytes {len}");
            if at + 64 <= len {
                Self::slot_words(&mut text, heap, "M", base + at, 64);
            }
            if at + 1936 + 512 <= len {
                Self::slot_words(&mut text, heap, "M+1936", base + at + 1936, 512);
            }
        }
        if uses(0, GLOBAL)
            && let Some(slot) = t.used.iter().find(|u| u.root == RootType::Constants).map(|u| u.slot)
            && let Some(Root::Constants(words)) = self.roots_ref(false).get(usize::from(slot))
            && let Some(&at) = words.get(1)
            && let Some((base, len)) = entry(0, GLOBAL).as_ref().and_then(crate::descriptor::host::buffer_range)
        {
            let at = u64::from(at);
            let _ = write!(text, "\n    ~root constants {words:08x?}: record at {at:#x} of the buffer at {base:#x} bytes {len}");
            if at + 64 <= len {
                Self::slot_words(&mut text, heap, "G", base + at, 64);
            }
        }
        text
    }

    #[cfg(feature = "diagnostics")]
    fn slot_words(text: &mut String, heap: &crate::descriptor::Heap, label: &str, address: u64, len: usize) {
        use std::fmt::Write;
        let mut bytes = vec![0u8; len.min(512) & !3];
        if bytes.is_empty() || !crate::host::read_into(address as *const u8, &mut bytes) {
            let _ = write!(text, "\n    ~raw {label} at {address:#x} bytes {len}: unreadable");
            return;
        }
        let words: Vec<u32> =
            bytes.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let _ = write!(text, "\n    ~raw {label} at {address:#x} bytes {len}:");
        for w in &words {
            let _ = write!(text, " {w:08x}");
        }
        for (i, &index) in words.iter().enumerate() {
            let names = index != 0
                && heap
                    .handle(index)
                    .and_then(crate::descriptor::view)
                    .as_ref()
                    .is_some_and(crate::descriptor::host::is_texture_view);
            if names {
                text.push_str(&Self::slot_line(heap, label, i * 4, index));
            }
        }
    }

    #[cfg(feature = "diagnostics")]
    fn slot_line(heap: &crate::descriptor::Heap, from: &str, at: usize, index: u32) -> String {
        let title = heap.handle(index).and_then(crate::descriptor::view);
        let host: String = heap
            .host()
            .and_then(|h| h.describe_slot(index))
            .unwrap_or_else(|| "none".into())
            .chars()
            .take(90)
            .collect();
        let queue = match heap.host() {
            Some(h) => h.texture_slot_state(index, crate::frame::current()),
            None => "no host heap".into(),
        };
        format!(
            "\n    ~slot from={from}+{at:#x} slot={index} title=[{}] host=[{host}] queue=[{queue}]",
            view_state(title.as_ref())
        )
    }

    fn mesh_scissor(&mut self, list: &HostList, on: bool) {
        if mesh_test() != 2 {
            return;
        }
        if on {
            let one = clamp_scissor(RECT { left: 0, top: 0, right: 1, bottom: 1 }, self.target_bounds);
            self.host_scissors.clear();
            crate::draw::scissors(list, &vec![one; self.scissors.len().max(1)]);
        } else {
            self.sync_scissors(list, true);
        }
    }

    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, groups: [u32; 3]) {
        self.window = None;
        let grid = direct_mesh_grid(groups);
        if grid.map(|(dims, _)| dims) != Some(groups) {
            once!(?groups, "mesh dispatch exceeds D3D12 grid limits");
        }
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", groups[0], 0);
        let ran = if let Some(([x, y, z], _total)) = grid
            && mesh_test() != 1
            && mesh_kept(self.pipeline)
            && self.prepare_for(list, false, true)
        {
            match list.list.cast::<ID3D12GraphicsCommandList6>() {
                Ok(l6) => {
                    #[cfg(feature = "diagnostics")]
                    list.note_op(|| self.op_text(format!("mesh {x}x{y}x{z}"), false));
                    self.mesh_scissor(list, true);
                    #[cfg(feature = "diagnostics")]
                    if let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) {
                        list.ran_indirect(p.pso.as_raw() as usize, &p.name, crate::host::indirects::DIRECT, _total, &self.user);
                    }
                    unsafe { l6.DispatchMesh(x, y, z) };
                    self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
                    self.mesh_scissor(list, false);
                    self.finish_depth_writes(list);
                    DRAWN.fetch_add(1, Ordering::Relaxed);
                    true
                }
                Err(_) => false,
            }
        } else {
            false
        };
        if !ran {
            list.taint_queries();
            not_run(self.pipeline as This);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    fn walls_census(&self, p: &HostPipeline, compute: bool) {
        const CULL: [(&str, &str); 9] = [
            ("55679a0547649d0b", "tree"),
            ("89d08e561897d4e5", "tree_imposter"),
            ("9209777e8face9dd", "grass"),
            ("17af15c4015cb4b6", "prop"),
            ("fdd56d97a806bcca", "prop_nocull"),
            ("42f717f1b4d18e94", "simple"),
            ("1c4b3c0547e3e6fa", "slod"),
            ("9146291b38ea9ce1", "meshlet_args"),
            ("42683eebec081520", "depth_pyramid_cpu_occlusion"),
        ];
        type Census = (u64, std::collections::BTreeMap<[i32; 4], u32>, [u32; 9]);
        static CENSUS: std::sync::Mutex<Census> =
            std::sync::Mutex::new((u64::MAX, std::collections::BTreeMap::new(), [0; 9]));
        let frame = crate::frame::current();
        let mut census = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
        if census.0 != frame {
            let draws: u32 = census.1.values().sum();
            if draws > 0 {
                let mut rects: Vec<([i32; 4], u32)> = census.1.iter().map(|(r, n)| (*r, *n)).collect();
                rects.sort_unstable_by_key(|r| std::cmp::Reverse(r.1));
                let scissors: Vec<String> = rects
                    .iter()
                    .take(5)
                    .map(|(r, n)| format!("{} {} {} {} x{n}", r[0], r[1], r[2], r[3]))
                    .collect();
                let counts = census.2;
                let culling: Vec<String> = CULL
                    .iter()
                    .zip(counts)
                    .filter(|(_, n)| *n > 0)
                    .map(|(c, n)| format!("{}={n}", c.1))
                    .collect();
                tracing::info!(
                    frame = census.0,
                    main_pass_draws = draws,
                    rectangles = rects.len(),
                    scissors = ?scissors,
                    culling = ?culling,
                    "walls trace: the frame's main pass by scissor rectangle, and its culling dispatches"
                );
            }
            census.0 = frame;
            census.1.clear();
            census.2 = [0; 9];
        }
        if compute {
            for (i, c) in CULL.iter().enumerate() {
                if p.stages.iter().any(|s| s.shader.hash.as_str() == c.0) {
                    census.2[i] += 1;
                }
            }
        } else if self.targets.iter().filter(|&&t| t != 0).count() >= 4 {
            let r = self.scissors.first().map_or([0; 4], |r| [r.left, r.top, r.right, r.bottom]);
            *census.1.entry(r).or_insert(0) += 1;
        }
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    fn table_entry(
        &self,
        list: &HostList,
        u: &UsedResource,
        compute: bool,
        flusher: &mut Option<crate::descriptor::host::QueueFlusher<'static>>,
    ) {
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
        crate::copystat::add(crate::copystat::C::TableEntries, 1);
        let key: Option<SameEntry> = (table_same() && u.kind != ResourceType::Uav).then(|| {
            let record = unsafe { (handle as *const [u64; 4]).read_unaligned() };
            (handle, std::ptr::from_ref(heap) as usize, u.kind, record, TESTED_DEPTH.get().0)
        });
        if let Some(key) = &key {
            let epoch = list.epoch();
            let known = SAME_ENTRIES.with_borrow(|cache| cache.get(epoch, key));
            if let Some(depth) = known {
                if depth {
                    TESTED_DEPTH.set((key.4, true));
                }
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::TableEntriesSame, 1);
                return;
            }
        }
        let depth_before = TESTED_DEPTH.get();
        if key.is_some() {
            TESTED_DEPTH.set((depth_before.0, false));
        }
        if !flusher.as_ref().is_some_and(|f| f.same_host(host)) {
            *flusher = Some(crate::descriptor::host::QueueFlusher::new(host));
        }
        let batch = flusher.as_mut().expect("flusher initialized");
        if let Some((mut view, mut already_tabled)) = batch.mirror_tabled(index, handle) {
            if host.shows_taken_over(index) {
                host.make_again(index);
                match batch.mirror_tabled(index, handle) {
                    Some((again, tabled)) => {
                        view = again;
                        already_tabled = tabled;
                    }
                    None => return,
                }
                crate::shadow::GROWN[2].fetch_add(1, Ordering::Relaxed);
            }
            crate::alias_rt::in_slot(index, || readable(list, u.kind, &view));
            if !already_tabled {
                if crate::descriptor::host::is_texture_view(&view) {
                    host.texture_slot_tabled(index, true);
                } else {
                    host.slot_tabled(index);
                }
            }
            if let Some(key) = key {
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((depth_before.0, depth_before.1 || depth));
                let epoch = list.epoch();
                SAME_ENTRIES.with_borrow_mut(|cache| {
                    cache.insert(epoch, key, depth);
                });
            }
        } else if key.is_some() {
            TESTED_DEPTH.set(depth_before);
        }
    }

    pub(crate) fn tables(
        &mut self,
        list: &HostList,
        plan: &TablePlan,
        compute: bool,
    ) -> Few<(u8, u32), 16> {
        #[cfg(feature = "diagnostics")]
        let mut mark = crate::copystat::stage_mark();
        let mut fresh = [0u64; 4];
        let selected_slot = |mask: &[u64; 4], slot: u8| mask[usize::from(slot / 64)] & (1u64 << (slot % 64)) != 0;
        for group in &plan.groups {
            let slot = group.slot;
            let cbvs_fresh = group.has_cbv
                && !(crate::heap_twin::cbv_direct()
                    && matches!(self.roots_ref(compute).get(usize::from(slot)), Some(&Root::Table(table)) if cbvs_direct(group, table)));
            let needs_snapshot = cbvs_fresh
                || match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::Table(table)) => self.heap_of(table).is_some_and(|heap| {
                        heap.host()
                            .is_some_and(|host| group.needs_snapshot(heap, host.count(), table))
                    }),
                    _ => false,
                };
            if needs_snapshot {
                fresh[usize::from(slot / 64)] |= 1u64 << (slot % 64);
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::stage("tables.check", &mut mark);
        {
            let mut flusher: Option<crate::descriptor::host::QueueFlusher<'static>> = None;
            for &(g, e) in &plan.direct {
                let group = &plan.groups[g];
                if !selected_slot(&fresh, group.slot) {
                    self.table_entry(list, &group.entries[e], compute, &mut flusher);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::stage("tables.direct", &mut mark);
        let mut made = Few::default();
        for group in &plan.groups {
            let slot = group.slot;
            if !selected_slot(&fresh, slot) {
                continue;
            }
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            let entries = &group.entries;
            let Some(heap) = self.heap_of(table) else {
                continue;
            };
            if heap.samplers() || (table - heap.start) % 32 != 0 {
                continue;
            }
            let Some(host) = heap.host() else {
                continue;
            };
            let mut selected: Few<u32, 16> = Few::default();
            for index in &group.indexed {
                let constant = self.user_value(
                    compute,
                    index.constant_slot,
                    RootType::Constants,
                    index.constant_dword,
                );
                selected.push(index.byte_offset.wrapping_add(constant << index.shift) / 32);
            }
            if selected.len() > 1 {
                selected.sort_unstable();
                selected.dedup();
            }
            let n = (group.max_dword / 8).max(selected.last().copied().unwrap_or(0)) + 1;
            let last = table.checked_add(u64::from(n - 1) * 32);
            if n > crate::descriptor::host::DYNAMIC
                || last.and_then(|handle| heap.index(handle)).is_none()
            {
                once!(slot, n, "fresh descriptor table exceeds the available span");
                continue;
            }
            let key = {
                let mut h = RecordHash::default();
                for k in 0..n {
                    let at = table + u64::from(k) * 32;
                    h.add(unsafe { (at as *const [u32; 3]).read_unaligned() });
                }
                (table, n, h.0)
            };
            let reader = ReadyReader {
                plan: std::ptr::from_ref(plan) as usize,
                tested_depth: TESTED_DEPTH.get().0,
                direct_len: plan.direct.len() as u32,
                stores: STORES.get(),
                depth: false,
            };
            let heap_key = (std::ptr::from_ref(heap) as usize, key);
            if shared_tables()
                && !self.fresh_tables.contains_key(&key)
                && let Some(first) = SharedTables::find(heap_key, host.id())
            {
                self.shared.push((heap_key.0, host.id(), first));
                self.fresh_tables.insert(key, FreshTable { first, epoch: 0, ready: Vec::new() });
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::stage("tables.key", &mut mark);
            if let Some(known) = self.fresh_tables.get_mut(&key) {
                let first = known.first;
                let once = ready_once() && selected.is_empty() && !group.has_uav;
                if once && let Some(depth) = known.find_ready(list.epoch(), &reader) {
                    if depth {
                        TESTED_DEPTH.set((reader.tested_depth, true));
                    }
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::stage("tables.hit", &mut mark);
                    made.push((slot, first * 32));
                    continue;
                }
                let depth_before = TESTED_DEPTH.get();
                TESTED_DEPTH.set((depth_before.0, false));
                for u in entries.iter().filter(|u| u.kind != ResourceType::Cbv) {
                    let handle = table + u64::from(u.table_offset_dwords) * 4;
                    if let Some(view) = crate::descriptor::view(handle) {
                        readable(list, u.kind, &view);
                    }
                }
                for &k in selected.iter() {
                    if group.entry(k).is_some() {
                        continue;
                    }
                    let handle = table + u64::from(k) * 32;
                    if let Some(view) = crate::descriptor::view(handle)
                        && let Some(kind) = view_kind(&view)
                    {
                        readable(list, kind, &view);
                    }
                }
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((depth_before.0, depth_before.1 || depth));
                if once && let Some(known) = self.fresh_tables.get_mut(&key) {
                    known.note_ready(list.epoch(), reader, depth);
                }
                #[cfg(feature = "diagnostics")]
                crate::copystat::stage("tables.hit", &mut mark);
                made.push((slot, first * 32));
                continue;
            }
            let fast_lv = crate::descriptor::host::fast_list_views();
            let use_slab = fast_lv && !shared_tables();
            let mut from_slab = false;
            let first_opt = if use_slab
                && self.dyn_slab.0 == heap_key.0
                && self.dyn_slab.1 == host.id()
                && self.dyn_slab.3 >= n
            {
                let f = self.dyn_slab.2;
                self.dyn_slab.2 += n;
                self.dyn_slab.3 -= n;
                from_slab = true;
                Some(f)
            } else if use_slab && n < 32 {
                const SLAB: u32 = 32;
                if let Some(slab_first) = host.dynamic(SLAB) {
                    self.dynamic.push((heap_key.0, host.id(), slab_first, SLAB));
                    self.dyn_slab = (heap_key.0, host.id(), slab_first + n, SLAB - n);
                    from_slab = true;
                    Some(slab_first)
                } else {
                    host.dynamic(n)
                        .or_else(|| unparked_room(heap_key.0, host, n))
                        .or_else(|| {
                            crate::host::settle_for_fence();
                            host.dynamic(n)
                        })
                }
            } else {
                host.dynamic(n)
                    .or_else(|| unparked_room(heap_key.0, host, n))
                    .or_else(|| {
                        crate::host::settle_for_fence();
                        host.dynamic(n)
                    })
            };
            let Some(first) = first_opt else {
                if shared_tables()
                    && same_tables()
                    && let Some(first) = SharedTables::find_same(heap_key.0, host.id(), n, key.2)
                {
                    #[cfg(feature = "diagnostics")]
                    {
                        crate::copystat::add(crate::copystat::C::FreshSameUsed, 1);
                        crate::copystat::add(crate::copystat::C::FreshSameUsedSlots, u64::from(n));
                    }
                    self.shared.push((heap_key.0, host.id(), first));
                    self.fresh_tables.insert(key, FreshTable { first, epoch: 0, ready: Vec::new() });
                    for u in entries.iter().filter(|u| u.kind != ResourceType::Cbv) {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        if let Some(view) = crate::descriptor::view(handle) {
                            readable(list, u.kind, &view);
                        }
                    }
                    for &k in selected.iter() {
                        if group.entry(k).is_some() {
                            continue;
                        }
                        let handle = table + u64::from(k) * 32;
                        if let Some(view) = crate::descriptor::view(handle)
                            && let Some(kind) = view_kind(&view)
                        {
                            readable(list, kind, &view);
                        }
                    }
                    if let Some(title) = heap.index(table).filter(|first| first + n <= host.count()) {
                        for k in 0..n {
                            let read = group.entry(k).is_some() || selected.binary_search(&k).is_ok();
                            if n <= 64 || group.entry(k).is_some() {
                                host.slot_tabled(title + k);
                            }
                            let at = table + u64::from(k) * 32;
                            if let Some(view) = crate::descriptor::view(at)
                                && crate::descriptor::host::is_texture_view(&view)
                            {
                                host.texture_slot_tabled(title + k, read);
                                if read {
                                    host.mirror_after(list, title + k, at);
                                }
                            }
                        }
                    }
                    made.push((slot, first * 32));
                    continue;
                }
                made.push((slot, u32::MAX));
                continue;
            };
            self.fresh_tables.insert(key, FreshTable { first, epoch: 0, ready: Vec::new() });
            let mut constants = false;
            let title_first = heap.index(table).filter(|first| first + n <= host.count());
            if let Some(title) = title_first {
                for k in (0..n).filter(|&k| n <= 64 || group.entry(k).is_some()) {
                    host.slot_tabled(title + k);
                }
            }
            let list_views = crate::descriptor::host::list_views();
            if self.recording == 0 {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                self.recording = NEXT.fetch_add(1, Ordering::Relaxed);
            }
            let recording = self.recording;
            let card_table = CARD_TABLE.get();
            let mut copy_batch = crate::descriptor::host::CopyBatch::new();
            if fast_lv {
                crate::host::settle();
            }
            let list_epoch = list.epoch();
            for k in 0..n {
                let index = first + k;
                if card_table
                    && group.entry(k).is_some_and(|u| u.kind == ResourceType::Srv)
                    && let Some(view @ View::Placed(false, ..)) = crate::descriptor::view(table + u64::from(k) * 32)
                    && let Some((start, len, element)) = crate::descriptor::host::placed_buffer_bytes(&view)
                    && let Some(shadow) = crate::shadow::find(start, len)
                    && let Some((ring, at)) = list.card_copy(&shadow, start, len, element)
                    && host.placed_copy_at(index, &view, &ring, at)
                {
                    readable(list, ResourceType::Srv, &view);
                    constants = true;
                    continue;
                }
                if list_views
                    && let Some(words) = crate::descriptor::record_at(table + u64::from(k) * 32)
                    && let Some((mut listed, buf_copy)) = host.make_listed_batched(
                        recording,
                        list_epoch,
                        TESTED_DEPTH.get().0,
                        words,
                        index,
                        &mut copy_batch,
                    )
                {
                    let kind = group
                        .entry(k)
                        .map(|u| u.kind)
                        .or_else(|| selected.binary_search(&k).ok().and(listed.kind));
                    let was = (listed.ready, listed.tabled);
                    if let Some(kind) = kind {
                        let tested = TESTED_DEPTH.get();
                        if kind == ResourceType::Srv && listed.ready.0 == list.epoch() && listed.ready.1 == tested.0 {
                            if listed.ready.2 {
                                TESTED_DEPTH.set((tested.0, true));
                            }
                        } else if let Some((shadow, address, len)) = buf_copy {
                            shadow.refresh(list, address, len);
                            if kind == ResourceType::Uav {
                                if STORES.get() || !write_skip() {
                                    shadow.shader_writes(list, address, len, 0);
                                }
                            } else {
                                listed.ready = (list.epoch(), tested.0, false);
                            }
                        } else if let Some(view) = crate::descriptor::host::listed_view(recording, words) {
                            let _ = crate::residency::take_staging_deferred();
                            TESTED_DEPTH.set((tested.0, false));
                            readable(list, kind, &view);
                            let depth = TESTED_DEPTH.get().1;
                            TESTED_DEPTH.set((tested.0, tested.1 || depth));
                            if kind == ResourceType::Srv && !crate::residency::take_staging_deferred() {
                                listed.ready = (list.epoch(), tested.0, depth);
                            }
                        }
                    }
                    if let Some(title) = title_first
                        && listed.texture
                        && (listed.tabled != Some((title + k, kind.is_some()))
                            || (crate::descriptor::host::tabled_reread()
                                && kind.is_some()
                                && host.texture_slot_queued(title + k)))
                    {
                        listed.tabled = Some((title + k, kind.is_some()));
                        host.texture_slot_tabled(title + k, kind.is_some());
                        if kind.is_some() {
                            host.mirror_after(list, title + k, table + u64::from(k) * 32);
                        }
                    }
                    if was != (listed.ready, listed.tabled) {
                        crate::descriptor::host::note_listed(recording, words, listed);
                    }
                    continue;
                }
                let used = group.entry(k);
                match crate::descriptor::view(table + u64::from(k) * 32) {
                    Some(View::Constant(address, size)) => {
                        constants = true;
                        if crate::port_cbv::in_place_on() {
                            match crate::shadow::find(address, u64::from(size)).filter(|s| s.in_place()) {
                                Some(shadow) => {
                                    if host.constant_raw_at(index, &shadow.buffer, shadow.gpu(address), size) {
                                        crate::port_cbv::in_place(size);
                                        continue;
                                    }
                                    crate::port_cbv::copied(false);
                                }
                                None => crate::port_cbv::copied(true),
                            }
                        }
                        if let Some((buffer, gpu)) = list.place_constant(address as usize, size as usize) {
                            host.constant_at(index, &buffer, gpu, size);
                            continue;
                        }
                        let slot = (std::ptr::from_ref(heap) as usize, index);
                        let Some((buffer, gpu)) = list.constants_held(address as *const u8, u64::from(size), slot) else {
                            host.make_null(index);
                            continue;
                        };
                        host.constant_at(index, &buffer, gpu, size);
                    }
                    Some(view) => {
                        let made = host.make_at(index, &view);
                        let kind = used.map(|u| u.kind).or_else(|| {
                            selected.binary_search(&k).ok().and_then(|_| view_kind(&view))
                        });
                        if let Some(kind) = kind {
                            readable(list, kind, &view);
                        }
                        if !made && crate::descriptor::host::is_texture_view(&view) {
                            host.table_slot_unmade(index, &view, kind.is_some());
                        }
                        if let Some(title) = title_first
                            && crate::descriptor::host::is_texture_view(&view)
                        {
                            host.texture_slot_tabled(title + k, kind.is_some());
                            if kind.is_some() {
                                host.mirror_after(list, title + k, table + u64::from(k) * 32);
                            }
                        }
                    }
                    None => {
                        host.make_null(index);
                        if used.is_some() {
                            once!(slot, "a table entry without a view");
                        }
                    }
                }
            }
            copy_batch.flush();
            if shared_tables() && !constants {
                SharedTables::add(heap_key, host.id(), first, n);
                self.shared.push((heap_key.0, host.id(), first));
            } else if !from_slab {
                self.dynamic.push((heap_key.0, host.id(), first, n));
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::stage("tables.new", &mut mark);
            made.push((slot, first * 32));
        }
        made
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
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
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

    fn record_framegen_camera(&self, list: &HostList) {
        if !crate::streamline::fsr::ml_active() {
            return;
        }
        let Some(pipeline) = crate::pipeline::host_pipeline(self.pipeline as This) else { return };
        if !pipeline.stages.iter().any(|stage| stage.shader.hash == "4adcfeaa24ae6450")
            || !pipeline.stages.iter().any(|stage| stage.shader.hash == "9ab96b7a002d6ac8")
        {
            return;
        }
        let Some(Root::Table(table)) = self.roots_ref(false).get(1) else { return };
        let Some(handle) = table.checked_add(8 * 4) else { return };
        let Some(View::Constant(address, size)) = crate::descriptor::view(handle) else { return };
        let Some(viewport) = self.viewports.first() else { return };
        crate::streamline::fsr::camera::record(list, address, size, [viewport.Width, viewport.Height]);
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        if crate::streamline::hudless_wanted() {
            self.before_shown_target(list, vertices == 3 && instances == 1);
        }
        let ready = self.prepare(list, false);
        let rects = self.topology == RECTANGLES && !self.completes_rects();
        let expanded = if rects {
            (vertices / 3).checked_mul(6)
        } else {
            Some(vertices)
        };
        let ran = ready
            && expanded.is_some()
            && (!rects || self.rectangles(list, vertices, first));
        if ran {
            let (count, from) = if rects {
                (expanded.unwrap_or(0), 0)
            } else {
                (vertices, first)
            };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            let frontend = if count == 3 && instances == 1 { self.native_frontend_viewport() } else { None };
            if let Some(viewport) = frontend {
                viewports(list, &[viewport]);
            }
            unsafe {
                list.list
                    .DrawInstanced(count, instances, from, first_instance)
            };
            if frontend.is_some() {
                viewports(list, &self.viewports);
            }
            if count == 3 && instances == 1 {
                self.record_framegen_camera(list);
            }
            self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
            self.finish_depth_writes(list);
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if !ran {
            list.taint_queries();
            not_run(self.pipeline as This);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    fn before_shown_target(&self, list: &HostList, triangle: bool) {
        if self.depth != 0 {
            return;
        }
        let &[target] = self.targets.as_slice() else {
            return;
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return;
        };
        if p.compute || p.mesh {
            return;
        }
        crate::streamline::before_target_draw(list, target as This, p, triangle);
    }

    fn completes_rects(&self) -> bool {
        crate::pipeline::host_pipeline(self.pipeline as This).is_some_and(|p| p.rects)
    }

    fn native_frontend_viewport(&self) -> Option<D3D12_VIEWPORT> {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ENABLED.get_or_init(|| std::env::var("LEILA_NATIVE_1440P").as_deref() == Ok("1"))
            || self.depth != 0
        {
            return None;
        }
        let [viewport] = self.viewports.as_slice() else {
            return None;
        };
        if (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, 2560.0, 1440.0) {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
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

    fn rectangles(&self, list: &HostList, count: u32, first: u32) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        for slot in 0..32 {
            let elements: Vec<(u32, u32)> = p
                .inputs
                .iter()
                .filter(|e| e.slot == slot && !e.per_instance)
                .map(|e| (e.offset, e.format))
                .collect();
            if elements.is_empty() {
                continue;
            }
            let v = self.vertex[slot as usize];
            let Some((from, src_bytes, dst_bytes)) = rectangle_vertex_bounds(v, count, first)
                .filter(|&(from, src_bytes, _)| crate::shadow::find(from, src_bytes).is_some())
            else {
                once!(slot, "rectangle vertices outside their buffer");
                return false;
            };
            let Some((gpu, to)) = list.scratch(u64::from(dst_bytes)) else {
                return false;
            };
            let (from, to, stride) = (from as usize, to as usize, v.stride as usize);
            let (src_len, dst_len) = (src_bytes as usize, dst_bytes as usize);
            list.defer_host_read(from, src_len, move || {
                let mut read = vec![0u8; src_len];
                let held = (!crate::host::read_into(from as *const u8, &mut read)).then(crate::watch::title_memory_reading);
                let (src, dst) = unsafe {
                    (
                        if held.is_some() { std::slice::from_raw_parts(from as *const u8, src_len) } else { &read[..] },
                        std::slice::from_raw_parts_mut(to as *mut u8, dst_len),
                    )
                };
                crate::primitive::expand_rects(src, dst, stride, &elements);
            });
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: dst_bytes,
                StrideInBytes: v.stride,
            };
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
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
        self.window = None;
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        if crate::streamline::hudless_wanted() {
            self.before_shown_target(list, false);
        }
        let lost = self.topology == RECTANGLES && !self.completes_rects();
        if lost {
            once!("indexed rectangles not drawn");
        }
        let ran = !lost && self.prepare(list, true);
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            unsafe {
                list.list
                    .DrawIndexedInstanced(indices, instances, first, base, first_instance)
            };
            self.drew(crate::pipeline::host_pipeline(self.pipeline as This));
            self.finish_depth_writes(list);
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        if !ran {
            list.taint_queries();
            not_run(self.pipeline as This);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}

impl State {
    fn finish_depth_writes(&mut self, list: &HostList) {
        if list.twins_written() {
            self.replay(list);
        }
    }

    fn buffers_written(&mut self) {
        self.quiet = false;
        match &mut self.batch {
            Some(batch) if batches() >= 2 => batch.wrote = true,
            batch => *batch = None,
        }
    }

    fn barstat_access(&self, p: &HostPipeline, compute: bool) -> Option<crate::barstat::Access> {
        use crate::barstat::{Access, Key};
        let mut a = Access::default();
        let roots = self.roots_ref(compute);
        let view = |a: &mut Access, v: &View| -> bool {
            let (resource, counter, write) = match v {
                View::Constant(address, size) => {
                    a.range(*address, u64::from(*size), false);
                    return true;
                }
                View::Sampler(_) | View::ConsoleSampler(_) => return true,
                View::Placed(..) => return false,
                View::Shader(r, _) => (*r, 0, false),
                View::Unordered(r, c, _) => (*r, *c, true),
            };
            let one = |a: &mut Access, r: usize, range: Option<(u64, u64)>| -> bool {
                if let Some((at, len)) = range {
                    a.range(at, len, write);
                } else if let Some((data, size)) = crate::resource::buffer_bytes(r as This) {
                    a.range(data as u64, size, write);
                } else if crate::resource::alias_of(r as This).is_some() {
                    return false;
                } else {
                    let twin = crate::resource::twin_resource(r as This).map(|t| t.as_raw() as usize);
                    let host = crate::resource::host_resource(r as This).map(|t| t.as_raw() as usize);
                    if twin.is_none() && host.is_none() {
                        return false;
                    }
                    for t in twin.into_iter().chain(host) {
                        a.0.push((Key::Texture(t), write));
                    }
                }
                true
            };
            if !one(a, resource, crate::descriptor::host::buffer_range(v).filter(|r| r.1 > 0)) {
                return false;
            }
            counter == 0 || one(a, counter, None)
        };
        for stage in &p.stages {
            let t = stage.translated();
            if stage.root_srvs.iter().any(|b| b.slot == leila_shader::emit::SLOT_MEMORY || b.slot == leila_shader::emit::SLOT_STRIDES) {
                return None;
            }
            for group in &t.tables.groups {
                if !group.indexed.is_empty() {
                    return None;
                }
                let Some(&Root::Table(table)) = roots.get(usize::from(group.slot)) else {
                    return None;
                };
                for u in &group.entries {
                    let v = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4)?;
                    if !view(&mut a, &v) {
                        return None;
                    }
                }
            }
            for (views, write) in [(&stage.root_cbvs, false), (&stage.root_srvs, false), (&stage.root_uavs, true)] {
                for &RootViewBinding { slot, .. } in views {
                    if slot == leila_shader::emit::SLOT_FAULTS || slot == leila_shader::emit::SLOT_TABLE_STRIDES {
                        continue;
                    }
                    let Some(&Root::View(address)) = roots.get(usize::from(slot)) else {
                        return None;
                    };
                    let (start, len) = crate::shadow::extent(address)?;
                    a.range(address, start + len - address.min(start + len), write);
                }
            }
        }
        Some(a)
    }

    fn drew(&mut self, p: Option<&HostPipeline>) {
        if crate::barstat::on() {
            self.bar.other_work();
        }
        if p.is_none_or(|p| p.stages.iter().any(|stage| stage.translated().stores)) {
            self.batch = None;
        }
        if p.is_none_or(|p| p.stages.iter().any(|stage| stage.translated().writes)) {
            self.quiet = false;
        }
    }

    pub(crate) fn wrote(&mut self) {
        self.quiet = false;
    }

    pub(crate) fn wait_needed(&mut self, list: &HostList) -> bool {
        if list.first_use(Self::QUIET_USE) {
            self.quiet = false;
        }
        let needed = !self.quiet;
        self.quiet = true;
        #[cfg(feature = "diagnostics")]
        if !needed {
            crate::copystat::add(crate::copystat::C::WaitsQuiet, 1);
        }
        needed || !quiet_waits()
    }

    const QUIET_USE: usize = usize::MAX - 0x79;

    pub(crate) fn wrote_since_wait(&mut self, list: &HostList) -> bool {
        if list.first_use(Self::QUIET_USE) {
            self.quiet = false;
        }
        !self.quiet
    }

    pub(crate) fn waited(&mut self) {
        self.quiet = true;
    }

    pub(crate) fn copied(&mut self) {
        self.quiet = false;
        if crate::barstat::on() {
            self.bar.other_work();
        }
        self.window = None;
        self.batch = None;
    }

    pub(crate) fn synced(&mut self) {
        self.targets_synced = false;
        self.last_depth_state = 0;
        if self.batch.as_ref().is_some_and(|b| b.wrote && (batches() != 3 || b.anywhere)) {
            self.batch = None;
        }
    }

    fn batched(
        &mut self,
        list: &HostList,
        args: &std::sync::Arc<crate::shadow::Shadow>,
        (arguments, len): (u64, u64),
        kind: u32,
    ) -> Option<(ID3D12Resource, u64, u32, bool)> {
        const SLOT: u32 = crate::indirect::batch::SLOT;
        const BATCH_USE: usize = usize::MAX - 0x78;
        const DISPATCH: u32 = 2;
        if list.first_use(BATCH_USE) {
            self.batch = None;
        }
        if kind != DISPATCH {
            self.synced();
        }
        if batches() == 3 && self.batch.is_some() && list.batch_written(arguments, len) {
            self.batch = None;
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::BatchArgsWritten, 1);
        }
        let (id, offset) = (args.id(), args.offset(arguments));
        if let Some(b) = &mut self.batch
            && let Some(at) = b.table.place(id, offset, kind)
        {
            return Some((b.scratch.clone(), at, SLOT, false));
        }
        self.batch = None;
        unsettle_indirect(list);
        let wait = self.wait_needed(list);
        let (mut table, scratch) = crate::indirect::open_batch(list, (id, &args.buffer), &argument_copies(args), wait)?;
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
        let at = table.place(id, offset, kind)?;
        self.batch = Some(Batch { table, scratch: scratch.clone(), wrote: false, anywhere: false });
        if batches() == 3 {
            list.batch_opened();
        }
        Some((scratch, at, SLOT, true))
    }

    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        signature: (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> bool {
        self.root_args.clear();
        let ran = self.execute_indirect_inner(list, signature, arguments, count);
        self.root_args.clear();
        ran
    }

    fn execute_indirect_inner(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> bool {
        #[cfg(feature = "diagnostics")]
        let mut mark = crate::copystat::stage_mark();
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        }
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            return false;
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        #[cfg(feature = "diagnostics")]
        let why = |what: &str| crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        #[cfg(not(feature = "diagnostics"))]
        let why = |_: &str| {};
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        };
        if kind == DISPATCH && self.sky_miss_left_out(p) {
            once!("reflections' miss program left out for opaque surfaces: ray tracing off or LEILA_RAYMISS_KEEP=0 (=1 runs it)");
            return false;
        }
        let made_rects = !p.rects
            && kind == DRAW
            && self.topology == RECTANGLES
            && !p.inputs.iter().any(|e| !e.per_instance);
        if made_rects {
            once!("indirect rectangles without vertex inputs drawn as their first triangle");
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
            return false;
        }
        list.leave_mesh();
        let len = u64::from(stride) * u64::from(max.max(1));
        let Some(args) = crate::shadow::find_any(arguments, len) else {
            why("arguments outside title buffers");
            return false;
        };
        let counter = match count {
            Some(at) => match crate::shadow::find_any(at, 4) {
                Some(s) => Some((s, at)),
                None => {
                    why("count outside title buffers");
                    return false;
                }
            },
            None => None,
        };
        #[cfg(feature = "diagnostics")]
        crate::copystat::stage("ei.lookup", &mut mark);
        let Some(signature) = matches!(kind, DRAW | INDEXED | DISPATCH | MESH)
            .then(|| host_signature(kind, stride))
            .flatten()
        else {
            why("no host signature");
            return false;
        };
        if kind == MESH && (mesh_test() == 1 || !mesh_kept(self.pipeline)) {
            why("mesh draws are switched off (LEILA_MESH_TEST=skip)");
            return false;
        }
        let batch = if batches() > 0 && max == 1 && count.is_none() {
            args.refresh(list, arguments, len);
            self.batched(list, &args, (arguments, len), kind)
        } else {
            None
        };
        if batch.is_some() {
            self.window = None;
        }
        const WINDOW_USE: usize = usize::MAX - 0x77;
        let offset = args.offset(arguments);
        let windowed = windows()
            && kind != DISPATCH
            && max == 1
            && count.is_none()
            && !p.stages.iter().any(|stage| stage.translated().stores);
        if !windowed || list.first_use(WINDOW_USE) {
            self.window = None;
        }
        let same = |w: &Window| w.copy == args.id() && w.kind == kind && w.stride == stride;
        let hit = self
            .window
            .as_ref()
            .filter(|w| same(w) && offset >= w.base)
            .filter(|w| (offset - w.base) % u64::from(w.step) == 0 && (offset - w.base) / u64::from(w.step) < u64::from(w.records))
            .map(|w| (w.scratch.clone(), offset - w.base, w.step, false));
        let (bounded, at, step, clamped) = match batch.or(hit) {
            Some(hit) => hit,
            None => {
                let (step, records) = match &self.window {
                    Some(w) if windowed && same(w) => {
                        let last = w.base + u64::from(w.records - 1) * u64::from(w.step);
                        let step = offset.saturating_sub(last);
                        let walks = step >= u64::from(stride)
                            && step <= 256
                            && step % 4 == 0
                            && (w.records == 1 || step == u64::from(w.step));
                        if walks {
                            let fit = (args.left(arguments) / step).min(WINDOW_MOST) as u32;
                            if fit > 0 {
                                (step as u32, (if w.records == 1 { 16 } else { w.records * 2 }).min(fit))
                            } else {
                                (stride, max)
                            }
                        } else {
                            (stride, max)
                        }
                    }
                    _ => (stride, max),
                };
                args.refresh(list, arguments, len.max(u64::from(step) * u64::from(records)));
                if let Some((s, at)) = &counter {
                    s.refresh(list, *at, 4);
                }
                unsettle_indirect(list);
                let count_arg = counter.as_ref().map(|(s, at)| (&s.buffer, s.offset(*at)));
                let wait = self.wait_needed(list);
                let bounded = if windowed && records > 1 {
                    crate::indirect::bound_ahead(list, (&args.buffer, offset), (kind, step, records), wait)
                } else {
                    crate::indirect::bound(list, (&args.buffer, offset), count_arg, (kind, step, records), wait)
                };
                let Some(bounded) = bounded else {
                    self.window = None;
                    self.quiet = false;
                    why("not bounded (no clamp, or arguments not 4-byte aligned)");
                    return false;
                };
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
                self.window = windowed.then(|| Window {
                    copy: args.id(),
                    kind,
                    stride,
                    step,
                    base: offset,
                    records,
                    scratch: bounded.clone(),
                });
                (bounded, 0, step, true)
            }
        };
        use crate::indirect::merge;
        let call = merge::Call {
            calls: list.title_calls(),
            rebinds: self.rebinds(),
            kind,
            pipeline: p.pso.as_raw() as usize,
            single: max == 1 && count.is_none(),
            alone: crate::pipeline::is_builder(self.pipeline as This) || kind == MESH && mesh_test() == 2,
            clamped,
            epoch: list.epoch(),
            buffer: bounded.as_raw() as usize,
            at,
            step,
        };
        let joining = merge::on();
        let verdict;
        let joined = {
            let mut run = list.indirect_run();
            verdict = merge::verdict(run.as_ref().map(|(r, _)| r), &call);
            let joined = verdict == merge::Verdict::Joins
                && joining
                && match run.as_mut() {
                    Some((r, Some(held))) => match host_signature(kind, r.step) {
                        Some(signature) => {
                            if held.signature.as_raw() != signature.as_raw() {
                                held.signature = ID3D12CommandSignature::clone(signature);
                            }
                            r.join(&call, call.epoch);
                            true
                        }
                        None => false,
                    },
                    _ => false,
                };
            if !joined {
                list.record_held(&mut run);
                if let Some((r, _)) = run.as_mut() {
                    r.settled = false;
                }
            }
            joined
        };
        merge::count(verdict, joined);
        #[cfg(feature = "diagnostics")]
        crate::copystat::stage("ei.window_bound", &mut mark);
        if !joined {
            let ran = match kind {
                DRAW | INDEXED => self.prepare(list, kind == INDEXED),
                MESH => self.prepare_for(list, false, true),
                DISPATCH => {
                    let bound = self.bind(list, p, true);
                    if bound {
                        note_defrag(p, None);
                    }
                    bound
                }
                _ => false,
            };
            if !ran {
                why("prepare failed");
                return false;
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::stage("ei.prepare_bind", &mut mark);
            #[cfg(feature = "diagnostics")]
            list.note_op(|| {
                self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
            });
            let epoch = list.epoch();
            if joining && call.single && !call.alone {
                *list.indirect_run() = Some((
                    merge::Run::of(&call, epoch),
                    Some(merge::Held {
                        signature: ID3D12CommandSignature::clone(signature),
                        buffer: bounded.clone(),
                    }),
                ));
                list.hold_indirect();
            } else {
                if kind == MESH {
                    self.mesh_scissor(list, true);
                }
                unsafe {
                    list.list.ExecuteIndirect(
                        signature,
                        max,
                        &bounded,
                        at,
                        counter.as_ref().map(|(s, _)| &s.buffer),
                        counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
                    )
                };
                if kind == MESH {
                    self.mesh_scissor(list, false);
                }
                let mut run = list.indirect_run();
                match run.as_mut() {
                    Some((r, _)) if verdict == merge::Verdict::Joins => r.join(&call, epoch),
                    _ => *run = Some((merge::Run::of(&call, epoch), None)),
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        list.ran_indirect(p.pso.as_raw() as usize, &p.name, kind, max, &self.user);
        if kind == DISPATCH {
            if crate::barstat::on() {
                let access = self.barstat_access(p, true).map(|mut a| {
                    a.range(arguments, u64::from(stride) * u64::from(max.max(1)), false);
                    if let Some(c) = count {
                        a.range(c, 4, false);
                    }
                    a
                });
                self.bar.dispatch(access, true);
            }
            self.buffers_written();
        } else {
            self.drew(Some(p));
        }
        if kind == DISPATCH
            && !joined
            && let Some(role @ (crate::ambient::Role::Miss | crate::ambient::Role::Alpha)) =
                p.stages.first().and_then(|s| s.shader.ambient)
            && crate::ambient::on(role)
        {
            unsettle_indirect(list);
            if self.ambient(list, p, role) {
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
            }
        }
        self.finish_depth_writes(list);
        if kind == DISPATCH {
            DISPATCHED.fetch_add(1, Ordering::Relaxed);
        } else {
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::stage("ei.after", &mut mark);
        true
    }
}

fn unsettle_indirect(list: &HostList) {
    list.flush_indirect();
    if let Some((run, _)) = list.indirect_run().as_mut() {
        run.settled = false;
    }
}

const THREAD_DIMENSIONS: u32 = 0x20;

fn thread_dimensions() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_THREAD_DIMENSIONS").is_none_or(|v| v != "0"))
}

fn dispatch_groups(threads: [u32; 3], size: [u32; 3]) -> [u32; 3] {
    std::array::from_fn(|i| threads[i].div_ceil(size[i]))
}

fn compute_word(p: &HostPipeline, kind: u32) -> Option<(u32, u32)> {
    let stage = p.stages.first().filter(|_| p.compute)?;
    let (param, _) = stage.user_data?;
    let word = stage.translated().host.user_data.iter().find(|u| u.root == RootType::Other(kind))?;
    Some((param, word.index))
}

#[cfg(test)]
mod thread_tests {
    use super::*;

    #[test]
    fn threads_are_counted_in_the_programs_groups() {
        assert_eq!(dispatch_groups([8847, 1, 1], [64, 1, 1]), [139, 1, 1]);
        assert_eq!(dispatch_groups([74, 1, 1], [64, 1, 1]), [2, 1, 1]);
        assert_eq!(dispatch_groups([32, 1, 1], [32, 1, 1]), [1, 1, 1]);
        assert_eq!(dispatch_groups([0, 12, 9], [64, 4, 4]), [0, 3, 3]);
    }
}

fn host_signature(kind: u32, stride: u32) -> Option<&'static ID3D12CommandSignature> {
    type Entry = ((u32, u32), &'static ID3D12CommandSignature);
    static MADE: std::sync::Mutex<Vec<Entry>> = std::sync::Mutex::new(Vec::new());
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<Entry>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let key = (kind, stride);
    if let Ok(Some(sig)) = CACHE.try_with(|cache| {
        cache
            .borrow()
            .iter()
            .find_map(|&(k, s)| (k == key).then_some(s))
    }) {
        return Some(sig);
    }
    let sig = {
        let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&(_, s)) = made.iter().find(|&&(k, _)| k == key) {
            s
        } else {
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
                once!(error = %e, kind, stride, "host command signature refused");
                return None;
            }
            let sig: &'static ID3D12CommandSignature = Box::leak(Box::new(signature?));
            made.push((key, sig));
            sig
        }
    };
    let _ = CACHE.try_with(|cache| {
        let mut cache = cache.borrow_mut();
        if !cache.iter().any(|&(k, _)| k == key) {
            cache.push((key, sig));
        }
    });
    Some(sig)
}

pub(crate) fn view_kind(view: &View) -> Option<ResourceType> {
    match view {
        View::Shader(..) | View::Placed(false, ..) => Some(ResourceType::Srv),
        View::Unordered(..) | View::Placed(true, ..) => Some(ResourceType::Uav),
        _ => None,
    }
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

pub(crate) struct Few<T, const N: usize> {
    few: [T; N],
    len: usize,
    many: Vec<T>,
}

impl<T: Copy + Default, const N: usize> Default for Few<T, N> {
    fn default() -> Self {
        Few { few: [T::default(); N], len: 0, many: Vec::new() }
    }
}

impl<T: Copy, const N: usize> Few<T, N> {
    fn push(&mut self, what: T) {
        if self.many.is_empty() && self.len < N {
            self.few[self.len] = what;
            self.len += 1;
        } else {
            if self.many.is_empty() {
                self.many.extend_from_slice(&self.few);
            }
            self.many.push(what);
        }
    }

    fn dedup(&mut self)
    where
        T: PartialEq,
    {
        if self.many.is_empty() {
            if self.len <= 1 {
                return;
            }
            let mut write = 1;
            for read in 1..self.len {
                if self.few[read] != self.few[write - 1] {
                    self.few[write] = self.few[read];
                    write += 1;
                }
            }
            self.len = write;
        } else {
            self.many.dedup();
            if self.many.len() <= N {
                let n = self.many.len();
                self.few[..n].copy_from_slice(&self.many);
                self.len = n;
                self.many.clear();
            }
        }
    }
}

impl<T: PartialEq, const N: usize> PartialEq for Few<T, N> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: Eq, const N: usize> Eq for Few<T, N> {}

impl<T: std::fmt::Debug, const N: usize> std::fmt::Debug for Few<T, N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<T, const N: usize> std::ops::Deref for Few<T, N> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        if self.many.is_empty() { &self.few[..self.len] } else { &self.many }
    }
}

impl<T, const N: usize> std::ops::DerefMut for Few<T, N> {
    fn deref_mut(&mut self) -> &mut [T] {
        if self.many.is_empty() { &mut self.few[..self.len] } else { &mut self.many }
    }
}

#[derive(Clone, Copy, Default)]
struct ReadyReader {
    plan: usize,
    tested_depth: usize,
    direct_len: u32,
    stores: bool,
    depth: bool,
}

impl ReadyReader {
    #[inline]
    fn same_reader(&self, other: &Self) -> bool {
        self.plan == other.plan
            && self.direct_len == other.direct_len
            && self.stores == other.stores
            && self.tested_depth == other.tested_depth
    }
}

struct FreshTable {
    first: u32,
    epoch: u64,
    ready: Vec<ReadyReader>,
}

impl FreshTable {
    fn find_ready(&self, epoch: u64, reader: &ReadyReader) -> Option<bool> {
        (self.epoch == epoch)
            .then(|| self.ready.iter().find(|r| r.same_reader(reader)).map(|r| r.depth))
            .flatten()
    }

    fn note_ready(&mut self, epoch: u64, mut reader: ReadyReader, depth: bool) {
        if self.epoch != epoch {
            self.epoch = epoch;
            self.ready.clear();
        }
        if self.ready.len() < 16 {
            reader.depth = depth;
            self.ready.push(reader);
        }
    }
}

fn ready_once() -> bool {
    crate::toggled!("LEILA_READY_ONCE")
}

fn shared_tables() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_SHARED_TABLES"))
}

fn park_tables() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_PARK_TABLES"))
}

fn same_tables() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_SAME_TABLES"))
}

fn unparked_room(heap: usize, host: &crate::descriptor::host::HostHeap, n: u32) -> Option<u32> {
    SharedTables::unpark(heap, host).then(|| host.dynamic(n)).flatten()
}

type FreshKey = (usize, (u64, u32, u64));

#[derive(Default)]
struct SharedTables {
    frame: u64,
    made: std::collections::HashMap<(FreshKey, u64), u32>,
    held: std::collections::HashMap<(usize, u64, u32), (u32, u32, (u64, u32, u64))>,
    same: std::collections::HashMap<(usize, u64, u32, u64), u32>,
    parked: u32,
    gone: Vec<(usize, u64, u32, u32)>,
}

static SHARED_TABLES: std::sync::Mutex<Option<SharedTables>> = std::sync::Mutex::new(None);

impl SharedTables {
    fn this_frame(&mut self, frame: u64) {
        if self.frame != frame {
            self.frame = frame;
            self.made.clear();
            self.same.clear();
            self.unparked(None);
        }
    }

    fn unparked(&mut self, heap: Option<(usize, u64)>) -> bool {
        if self.parked == 0 {
            return false;
        }
        let before = self.gone.len();
        let (made, same, gone) = (&mut self.made, &mut self.same, &mut self.gone);
        self.held.retain(|&(at, id, first), &mut (n, users, key)| {
            if users > 0 || heap.is_some_and(|h| h != (at, id)) {
                return true;
            }
            if made.get(&((at, key), id)) == Some(&first) {
                made.remove(&((at, key), id));
            }
            if same.get(&(at, id, key.1, key.2)) == Some(&first) {
                same.remove(&(at, id, key.1, key.2));
            }
            gone.push((at, id, first, n));
            false
        });
        let taken = self.gone.len() - before;
        self.parked -= taken as u32;
        taken > 0
    }

    fn found(&mut self, frame: u64, key: FreshKey, id: u64) -> Option<u32> {
        self.this_frame(frame);
        let first = *self.made.get(&(key, id))?;
        self.used(key.0, id, first)
    }

    fn found_same(&mut self, frame: u64, heap: usize, id: u64, n: u32, contents: u64) -> Option<u32> {
        self.this_frame(frame);
        let first = *self.same.get(&(heap, id, n, contents))?;
        self.used(heap, id, first)
    }

    fn used(&mut self, heap: usize, id: u64, first: u32) -> Option<u32> {
        let users = &mut self.held.get_mut(&(heap, id, first))?.1;
        if *users == 0 {
            self.parked -= 1;
        }
        *users += 1;
        Some(first)
    }

    fn added(&mut self, frame: u64, key: FreshKey, id: u64, first: u32, n: u32) {
        self.this_frame(frame);
        self.made.insert((key, id), first);
        self.same.insert((key.0, id, key.1.1, key.1.2), first);
        self.held.insert((key.0, id, first), (n, 1, key.1));
    }

    fn dropped(&mut self, heap: usize, id: u64, first: u32, park: bool) -> Option<u32> {
        let held = self.held.get_mut(&(heap, id, first))?;
        held.1 -= 1;
        if held.1 > 0 {
            return None;
        }
        if park && self.made.get(&((heap, held.2), id)) == Some(&first) {
            self.parked += 1;
            return None;
        }
        let (n, _, key) = self.held.remove(&(heap, id, first))?;
        if self.made.get(&((heap, key), id)) == Some(&first) {
            self.made.remove(&((heap, key), id));
        }
        if self.same.get(&(heap, id, key.1, key.2)) == Some(&first) {
            self.same.remove(&(heap, id, key.1, key.2));
        }
        Some(n)
    }

    fn find(key: FreshKey, id: u64) -> Option<u32> {
        let mut guard = SHARED_TABLES.lock().unwrap_or_else(|e| e.into_inner());
        let shared = guard.get_or_insert_with(Default::default);
        let found = shared.found(crate::frame::current(), key, id);
        let gone = std::mem::take(&mut shared.gone);
        drop(guard);
        Self::give_back(gone);
        found
    }

    fn find_same(heap: usize, id: u64, n: u32, contents: u64) -> Option<u32> {
        let mut guard = SHARED_TABLES.lock().unwrap_or_else(|e| e.into_inner());
        let shared = guard.get_or_insert_with(Default::default);
        let found = shared.found_same(crate::frame::current(), heap, id, n, contents);
        let gone = std::mem::take(&mut shared.gone);
        drop(guard);
        Self::give_back(gone);
        found
    }

    fn add(key: FreshKey, id: u64, first: u32, n: u32) {
        let mut guard = SHARED_TABLES.lock().unwrap_or_else(|e| e.into_inner());
        let shared = guard.get_or_insert_with(Default::default);
        shared.added(crate::frame::current(), key, id, first, n);
        let gone = std::mem::take(&mut shared.gone);
        drop(guard);
        Self::give_back(gone);
    }

    fn give_back(gone: Vec<(usize, u64, u32, u32)>) {
        for (heap, id, first, n) in gone {
            crate::descriptor::release_dynamic(heap, id, first, n, true);
        }
    }

    fn unpark(heap: usize, host: &crate::descriptor::host::HostHeap) -> bool {
        let mut guard = SHARED_TABLES.lock().unwrap_or_else(|e| e.into_inner());
        let Some(shared) = guard.as_mut() else {
            return false;
        };
        let before = shared.gone.len();
        if !shared.unparked(Some((heap, host.id()))) {
            return false;
        }
        let ours = shared.gone.split_off(before);
        drop(guard);
        for (_, id, first, n) in ours {
            host.release(id, first, n, true);
        }
        true
    }

    fn let_go(heap: usize, id: u64, first: u32, retire_resources: bool) {
        let n = SHARED_TABLES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .and_then(|shared| shared.dropped(heap, id, first, park_tables()));
        if let Some(n) = n {
            crate::descriptor::release_dynamic(heap, id, first, n, retire_resources);
        }
    }
}

fn table_same() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("LEILA_TABLE_SAME") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_TABLE_SAME"))
}

#[derive(Default)]
struct RecordHash(u64);

impl RecordHash {
    fn add(&mut self, [a, b, c]: [u32; 3]) {
        let fold = |x: u64, y: u64| {
            let p = u128::from(x) * u128::from(y);
            p as u64 ^ (p >> 64) as u64
        };
        let words = u64::from(a) << 32 | u64::from(b);
        let first = fold(self.0 ^ words ^ 0x2d35_8dcc_aa6c_78a5, 0x8bb8_4b93_962e_acc9 ^ u64::from(c));
        self.0 = fold(first ^ 0x4b33_a62e_d433_d4a3, 0x4d5a_2da5_1de1_aa47 ^ self.0.rotate_left(23)) ^ first;
    }
}

fn constant_direct(view: &View) -> bool {
    let &View::Constant(address, size) = view else {
        return false;
    };
    let bytes = u64::from(size).next_multiple_of(256).max(256);
    address.is_multiple_of(256) && crate::heap_twin::constants_at(address, bytes).is_some_and(|(_, gpu)| gpu.is_multiple_of(256))
}

fn cbvs_direct(group: &TableGroup, table: u64) -> bool {
    group.entries.iter().filter(|u| u.kind == ResourceType::Cbv).all(|u| {
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        crate::descriptor::view(handle).is_some_and(|view| constant_direct(&view))
    })
}

fn readable(list: &HostList, kind: ResourceType, view: &View) {
    if kind == ResourceType::Cbv && crate::heap_twin::cbv_direct() && constant_direct(view) {
        return;
    }
    #[cfg(feature = "diagnostics")]
    let mut mark = crate::copystat::stage_mark();
    const UNORDERED_ACCESS: u32 = 0x8;
    let placed = crate::descriptor::host::placed_texture(view);
    let view = placed.as_ref().unwrap_or(view);
    if let Some((shadow, address, len)) = crate::descriptor::host::buffer_copy(view) {
        shadow.refresh(list, address, len);
        if kind == ResourceType::Uav {
            if STORES.get() || !write_skip() {
                shadow.shader_writes(list, address, len, 0);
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
    crate::copystat::stage("rd.buffer", &mut mark);
    match (view, kind) {
        (View::Shader(resource, _), ResourceType::Srv) => {
            crate::alias_rt::layer(crate::alias_rt::Site::Seed, || {
                crate::texture::seed_pending(list, *resource as This);
            });
            let aliased = crate::alias_rt::layer(crate::alias_rt::Site::FormatAlias, || {
                crate::resource::alias_of(*resource as This)
                    .is_some_and(|source| crate::texture::alias(list, *resource as This, source.get()))
            });
            if !aliased
                && let Some(t) = crate::resource::host_copy(*resource as This)
                && t.flags() & 0x7 == 0
            {
                let first = match (&placed, view) {
                    (Some(_), View::Shader(_, Some(desc))) => crate::resource::first_mip(desc),
                    _ => 0,
                };
                crate::texture::upload_from(list, *resource as This, first);
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::stage("rd.texture", &mut mark);
            list.twin_use(*resource as This, false, false);
            let (tested, _) = TESTED_DEPTH.get();
            let state = if tested != 0 && tested == *resource {
                TESTED_DEPTH.set((tested, true));
                DEPTH_READ | SHADER_RESOURCE
            } else {
                SHADER_RESOURCE
            };
            crate::alias_rt::via(crate::alias_rt::Via::Bind, || {
                crate::list::ensure_state(list, *resource as This, state);
            });
            #[cfg(feature = "diagnostics")]
            crate::copystat::stage("rd.state", &mut mark);
            #[cfg(feature = "diagnostics")]
            {
                static READS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                if *READS.get_or_init(|| crate::switch::on("LEILA_DUMP_READS"))
                    && crate::resource::host_copy(*resource as This).is_some_and(|t| t.flags() & 0x7 != 0)
                {
                    crate::capture::note_target(*resource as This);
                }
            }
            #[cfg(feature = "diagnostics")]
            if tracing::enabled!(tracing::Level::DEBUG)
                && let Some(t) = crate::resource::host_resource(*resource as This)
            {
                let d = unsafe { t.GetDesc() };
                if d.Flags.0 & 7 == 0 {
                    tracing::debug!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            list.texture_written(*resource as This);
            crate::readwatch::written(*resource as This, crate::readwatch::UAV);
            if !list.twin_use(*resource as This, true, true) {
                crate::alias_rt::via(crate::alias_rt::Via::Bind, || {
                    crate::list::ensure_state(list, *resource as This, UNORDERED_ACCESS);
                });
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::stage("rd.uav", &mut mark);
        }
        _ => {}
    }
}

#[cfg(feature = "diagnostics")]
fn list_slots() -> &'static [String] {
    static LIST: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        std::env::var("LEILA_LIST_SLOTS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    })
}

#[cfg(feature = "diagnostics")]
fn print_4k(at: u64) -> String {
    let mut bytes = [0u8; 4096];
    if at == 0 || !crate::host::read_into(at as *const u8, &mut bytes) {
        return "unreadable".into();
    }
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for b in bytes {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(feature = "diagnostics")]
fn memory_state(at: u64, bytes: u64) -> String {
    let mapped = crate::texture::mapped_bytes(at as *const u8, bytes as usize);
    let last = at + bytes.saturating_sub(4096);
    format!("memory={at:#x} mapped={mapped}/{bytes} first4k={} last4k={}", print_4k(at), print_4k(last))
}

#[cfg(feature = "diagnostics")]
fn texture_state(this: This) -> String {
    let Some((at, desc)) = crate::resource::texture_memory(this) else {
        return "not a texture".into();
    };
    let words = unsafe { std::ptr::from_ref(&desc).cast::<[u32; 14]>().read_unaligned() };
    let bytes = crate::resource::placed_bytes(&words).unwrap_or(0);
    let staged = match crate::texture::staged_state(this) {
        Some((uploaded, dirty)) => format!("staged=yes uploaded={uploaded} dirty={dirty}"),
        None => "staged=no".into(),
    };
    format!(
        "{}x{} f{} levels={} host_copy={} {staged} host_written={} title_fills={} {}",
        u64::from(words[4]) | u64::from(words[5]) << 32,
        words[6],
        words[8],
        words[7] >> 16,
        crate::resource::host_made(this).is_some(),
        crate::texture::host_wrote(this as usize),
        crate::resource::title_fills(this),
        memory_state(at as u64, bytes)
    )
}

#[cfg(feature = "diagnostics")]
fn view_state(view: Option<&View>) -> String {
    match view {
        None => "no view".into(),
        Some(View::Placed(false, r, d)) if r[0] != 1 => {
            let address = u64::from(d[10]) | u64::from(d[11]) << 32;
            let state = match crate::resource::texture_at_made(address, r) {
                Some(this) => texture_state(this),
                None => format!(
                    "{}x{} f{} levels={} resource=none {}",
                    u64::from(r[4]) | u64::from(r[5]) << 32,
                    r[6],
                    r[8],
                    r[7] >> 16,
                    memory_state(address, crate::resource::placed_bytes(r).unwrap_or(0))
                ),
            };
            format!("placed texture view_format={} {state} view_levels={}+{}", d[0], d[4], d[5] as i32)
        }
        Some(View::Shader(r, d)) if crate::resource::texture_memory(*r as This).is_some() => {
            format!(
                "texture object {r:#x} view_format={} {} view_levels={}",
                d.as_ref().map_or(0, |d| d[0]),
                texture_state(*r as This),
                d.as_ref().map_or("all".to_owned(), |d| format!("{}+{}", d[4], d[5] as i32))
            )
        }
        Some(v) => format!("{v:?}").chars().take(80).collect(),
    }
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
            let v = unsafe { (*address as *const [f32; 4]).read_unaligned() };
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

fn rtv_bounds(texture: &ID3D12Resource, desc: Option<&D3D12_RENDER_TARGET_VIEW_DESC>) -> Option<(i32, i32)> {
    let r = unsafe { texture.GetDesc() };
    if r.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        return None;
    }
    let mip = match desc {
        Some(d) => unsafe {
            match d.ViewDimension {
                D3D12_RTV_DIMENSION_TEXTURE1D => d.Anonymous.Texture1D.MipSlice,
                D3D12_RTV_DIMENSION_TEXTURE1DARRAY => d.Anonymous.Texture1DArray.MipSlice,
                D3D12_RTV_DIMENSION_TEXTURE2D => d.Anonymous.Texture2D.MipSlice,
                D3D12_RTV_DIMENSION_TEXTURE2DARRAY => d.Anonymous.Texture2DArray.MipSlice,
                D3D12_RTV_DIMENSION_TEXTURE3D => d.Anonymous.Texture3D.MipSlice,
                _ => 0,
            }
        },
        None => 0,
    };
    let w = (r.Width >> mip).max(1).min(i32::MAX as u64) as i32;
    let h = if r.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D {
        1
    } else {
        (r.Height >> mip).max(1).min(i32::MAX as u32) as i32
    };
    Some((w, h))
}

fn dsv_bounds(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> (i32, i32) {
    let r = unsafe { texture.GetDesc() };
    let mip = match desc {
        Some(d) => unsafe {
            match d.ViewDimension {
                D3D12_DSV_DIMENSION_TEXTURE1D => d.Anonymous.Texture1D.MipSlice,
                D3D12_DSV_DIMENSION_TEXTURE1DARRAY => d.Anonymous.Texture1DArray.MipSlice,
                D3D12_DSV_DIMENSION_TEXTURE2D => d.Anonymous.Texture2D.MipSlice,
                D3D12_DSV_DIMENSION_TEXTURE2DARRAY => d.Anonymous.Texture2DArray.MipSlice,
                _ => 0,
            }
        },
        None => 0,
    };
    let w = (r.Width >> mip).max(1).min(i32::MAX as u64) as i32;
    let h = if r.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D {
        1
    } else {
        (r.Height >> mip).max(1).min(i32::MAX as u32) as i32
    };
    (w, h)
}

fn clamp_scissor(rect: RECT, bounds: Option<(i32, i32)>) -> RECT {
    match bounds {
        Some((w, h)) => {
            let left = rect.left.clamp(0, w);
            let top = rect.top.clamp(0, h);
            RECT {
                left,
                top,
                right: rect.right.clamp(left, w),
                bottom: rect.bottom.clamp(top, h),
            }
        }
        None => rect,
    }
}

pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    unsafe { list.list.RSSetViewports(viewports) };
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    unsafe { list.list.RSSetScissorRects(rects) };
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    unsafe { list.list.OMSetBlendFactor(factor) };
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    unsafe { list.list.OMSetStencilRef(reference) };
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if crate::host::host().is_some_and(|h| h.depth_bounds())
        && let Ok(l1) = list.list.cast::<ID3D12GraphicsCommandList1>()
    {
        unsafe { l1.OMSetDepthBounds(min, max) };
    }
}

static PASS_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static PASS_FRAME_NANOS: AtomicU64 = AtomicU64::new(0);

fn texspk_pass_ms() -> Option<u64> {
    static MS: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("LEILA_TEXSPK_PASS_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&ms| ms > 0)
            .map(|ms| ms.min(1000))
    })
}

fn pass_span_left(span: std::time::Duration, cap_ms: u64, spent_ns: u64) -> std::time::Duration {
    let cap = std::time::Duration::from_millis(cap_ms);
    span.min(cap.saturating_sub(std::time::Duration::from_nanos(spent_ns)))
}

fn texspk_cap_ms(
    base_cap_ms: u64,
    vram_budget: Option<u64>,
    room: bool,
    pressured: bool,
    catchup_active: bool,
) -> u64 {
    const GIB: u64 = 1 << 30;
    if !room || pressured {
        return base_cap_ms;
    }
    let scaled = if catchup_active {
        base_cap_ms.saturating_mul(3)
    } else if vram_budget.is_some_and(|b| b > 12 * GIB) {
        base_cap_ms.saturating_mul(2)
    } else {
        base_cap_ms
    };
    scaled.min(1000)
}

fn direct_mesh_grid(groups: [u32; 3]) -> Option<([u32; 3], u32)> {
    const D3D12_MS_DISPATCH_MAX_THREAD_GROUPS_PER_GRID: u64 = 0x3f_ffff;
    let dims = groups.map(|n| n.min(D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION));
    let [x, y, z] = dims.map(u64::from);
    let total = x * y * z;
    (total <= D3D12_MS_DISPATCH_MAX_THREAD_GROUPS_PER_GRID).then_some((dims, total as u32))
}

fn staging_budget_per_frame(vram_budget: Option<u64>) -> u64 {
    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    match vram_budget {
        Some(budget) if budget <= 6 * GIB => 96 * MIB,
        Some(budget) if budget >= 20 * GIB => 384 * MIB,
        Some(budget) if budget > 12 * GIB => 256 * MIB,
        _ => 192 * MIB,
    }
}

#[cfg(test)]
mod tests {
    use super::{SharedTables, staging_budget_per_frame};

    #[test]
    fn shared_tables_go_back_with_the_last_list() {
        let mut shared = SharedTables::default();
        let (a, b) = ((1, (0x1000, 4, 9)), (1, (0x2000, 4, 9)));
        assert_eq!(shared.found(5, a, 7), None);
        shared.added(5, a, 7, 100, 4);
        assert_eq!(shared.found(5, b, 7), None);
        assert_eq!(shared.found(5, (2, a.1), 7), None);
        assert_eq!(shared.found(5, a, 8), None);
        assert_eq!(shared.found(5, a, 7), Some(100));
        assert_eq!(shared.found(5, a, 7), Some(100));
        assert_eq!(shared.dropped(1, 7, 100, false), None);
        assert_eq!(shared.dropped(1, 7, 100, false), None);
        assert_eq!(shared.found(6, a, 7), None);
        assert_eq!(shared.dropped(1, 7, 100, false), Some(4));
        assert_eq!(shared.dropped(1, 7, 100, false), None);
        shared.added(6, a, 7, 200, 4);
        shared.added(6, a, 7, 300, 4);
        assert_eq!(shared.found(6, a, 7), Some(300));
        assert_eq!(shared.dropped(1, 7, 200, false), Some(4));
        assert_eq!(shared.found(6, a, 7), Some(300));
        assert_eq!(shared.dropped(1, 7, 300, false), None);
        assert_eq!(shared.dropped(1, 7, 300, false), None);
        assert_eq!(shared.dropped(1, 7, 300, false), Some(4));
        assert_eq!(shared.found(6, a, 7), None);
        assert!(shared.gone.is_empty());
    }

    #[test]
    fn same_records_at_another_table_are_found_until_their_run_goes() {
        let mut shared = SharedTables::default();
        let (a, b) = ((1, (0x1000, 4, 9)), (1, (0x2000, 4, 9)));
        assert_eq!(shared.found_same(5, 1, 7, 4, 9), None);
        shared.added(5, a, 7, 100, 4);
        assert_eq!(shared.found(5, b, 7), None);
        assert_eq!(shared.found_same(5, 1, 7, 4, 9), Some(100));
        assert_eq!(shared.found_same(5, 2, 7, 4, 9), None);
        assert_eq!(shared.found_same(5, 1, 8, 4, 9), None);
        assert_eq!(shared.found_same(5, 1, 7, 8, 9), None);
        assert_eq!(shared.found_same(5, 1, 7, 4, 7), None);
        assert_eq!(shared.dropped(1, 7, 100, true), None);
        assert_eq!(shared.dropped(1, 7, 100, true), None);
        assert_eq!(shared.parked, 1);
        assert_eq!(shared.found_same(5, 1, 7, 4, 9), Some(100));
        assert_eq!(shared.parked, 0);
        assert_eq!(shared.dropped(1, 7, 100, false), Some(4));
        assert_eq!(shared.found_same(5, 1, 7, 4, 9), None);
        shared.added(5, a, 7, 200, 4);
        shared.added(5, b, 7, 300, 4);
        assert_eq!(shared.found_same(5, 1, 7, 4, 9), Some(300));
        assert_eq!(shared.dropped(1, 7, 300, true), None);
        assert_eq!(shared.dropped(1, 7, 300, true), None);
        assert!(shared.unparked(Some((1, 7))));
        assert_eq!(shared.found_same(5, 1, 7, 4, 9), None);
        assert_eq!(shared.found_same(6, 1, 7, 4, 9), None);
        assert_eq!(shared.dropped(1, 7, 200, true), Some(4));
    }

    #[test]
    fn parked_tables_wait_for_the_next_list_or_frame() {
        let mut shared = SharedTables::default();
        let (a, b) = ((1, (0x1000, 4, 9)), (1, (0x2000, 8, 9)));
        shared.added(5, a, 7, 100, 4);
        shared.added(5, b, 7, 200, 8);
        assert_eq!(shared.dropped(1, 7, 100, true), None);
        assert_eq!(shared.dropped(1, 7, 200, true), None);
        assert_eq!(shared.parked, 2);
        assert_eq!(shared.found(5, a, 7), Some(100));
        assert_eq!(shared.parked, 1);
        assert_eq!(shared.found(5, a, 7), Some(100));
        assert_eq!(shared.dropped(1, 7, 100, true), None);
        assert_eq!(shared.dropped(1, 7, 100, true), None);
        assert!(!shared.unparked(Some((2, 7))));
        assert!(!shared.unparked(Some((1, 8))));
        assert!(shared.unparked(Some((1, 7))));
        assert_eq!(shared.parked, 0);
        shared.gone.sort_unstable();
        assert_eq!(std::mem::take(&mut shared.gone), [(1, 7, 100, 4), (1, 7, 200, 8)]);
        assert_eq!(shared.found(5, a, 7), None);
        shared.added(5, a, 7, 300, 4);
        assert_eq!(shared.dropped(1, 7, 300, true), None);
        assert_eq!(shared.found(6, a, 7), None);
        assert_eq!(shared.gone, [(1, 7, 300, 4)]);
        assert_eq!(shared.parked, 0);
        shared.gone.clear();
        shared.added(6, a, 7, 400, 4);
        assert_eq!(shared.found(7, b, 7), None);
        assert_eq!(shared.dropped(1, 7, 400, true), Some(4));
        assert_eq!(shared.parked, 0);
    }

    #[test]
    fn direct_mesh_grid_limits() {
        use super::direct_mesh_grid;
        assert_eq!(direct_mesh_grid([2047, 2049, 1]), Some(([2047, 2049, 1], 4_194_303)));
        assert_eq!(direct_mesh_grid([2048, 2048, 1]), None);
        assert_eq!(direct_mesh_grid([u32::MAX; 3]), None);
        assert_eq!(direct_mesh_grid([65_536, 1, 1]), Some(([65_535, 1, 1], 65_535)));
        assert_eq!(direct_mesh_grid([4, 0, 2]), Some(([4, 0, 2], 0)));
        assert_eq!(direct_mesh_grid([4, 3, 0]), Some(([4, 3, 0], 0)));
    }

    #[test]
    fn view_address_snapshot_resolves_each_descriptor_once() {
        use super::{RootType, USER_VIEW_ADDRESS, UserData, snapshot_view_addresses};
        let word = |index, slot, dword, kind| UserData { index, slot, dword, root: RootType::Other(kind) };
        let data = [
            word(0, 1, 4, USER_VIEW_ADDRESS + 1),
            word(1, 1, 8, USER_VIEW_ADDRESS),
            word(2, 1, 4, USER_VIEW_ADDRESS),
            word(3, 2, 4, USER_VIEW_ADDRESS + 1),
            word(4, 3, 4, USER_VIEW_ADDRESS + 4),
        ];
        let mut seen = Vec::new();
        let addresses = snapshot_view_addresses(&data, |slot, dword| {
            seen.push((slot, dword));
            (seen.len() as u64) << 32 | u64::from(dword)
        });
        assert_eq!(seen, [(1, 4), (1, 8), (2, 4)]);
        assert_eq!(&*addresses, &[(seen[0], 0x1_0000_0004), (seen[1], 0x2_0000_0008), (seen[2], 0x3_0000_0004)]);
    }

    #[test]
    fn a_frames_pass_runs_share_the_texspk_cap() {
        use super::pass_span_left;
        use std::time::Duration;
        let ms = Duration::from_millis;
        assert_eq!(pass_span_left(ms(16), 8, 0), ms(8));
        assert_eq!(pass_span_left(ms(4), 8, 0), ms(4));
        assert_eq!(pass_span_left(ms(16), 8, 5_000_000), ms(3));
        assert_eq!(pass_span_left(ms(16), 8, 9_000_000), Duration::ZERO);
    }

    #[test]
    fn texspk_cap_scales_with_vram_and_catchup() {
        use super::texspk_cap_ms;
        const GIB: u64 = 1 << 30;
        assert_eq!(texspk_cap_ms(8, Some(12 * GIB), true, false, false), 8);
        assert_eq!(texspk_cap_ms(8, Some(12 * GIB), true, false, true), 24);
        assert_eq!(texspk_cap_ms(8, Some(16 * GIB), true, false, false), 16);
        assert_eq!(texspk_cap_ms(8, Some(16 * GIB), true, false, true), 24);
        assert_eq!(texspk_cap_ms(8, Some(16 * GIB), false, false, true), 8);
        assert_eq!(texspk_cap_ms(8, Some(16 * GIB), true, true, true), 8);
        assert_eq!(texspk_cap_ms(600, Some(16 * GIB), true, false, true), 1000);
    }

    #[test]
    fn staging_budget_scales_with_vram_budget() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;
        assert_eq!(staging_budget_per_frame(None), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(4 * GIB)), 96 * MIB);
        assert_eq!(staging_budget_per_frame(Some(6 * GIB)), 96 * MIB);
        assert_eq!(staging_budget_per_frame(Some(8 * GIB)), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(12 * GIB)), 192 * MIB);
        assert_eq!(staging_budget_per_frame(Some(13 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(14 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(16 * GIB)), 256 * MIB);
        assert_eq!(staging_budget_per_frame(Some(20 * GIB)), 384 * MIB);
        assert_eq!(staging_budget_per_frame(Some(24 * GIB)), 384 * MIB);
        assert_eq!(staging_budget_per_frame(Some(32 * GIB)), 384 * MIB);
    }

    #[test]
    fn a_bakes_record_range_is_read_at_0x78() {
        use super::bake_record_range;
        let mut constants = vec![0u32; 0x80 / 4];
        assert_eq!(bake_record_range(&constants), None);
        constants[0x78 / 4] = 3;
        constants[0x7c / 4] = 7;
        assert_eq!(bake_record_range(&constants), Some((3, 7)));
        constants[0x7c / 4] = 3;
        assert_eq!(bake_record_range(&constants), None);
        constants[0x7c / 4] = 2;
        assert_eq!(bake_record_range(&constants), None);
        constants[0x7c / 4] = 3 + 257;
        assert_eq!(bake_record_range(&constants), None);
        constants[0x7c / 4] = 3 + 256;
        assert_eq!(bake_record_range(&constants), Some((3, 259)));
        assert_eq!(bake_record_range(&constants[..0x78 / 4 + 1]), None);
    }

    #[test]
    fn bake_candidates_are_texture_slots_once() {
        use super::bake_candidates;
        let words = vec![12, 0, 9, 12, 0x3f80_0000, 5, 9, 7];
        assert_eq!(bake_candidates(words, |w| w < 1000 && w != 7), vec![12, 9, 5]);
        let many: Vec<u32> = (1..3000).rev().collect();
        let got = bake_candidates(many, |_| true);
        assert_eq!(got.len(), 1024);
        assert_eq!(got.first(), Some(&2999));
        assert!(bake_candidates(vec![0, 0], |_| true).is_empty());
    }

    #[test]
    fn render_and_depth_targets_stay_alive_until_list_reset() {
        use super::State;
        use crate::object::{S_OK, This};
        use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
        use windows::core::Interface;

        type Release = extern "system" fn(This) -> u32;
        let Some(host) = crate::host::host() else {
            return;
        };
        let _ = host.log_messages();

        let null = std::ptr::null();
        let res_iid = crate::object::guid(
            0x696442be,
            0xa72e,
            0x4059,
            [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad],
        );
        let make_target = |format: u32, flags: u32| -> This {
            let heap_props: [u32; 5] = [1, 0, 0, 0, 0];
            let desc: [u32; 14] = [
                3,
                0,
                0,
                0,
                16,
                0,
                16,
                1 | (1 << 16),
                format,
                1,
                0,
                0,
                flags,
                0,
            ];
            let mut out = null;
            assert_eq!(
                crate::resource::create_committed(
                    null,
                    heap_props.as_ptr().cast(),
                    0,
                    desc.as_ptr().cast(),
                    0,
                    null.cast(),
                    &res_iid,
                    &mut out,
                ),
                S_OK
            );
            out
        };
        let release = |o: This| crate::object::slot::<Release>(o, 0x10)(o);
        let com_refs = |r: &ID3D12Resource| -> u32 {
            unsafe {
                let raw = r.as_raw();
                let unknown = &*(raw as *const *const windows::core::IUnknown_Vtbl);
                ((**unknown).AddRef)(raw);
                ((**unknown).Release)(raw)
            }
        };

        let mut rtv_slot = [0u64; 16];
        let mut dsv_slot = [0u64; 16];
        let rtv = rtv_slot.as_mut_ptr() as u64;
        let dsv = dsv_slot.as_mut_ptr() as u64;

        let rt1 = make_target(28, 1);
        let ds1 = make_target(40, 2);
        crate::descriptor::create_rtv(null, rt1, std::ptr::null(), rtv);
        crate::descriptor::create_dsv(null, ds1, std::ptr::null(), dsv);
        let list = host.new_list().unwrap();
        let mut state = State::default();
        state.set_targets(&list, &[rtv], dsv);
        state.set_targets(&list, &[], 0);
        assert_eq!(release(rt1), 0);
        assert_eq!(release(ds1), 0);
        list.close();
        assert_eq!(
            host.log_messages(),
            None,
            "releasing bound render/depth targets before submission must not trigger D3D12 errors"
        );
        host.execute(&[&list]);
        assert_eq!(
            host.log_messages(),
            None,
            "submitting a list whose bound render/depth targets were released must stay valid"
        );
        list.reset();

        let rt2 = make_target(28, 1);
        let ds2 = make_target(40, 2);
        crate::descriptor::create_rtv(null, rt2, std::ptr::null(), rtv);
        crate::descriptor::create_dsv(null, ds2, std::ptr::null(), dsv);
        let probe_rt = crate::resource::host_resource(rt2).cloned().expect("host RT");
        let probe_ds = crate::resource::host_resource(ds2).cloned().expect("host DS");
        let rt_base = com_refs(&probe_rt);
        let ds_base = com_refs(&probe_ds);
        state.reset(null);
        state.set_targets(&list, &[rtv], dsv);
        state.set_targets(&list, &[], 0);
        assert_eq!(
            com_refs(&probe_rt),
            rt_base + 1,
            "command list must keep bound render target alive after switching targets"
        );
        assert_eq!(
            com_refs(&probe_ds),
            ds_base + 1,
            "command list must keep bound depth target alive after switching targets"
        );
        assert_eq!(release(rt2), 0);
        assert_eq!(release(ds2), 0);
        list.close();
        host.execute(&[&list]);
        assert_eq!(host.log_messages(), None);
        let rt_before_reset = com_refs(&probe_rt);
        let ds_before_reset = com_refs(&probe_ds);
        assert!(rt_before_reset > 1);
        assert!(ds_before_reset > 1);
        list.reset();
        assert_eq!(
            com_refs(&probe_rt),
            rt_before_reset - 1,
            "list reset must release its reference to the bound render target"
        );
        assert_eq!(
            com_refs(&probe_ds),
            ds_before_reset - 1,
            "list reset must release its reference to the bound depth target"
        );
        drop((probe_rt, probe_ds));
    }

    #[test]
    fn rectangle_vertex_bounds_widens_first_plus_count() {
        use super::{VertexView, rectangle_vertex_bounds};
        let view = VertexView {
            address: 0x1000_0000,
            size: 96,
            stride: 16,
        };
        assert_eq!(rectangle_vertex_bounds(view, 3, 1), Some((0x1000_0010, 48, 96)));
        assert_eq!(rectangle_vertex_bounds(view, 3, u32::MAX - 2), None);
        assert_eq!(rectangle_vertex_bounds(view, u32::MAX, 1), None);
        let wrap_addr = VertexView {
            address: u64::MAX - 16,
            ..view
        };
        assert_eq!(rectangle_vertex_bounds(wrap_addr, 3, 2), None);
        assert_eq!(rectangle_vertex_bounds(wrap_addr, 3, 0), None);
        let wide = VertexView {
            size: u32::MAX,
            stride: 0x4000_0000,
            ..view
        };
        assert_eq!(rectangle_vertex_bounds(wide, 3, 0), None);
    }

    #[cfg(windows)]
    fn test_title_list(kind: u32, pipeline: crate::object::This) -> (crate::object::This, crate::object::This) {
        use crate::object::{IUNKNOWN, S_OK};
        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(
            crate::list::create_allocator(null, kind, &IUNKNOWN, &mut allocator),
            S_OK
        );
        let mut list = null;
        assert_eq!(
            crate::list::create_list(null, 0, kind, allocator, pipeline, &IUNKNOWN, &mut list),
            S_OK
        );
        (list, allocator)
    }

    #[cfg(windows)]
    fn test_release(object: crate::object::This) {
        use crate::object::{This, slot};
        assert_eq!(slot::<extern "system" fn(This) -> u32>(object, 0x10)(object), 0);
    }

    #[cfg(windows)]
    fn test_store_pipeline(value: u32) -> crate::object::This {
        use crate::object::{IUNKNOWN, S_OK, This};
        let code = [
            0xBE85_0380,
            0xF408_0202, 0xFA00_0000,
            0xBF8C_C07F,
            0x7E00_02FF, value,
            0xE070_0000, 0x8002_0000,
            0xBF81_0000,
        ];
        let packet = [0u32, 0, 0, 0x0001_0001, 0x0010_0001, 0, 5 << 1];
        let meta = [
            0x403, 36, code.len() as u32, 0, 0, 0x0001_0440,
            0x41, 0x0303, 0, 0, 1, 0x0404, u32::MAX, 0,
        ];
        let code_offset = 64 + size_of_val(&packet) as u32;
        let meta_offset = code_offset + size_of_val(&code) as u32;
        let directory = [
            u32::from_le_bytes(*b"FSPX"), 1, 3, meta_offset + size_of_val(&meta) as u32,
            0, 64, size_of_val(&packet) as u32, 0,
            6, code_offset, size_of_val(&code) as u32, 0,
            7, meta_offset, size_of_val(&meta) as u32, 0,
        ];
        let part_size = directory[3];
        let header = [
            u32::from_le_bytes(*b"DXBC"), 0, 0, 0, 0, 1, 44 + part_size, 1, 36,
            u32::from_le_bytes(*b"ACCC"), part_size,
        ];
        let bytes: Vec<_> = header
            .into_iter()
            .chain(directory)
            .chain(packet)
            .chain(code)
            .chain(meta)
            .flat_map(u32::to_le_bytes)
            .collect();
        #[repr(C)]
        struct ComputeDesc {
            root: This,
            code: *const u8,
            size: usize,
        }
        let null = std::ptr::null();
        let desc = ComputeDesc {
            root: null,
            code: bytes.as_ptr(),
            size: bytes.len(),
        };
        let mut pipeline = null;
        assert_eq!(
            crate::pipeline::create_compute(
                null,
                std::ptr::from_ref(&desc).cast(),
                &IUNKNOWN,
                &mut pipeline
            ),
            S_OK
        );
        let started = std::time::Instant::now();
        while crate::pipeline::host_pipeline(pipeline).is_none() {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(10),
                "the host did not make the compute pipeline"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        pipeline
    }

    #[cfg(windows)]
    #[test]
    fn clear_state_switches_compute_pipeline_without_losing_recorded_work() {
        use crate::object::{HRESULT, IUNKNOWN, S_OK, This, slot};
        let Some(host) = crate::host::host() else {
            return;
        };
        let _ = host.log_messages();
        let expected = [0x1357_9bdfu32, 0x2468_ace0];
        let [a, b] = expected.map(test_store_pipeline);
        let (list, allocator) = test_title_list(2, a);

        let heap_desc: [u32; 8] = [0, 64, 1, 1, 0, 0, 0, 0];
        let mut heap = std::ptr::null();
        assert_eq!(
            crate::descriptor::create_heap(std::ptr::null(), heap_desc.as_ptr().cast(), &IUNKNOWN, &mut heap),
            S_OK
        );
        let start = crate::descriptor::heap(heap).start;
        let handles = [start, start + 32];
        let buffers = [crate::resource::test_buffer(64), crate::resource::test_buffer(64)];
        let ptrs = buffers.map(|buf| {
            let (ptr, _) = crate::resource::buffer_bytes(buf).expect("test buffer bytes");
            unsafe { ptr.write_bytes(0, 64) };
            ptr
        });
        let uav = [39u32, 1, 0, 0, 1, 0, 0, 0, 1, 0];
        let heaps = slot::<extern "system" fn(This, u32, *const This)>(list, 0x100);
        let table = slot::<extern "system" fn(This, u32, u64)>(list, 0x118);
        let dispatch = slot::<extern "system" fn(This, u32, u32, u32)>(list, 0x70);
        let record = |buffer, handle| {
            let null = std::ptr::null();
            crate::descriptor::create_uav(null, buffer, null, &uav, handle);
            heaps(list, 1, &heap);
            table(list, 0, handle);
            dispatch(list, 1, 1, 1);
        };
        record(buffers[0], handles[0]);
        slot::<extern "system" fn(This, This)>(list, 0x58)(list, b);
        record(buffers[1], handles[1]);
        assert_eq!(slot::<extern "system" fn(This) -> HRESULT>(list, 0x48)(list), S_OK);
        test_release(a);
        test_release(b);
        host.execute(&[crate::list::host_list(list).expect("host list")]);
        assert_eq!(host.log_messages(), None);

        let results = ptrs.map(|ptr| unsafe { ptr.cast::<u32>().read_volatile() });
        assert_eq!(results, expected);
        for object in [list, allocator, heap, buffers[0], buffers[1]] {
            test_release(object);
        }
    }

    #[cfg(windows)]
    #[test]
    fn clear_state_clears_graphics_bindings_retains_allocations_and_ignores_closed() {
        use super::FreshTable;
        use crate::object::{HRESULT, S_OK, This, slot};
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

        let Some(host) = crate::host::host() else {
            return;
        };
        let _ = host.log_messages();
        let null = std::ptr::null();
        let (list, allocator) = test_title_list(0, null);
        crate::list::with_state(list, |host_list, state| {
            state.pipeline = 1;
            state.set_sample_mask(0x3);
            state.heaps = [0x100, 0x200];
            state.set_constants(false, 0, &[5], 0);
            state.set_view(true, 0, 7);
            state.vertex[0].address = 8;
            state.index.address = 16;
            state.targets.push(1);
            state.depth = 1;
            state.depth_state = 0x10;
            state.targets_synced = true;
            state.last_depth_state = 0x10;
            state.set_topology(host_list, 4);
            state.set_viewports(
                host_list,
                &[D3D12_VIEWPORT {
                    Width: 1.0,
                    Height: 1.0,
                    MaxDepth: 1.0,
                    ..Default::default()
                }],
            );
            state.set_scissors(
                host_list,
                &[RECT { right: 1, bottom: 1, ..Default::default() }],
            );
            state.set_blend_factor(host_list, Some(&[0.5; 4]));
            state.set_stencil_ref(host_list, 1);
            state.set_depth_bounds(host_list, 0.25, 0.75);
            state.host_pipeline = 1;
            state.host_roots = [1; 2];
            state.host_heaps = [1; 2];
            state.host_heaps_set = true;
            state.fresh_tables.insert(
                (1, 2, 3),
                FreshTable {
                    first: 4,
                    epoch: 5,
                    ready: Vec::new(),
                },
            );
            state.root_views.insert((0x1000, 1), (2, 3, 4, 5));
        });

        let clear = slot::<extern "system" fn(This, This)>(list, 0x58);
        clear(list, null);
        crate::list::with_state(list, |_, state| {
            assert_eq!(state.pipeline, 0);
            assert_eq!(state.sample_mask, None);
            assert_eq!(state.heaps, [0; 2]);
            assert!(state.graphics.is_empty() && state.compute.is_empty());
            assert!(state.vertex.iter().all(|v| v.address == 0));
            assert_eq!(state.index.address, 0);
            assert!(state.targets.is_empty());
            assert_eq!(state.depth, 0);
            assert_eq!(state.depth_state, 0);
            assert!(!state.targets_synced);
            assert_eq!(state.last_depth_state, 0);
            assert_eq!(state.topology, 0);
            assert!(!state.topology_set);
            assert!(state.host_targets.is_none());
            assert!(state.target_bounds.is_none());
            assert!(state.viewports.is_empty());
            assert!(state.scissors.is_empty() && state.host_scissors.is_empty());
            assert_eq!(state.blend, None);
            assert_eq!(state.stencil, None);
            assert_eq!(state.depth_bounds, None);
            assert_eq!(state.host_pipeline, 0);
            assert_eq!(state.host_roots, [0; 2]);
            assert_eq!(state.host_heaps, [0; 2]);
            assert!(!state.host_heaps_set);
            assert_eq!(state.fresh_tables.get(&(1, 2, 3)).map(|t| t.first), Some(4));
            assert_eq!(state.root_views.get(&(0x1000, 1)), Some(&(2, 3, 4, 5)));
        });

        let pso = test_store_pipeline(0x1111_2222);
        assert_eq!(slot::<extern "system" fn(This) -> HRESULT>(list, 0x48)(list), S_OK);
        clear(list, pso);
        crate::list::with_state(list, |_, state| {
            assert_eq!(state.pipeline, 0);
        });
        assert_eq!(host.log_messages(), None);

        assert_eq!(
            slot::<extern "system" fn(This, This, This) -> HRESULT>(list, 0x50)(list, allocator, null),
            S_OK
        );
        clear(list, pso);
        crate::list::with_state(list, |_, state| {
            assert_eq!(state.pipeline, pso as usize);
        });
        assert_eq!(slot::<extern "system" fn(This) -> HRESULT>(list, 0x48)(list), S_OK);
        assert_eq!(host.log_messages(), None);

        test_release(pso);
        test_release(list);
        test_release(allocator);
    }
}

#[cfg(test)]
mod scissor_clamp_tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob};
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
    use windows::core::s;

    #[test]
    fn scissors_clamp_to_smallest_target_and_preserve_unbounded_draws() {
        let full_1440p = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        assert_eq!(clamp_scissor(full_1440p, None), full_1440p);
        assert_eq!(
            clamp_scissor(full_1440p, Some((1706, 960))),
            RECT { left: 0, top: 0, right: 1706, bottom: 960 }
        );
        let inside = RECT { left: 531, top: 0, right: 1200, bottom: 800 };
        assert_eq!(clamp_scissor(inside, Some((1706, 960))), inside);
        let straddling = RECT { left: 531, top: 0, right: 1789, bottom: 1337 };
        assert_eq!(
            clamp_scissor(straddling, Some((1706, 960))),
            RECT { left: 531, top: 0, right: 1706, bottom: 960 }
        );
        let negative = RECT { left: -16, top: -8, right: 2560, bottom: 1440 };
        assert_eq!(
            clamp_scissor(negative, Some((1706, 960))),
            RECT { left: 0, top: 0, right: 1706, bottom: 960 }
        );
        let outside = RECT { left: 1800, top: 1000, right: 2560, bottom: 1440 };
        assert_eq!(
            clamp_scissor(outside, Some((1706, 960))),
            RECT { left: 1706, top: 960, right: 1706, bottom: 960 }
        );
    }

    #[test]
    fn oversized_2560x1440_viewport_and_scissor_on_1706x960_target_runs_cleanly() {
        unsafe {
            let mut dbg: Option<ID3D12Debug> = None;
            if std::env::var_os("LEILA_TEST_DEBUG_LAYER").is_some_and(|v| v == "1")
                && D3D12GetDebugInterface(&mut dbg).is_ok()
                && let Some(d) = &dbg
            {
                d.EnableDebugLayer();
            }
        }
        let Some(host) = crate::host::host() else {
            return;
        };

        let make_title_rt = |width: u64, height: u32, mips: u16| -> This {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Alignment: 0,
                Width: width,
                Height: height,
                DepthOrArraySize: 1,
                MipLevels: mips,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            };
            let mut out: This = std::ptr::null();
            let hr = crate::resource::create_committed(
                std::ptr::null(),
                (&raw const heap).cast(),
                0,
                (&raw const desc).cast(),
                0x4,
                std::ptr::null(),
                &crate::resource::PAGEABLE_IIDS[0],
                &mut out,
            );
            assert_eq!(hr, crate::object::S_OK);
            out
        };
        let rt_960 = make_title_rt(1706, 960, 1);
        let rt_1440 = make_title_rt(2560, 1440, 1);
        let rt_mipped = make_title_rt(2048, 2048, 4);
        let mut rtv_slots = vec![[0u64; 16]; 3];
        let h_960 = rtv_slots[0].as_mut_ptr() as u64;
        let h_1440 = rtv_slots[1].as_mut_ptr() as u64;
        let h_mip2 = rtv_slots[2].as_mut_ptr() as u64;
        crate::descriptor::create_rtv(std::ptr::null(), rt_960, std::ptr::null(), h_960);
        crate::descriptor::create_rtv(std::ptr::null(), rt_1440, std::ptr::null(), h_1440);
        let mip2_desc = [28u32, 4, 2, 0, 0, 0];
        crate::descriptor::create_rtv(std::ptr::null(), rt_mipped, &mip2_desc, h_mip2);

        let vp_1440 = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 2560.0,
            Height: 1440.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let sc_1440 = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let sc_960 = RECT { left: 0, top: 0, right: 1706, bottom: 960 };

        let list1 = host.new_list().expect("host list");
        let mut state = State::default();
        state.set_viewports(&list1, &[vp_1440]);
        state.set_scissors(&list1, &[sc_1440]);
        assert_eq!(state.host_scissors, vec![sc_1440]);
        state.set_targets(&list1, &[h_960], 0);
        assert_eq!(state.scissors, vec![sc_1440], "title scissor must remain untouched");
        assert_eq!(state.target_bounds, Some((1706, 960)));
        assert_eq!(state.host_scissors, vec![sc_960], "host scissor must clamp to 1706x960 target");

        state.set_targets(&list1, &[h_1440], 0);
        assert_eq!(state.target_bounds, Some((2560, 1440)));
        assert_eq!(state.host_scissors, vec![sc_1440]);

        state.set_targets(&list1, &[h_1440, h_960], 0);
        assert_eq!(state.target_bounds, Some((1706, 960)));
        assert_eq!(state.host_scissors, vec![sc_960]);

        state.set_targets(&list1, &[h_mip2], 0);
        assert_eq!(state.target_bounds, Some((512, 512)));
        assert_eq!(state.host_scissors, vec![RECT { left: 0, top: 0, right: 512, bottom: 512 }]);

        state.set_targets(&list1, &[h_960], 0);
        state.set_scissors(&list1, &[sc_1440]);
        assert_eq!(state.host_scissors, vec![sc_960]);
        list1.close();

        let list2 = host.new_list().expect("second host list");
        state.replay(&list2);
        assert_eq!(state.target_bounds, Some((1706, 960)));
        assert_eq!(state.host_scissors, vec![sc_960]);
        list2.close();

        state.reset(std::ptr::null());
        assert_eq!(state.target_bounds, None);
        assert!(state.host_scissors.is_empty());
        let list3 = host.new_list().expect("third host list");
        state.set_scissors(&list3, &[sc_1440]);
        assert_eq!(state.host_scissors, vec![sc_1440], "after reset, unbounded scissors must not stay clamped");
        list3.close();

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

        const SHADER: &[u8] = br#"
#define RS "RootFlags(0)"
[RootSignature(RS)]
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 uv = float2((id << 1) & 2, id & 2);
    return float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
}
[RootSignature(RS)]
float4 ps() : SV_Target { return float4(0, 1, 0, 1); }
"#;
        unsafe {
            let compile = |entry, target| -> ID3DBlob {
                let mut blob = None;
                D3DCompile(SHADER.as_ptr().cast(), SHADER.len(), s!("sc"), None, None, entry, target, 0, 0, &mut blob, None).unwrap();
                blob.unwrap()
            };
            let (vs, ps) = (compile(s!("vs"), s!("vs_5_1")), compile(s!("ps"), s!("ps_5_1")));
            let vs_bytes = std::slice::from_raw_parts(vs.GetBufferPointer().cast::<u8>(), vs.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, vs_bytes).unwrap();
            let mut pso_desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.GetBufferPointer(), BytecodeLength: vs.GetBufferSize() },
                PS: D3D12_SHADER_BYTECODE { pShaderBytecode: ps.GetBufferPointer(), BytecodeLength: ps.GetBufferSize() },
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            pso_desc.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
            pso_desc.BlendState.RenderTarget[0].RenderTargetWriteMask = 0xf;
            let pso: ID3D12PipelineState = device.CreateGraphicsPipelineState(&pso_desc).unwrap();

            let clear = D3D12_CLEAR_VALUE {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.0; 4] },
            };
            let mut target: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: 1706,
                        Height: 960,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    Some(&clear),
                    &mut target,
                )
                .unwrap();
            let target = target.unwrap();
            let rtv_heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .unwrap();
            let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateRenderTargetView(&target, None, rtv);

            let mut readback: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut readback,
                )
                .unwrap();
            let readback = readback.unwrap();

            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso).unwrap();

            let bounds = rtv_bounds(&target, None);
            assert_eq!(bounds, Some((1706, 960)));
            let clamped = clamp_scissor(sc_1440, bounds);
            assert_eq!(clamped, sc_960);

            list.ClearRenderTargetView(rtv, &[0.0; 4], None);
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.SetGraphicsRootSignature(&root);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.RSSetViewports(&[vp_1440]);
            list.RSSetScissorRects(&[clamped]);
            list.DrawInstanced(3, 1, 0, 0);

            if let Some(q) = &info {
                let mut bad = Vec::new();
                for i in 0..q.GetNumStoredMessages() {
                    let mut size = 0;
                    if q.GetMessage(i, None, &mut size).is_err() || size == 0 {
                        continue;
                    }
                    let mut buf = vec![0u64; size.div_ceil(8)];
                    let m = buf.as_mut_ptr().cast::<D3D12_MESSAGE>();
                    if q.GetMessage(i, Some(m), &mut size).is_ok()
                        && ((*m).Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0
                            || (*m).ID == D3D12_MESSAGE_ID_DRAW_POTENTIALLY_OUTSIDE_OF_VALID_RENDER_AREA)
                    {
                        let text = std::slice::from_raw_parts((*m).pDescription, (*m).DescriptionByteLength);
                        bad.push(format!("id={} sev={}: {}", (*m).ID.0, (*m).Severity.0, String::from_utf8_lossy(text).trim_end_matches('\0')));
                    }
                }
                q.ClearStoredMessages();
                assert!(bad.is_empty(), "unexpected D3D12 draw validation messages: {bad:?}");
            }

            list.ResourceBarrier(&[crate::host::transition(
                &target,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&target),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&readback),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            Width: 1,
                            Height: 1,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            let box_ = D3D12_BOX { left: 1705, top: 959, front: 0, right: 1706, bottom: 960, back: 1 };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, Some(&box_));
            list.Close().unwrap();

            let cmd: ID3D12CommandList = list.cast().unwrap();
            queue.ExecuteCommandLists(&[Some(cmd)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, event).unwrap();
            WaitForSingleObject(event, INFINITE);

            assert!(device.GetDeviceRemovedReason().is_ok());
            let mut ptr = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut ptr)).unwrap();
            let pixel = ptr.cast::<[u8; 4]>().read();
            readback.Unmap(0, None);
            assert_eq!(pixel, [0, 255, 0, 255]);

            for r in [rt_960, rt_1440, rt_mipped] {
                crate::object::slot::<extern "system" fn(This) -> u32>(r, 0x10)(r);
            }
        }
    }
}

#[cfg(test)]
mod record_hash_tests {
    use super::{Few, RecordHash};

    #[test]
    fn a_few_things_are_kept_in_order_however_many() {
        for n in 0..10u32 {
            let mut few: Few<u32, 4> = Few::default();
            (0..n).for_each(|i| few.push(n - i));
            assert_eq!(few.to_vec(), (0..n).map(|i| n - i).collect::<Vec<_>>());
            few.sort_unstable();
            assert_eq!(few.to_vec(), (1..=n).collect::<Vec<_>>());
        }
    }

    #[test]
    fn records_that_differ_hash_apart() {
        let of = |records: &[[u32; 3]]| {
            let mut h = RecordHash::default();
            records.iter().for_each(|r| h.add(*r));
            h.0
        };
        let mut seen = std::collections::HashSet::new();
        for a in 0..64u32 {
            for b in 0..64u32 {
                for c in [0, 1, 0x8000_0000, u32::MAX] {
                    assert!(seen.insert(of(&[[a, b, c]])));
                    assert!(seen.insert(of(&[[1, 2, 3], [a, b, c]])));
                    assert!(seen.insert(of(&[[a, b, c], [1, 2, 3], [0, 0, 0]])));
                }
            }
        }
        assert!(seen.insert(of(&[])));
        let zeros: Vec<u64> = (2..100).map(|n| of(&vec![[0; 3]; n])).collect();
        assert!(zeros.iter().all(|h| seen.insert(*h)));
    }

    #[test]
    fn bake_pass_budget_skips_full_heap_when_sources_on() {
        assert_eq!(super::resolve_bake_ms(None, true), 0);
        assert_eq!(super::resolve_bake_ms(None, false), 1500);
        assert_eq!(super::resolve_bake_ms(Some(250), true), 250);
        assert_eq!(super::resolve_bake_ms(Some(0), false), 0);
    }
}

#[cfg(test)]
mod zero_alloc_tests {
    use super::{Few, FreshTable, ReadyReader, host_signature};

    #[test]
    fn fresh_table_fits_single_cache_line_bucket() {
        const { assert!(std::mem::size_of::<ReadyReader>() <= 24); }
        const { assert!(std::mem::size_of::<FreshTable>() <= 48); }
        const { assert!(std::mem::size_of::<((u64, u32, u64), FreshTable)>() <= 64); }
    }

    #[test]
    fn ready_reader_layout_and_fresh_table_matching_and_clearing() {
        const { assert!(std::mem::size_of::<ReadyReader>() <= 24); }

        let mut table = FreshTable { first: 10, epoch: 0, ready: Vec::new() };
        assert_eq!(table.ready.capacity(), 0);
        let r = |plan: usize, direct_len: u32, stores: bool, tested_depth: usize| ReadyReader {
            plan,
            tested_depth,
            direct_len,
            stores,
            depth: false,
        };

        let r0 = r(0x1000, 4, false, 0);
        let r1 = r(0x1000, 4, true, 0);
        let r2 = r(0x1000, 5, false, 0);
        let r3 = r(0x1000, 4, false, 0xdead);

        assert_eq!(table.find_ready(1, &r0), None);
        table.note_ready(1, r0, false);
        assert_eq!(table.find_ready(1, &r0), Some(false));
        assert_eq!(table.find_ready(1, &ReadyReader { depth: true, ..r0 }), Some(false));
        assert_eq!(table.find_ready(1, &r1), None);
        assert_eq!(table.find_ready(1, &r2), None);
        assert_eq!(table.find_ready(1, &r3), None);

        table.note_ready(1, r1, false);
        table.note_ready(1, r2, true);
        table.note_ready(1, r3, true);
        assert_eq!(table.ready.len(), 4);
        assert_eq!(table.find_ready(1, &r2), Some(true));
        assert_eq!(table.find_ready(1, &r3), Some(true));

        for i in 4..20usize {
            table.note_ready(1, r(0x2000 + i, 1, false, 0), i % 2 == 0);
        }
        assert_eq!(table.ready.len(), 16);
        assert_eq!(table.find_ready(1, &r(0x2000 + 15, 1, false, 0)), Some(false));
        assert_eq!(table.find_ready(1, &r(0x2000 + 16, 1, false, 0)), None);

        let cap = table.ready.capacity();
        assert_eq!(table.find_ready(2, &r0), None);
        table.note_ready(2, r3, true);
        assert_eq!(table.epoch, 2);
        assert_eq!(table.ready.len(), 1);
        assert_eq!(table.ready.capacity(), cap);
        assert_eq!(table.find_ready(2, &r3), Some(true));
        assert_eq!(table.find_ready(2, &r0), None);
        assert_eq!(table.find_ready(1, &r3), None);
    }

    #[test]
    fn few_dedup_and_eq_preserve_inline_invariant() {
        let mut a: Few<u32, 4> = Few::default();
        a.dedup();
        assert!(a.is_empty() && a.many.is_empty());
        a.push(9);
        a.dedup();
        assert_eq!(&*a, &[9]);
        assert!(a.many.is_empty());

        let mut b: Few<u32, 4> = Few::default();
        for x in [1, 1, 2, 2] {
            b.push(x);
        }
        assert!(b.many.is_empty());
        b.dedup();
        assert_eq!(&*b, &[1, 2]);
        assert!(b.many.is_empty());
        assert_eq!(format!("{b:?}"), "[1, 2]");

        let mut exact: Few<u32, 4> = Few::default();
        for x in [1, 2, 3, 4] {
            exact.push(x);
        }
        assert!(exact.many.is_empty());
        exact.dedup();
        assert_eq!(&*exact, &[1, 2, 3, 4]);
        assert!(exact.many.is_empty());

        let mut spilled: Few<u32, 4> = Few::default();
        for x in [1, 1, 2, 3, 4, 4, 5] {
            spilled.push(x);
        }
        assert!(!spilled.many.is_empty());
        spilled.dedup();
        assert_eq!(&*spilled, &[1, 2, 3, 4, 5]);
        assert!(!spilled.many.is_empty());

        let mut shrink_exact: Few<u32, 4> = Few::default();
        for x in [1, 1, 2, 3, 4] {
            shrink_exact.push(x);
        }
        assert!(!shrink_exact.many.is_empty());
        shrink_exact.dedup();
        assert_eq!(&*shrink_exact, &[1, 2, 3, 4]);
        assert!(shrink_exact.many.is_empty());
        assert_eq!(shrink_exact, exact);
        assert_ne!(shrink_exact, b);
        shrink_exact.push(5);
        assert_eq!(&*shrink_exact, &[1, 2, 3, 4, 5]);
        assert!(!shrink_exact.many.is_empty());
        assert_eq!(shrink_exact, spilled);

        let mut all_eq: Few<u32, 4> = Few::default();
        for _ in 0..7 {
            all_eq.push(7);
        }
        assert!(!all_eq.many.is_empty());
        all_eq.dedup();
        assert_eq!(&*all_eq, &[7]);
        assert!(all_eq.many.is_empty());
        all_eq.push(8);
        assert_eq!(&*all_eq, &[7, 8]);
        assert!(all_eq.many.is_empty());
        assert_ne!(all_eq, b);
    }

    #[test]
    fn host_signature_shares_static_com_pointer_across_threads() {
        use windows::core::Interface;

        if crate::host::host().is_none() {
            return;
        }
        const THREADS: usize = 4;
        const DRAW: u32 = 0;
        const DISPATCH: u32 = 2;

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    let draw_first = host_signature(DRAW, 16).expect("draw signature");
                    let disp_first = host_signature(DISPATCH, 12).expect("dispatch signature");
                    let draw_raw = draw_first.as_raw() as usize;
                    let disp_raw = disp_first.as_raw() as usize;
                    for _ in 0..32 {
                        let d = host_signature(DRAW, 16).expect("cached draw signature");
                        let c = host_signature(DISPATCH, 12).expect("cached dispatch signature");
                        assert_eq!(d.as_raw() as usize, draw_raw);
                        assert_eq!(c.as_raw() as usize, disp_raw);
                    }
                    (draw_raw, disp_raw)
                })
            })
            .collect();

        let results: Vec<_> = handles
            .into_iter()
            .map(|h| h.join().expect("worker thread should exit cleanly"))
            .collect();
        let expected = results[0];
        assert_ne!(expected.0, 0);
        assert_ne!(expected.1, 0);
        assert_ne!(expected.0, expected.1);
        for &r in &results[1..] {
            assert_eq!(r, expected);
        }

        let sig = host_signature(DRAW, 16).expect("main thread draw signature");
        assert_eq!(sig.as_raw() as usize, expected.0);
        let refs_before = crate::host::references(sig);
        for _ in 0..64 {
            let hit = host_signature(DRAW, 16).expect("hot draw signature");
            assert_eq!(hit.as_raw() as usize, expected.0);
        }
        assert_eq!(crate::host::references(sig), refs_before);
    }

    #[test]
    #[ignore]
    fn draw_zero_alloc_bench() {
        use std::collections::HashMap;
        use std::hash::BuildHasherDefault;
        use std::hint::black_box;
        use std::sync::Arc;
        use std::time::Instant;

        const DRAWS: usize = 250_000;
        let keys: [(usize, u64); 16] =
            std::array::from_fn(|i| (0x7fff_0000usize, 0x1_0000_0000u64 + (i as u64) * 0x1000));
        let shadows: [Arc<u64>; 16] = std::array::from_fn(|i| Arc::new(i as u64 + 1));

        let mut base_map: HashMap<(usize, u64), (u32, Option<Arc<u64>>)> = HashMap::new();
        let mut fast_map: HashMap<
            (usize, u64),
            (u32, Option<Arc<u64>>),
            BuildHasherDefault<crate::host::AddressHash>,
        > = HashMap::default();
        for (i, (&key, shadow)) in keys.iter().zip(&shadows).enumerate() {
            base_map.insert(key, (i as u32, Some(shadow.clone())));
            fast_map.insert(key, (i as u32, Some(shadow.clone())));
        }

        let mut base_ready: Vec<((usize, usize, bool, usize), bool)> = Vec::new();
        let mut base_acc = 0u64;
        let t_base = Instant::now();
        for i in 0..DRAWS {
            let mut sel: Vec<u32> = vec![3, 1, 3];
            sel.sort_unstable();
            sel.dedup();
            base_acc = base_acc.wrapping_add(u64::from(*sel.last().unwrap_or(&0)));
            let reader = (0x8000usize + (i & 3), 6usize, false, 0x5000usize);
            if i & 7 == 0 {
                base_ready.clear();
            }
            if let Some((_, depth)) = base_ready.iter().find(|(r, _)| *r == reader) {
                base_acc = base_acc.wrapping_add(u64::from(*depth));
            } else if base_ready.len() < 16 {
                base_ready.push((reader, false));
            }
            let lookup = black_box(keys[i & 15]);
            if let Some((slot, shadow)) = base_map.get(&lookup) {
                let cloned = shadow.clone();
                base_acc = base_acc
                    .wrapping_add(u64::from(*slot))
                    .wrapping_add(cloned.as_deref().copied().unwrap_or(0));
            }
        }
        black_box(base_acc);
        let base_ns = t_base.elapsed().as_nanos() as f64;

        let mut fast_table = FreshTable { first: 0, epoch: 0, ready: Vec::new() };
        let mut fast_acc = 0u64;
        let t_fast = Instant::now();
        for i in 0..DRAWS {
            let mut sel: Few<u32, 16> = Few::default();
            sel.push(3);
            sel.push(1);
            sel.push(3);
            if sel.len() > 1 {
                sel.sort_unstable();
                sel.dedup();
            }
            fast_acc = fast_acc.wrapping_add(u64::from(*sel.last().unwrap_or(&0)));
            let epoch = (i >> 3) as u64 + 1;
            let reader = ReadyReader {
                plan: 0x8000usize + (i & 3),
                tested_depth: 0x5000usize,
                direct_len: 6,
                stores: false,
                depth: false,
            };
            if let Some(depth) = fast_table.find_ready(epoch, &reader) {
                fast_acc = fast_acc.wrapping_add(u64::from(depth));
            } else {
                fast_table.note_ready(epoch, reader, false);
            }
            let lookup = black_box(keys[i & 15]);
            if let Some(&(slot, ref shadow)) = fast_map.get(&lookup) {
                fast_acc = fast_acc
                    .wrapping_add(u64::from(slot))
                    .wrapping_add(shadow.as_deref().copied().unwrap_or(0));
            }
        }
        black_box(fast_acc);
        assert_eq!(base_acc, fast_acc);
        let fast_ns = t_fast.elapsed().as_nanos() as f64;

        println!(
            "Per-draw state ({DRAWS} draws): baseline(Vec+SipHash+Arc::clone+40B)={:.1} ns/draw | zero_alloc(Few+AddressHash+borrow+24B)={:.1} ns/draw | speedup={:.2}x",
            base_ns / DRAWS as f64,
            fast_ns / DRAWS as f64,
            base_ns / fast_ns
        );
    }
}

#[cfg(test)]
mod root_cbv_tests {
    use super::root_view_len;
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_SHADER_BYTECODE, ID3D12PipelineState,
        ID3D12RootSignature,
    };
    use windows::core::s;
    use crate::memcalls::sys::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc,
        VirtualFree,
    };

    #[test]
    fn root_cbv_scratch_small_registered_and_aligned_loose_read_exact_bytes() {
        let Some(host) = crate::host::host() else {
            return;
        };

        let window = crate::shadow::TEST_WINDOW as usize;
        let reserve_len = 3 * window;
        const PAGE: usize = 4096;
        let base = unsafe { VirtualAlloc(std::ptr::null(), reserve_len, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(base, 0);
        let cell0 = (base + window - 1) & !(window - 1);
        let cell1 = cell0 + window;
        assert!(cell1 + window <= base + reserve_len);

        for page in [cell0, cell1 - PAGE, cell0 + 0x1_0000] {
            let p = unsafe { VirtualAlloc(page as *mut _, PAGE, MEM_COMMIT, PAGE_READWRITE) } as usize;
            assert_eq!(p, page);
        }

        const UNALIGNED_OFF: usize = 0x10;
        let unaligned = cell0 + UNALIGNED_OFF;
        let near_end_unaligned = cell1 - PAGE + UNALIGNED_OFF;
        const COMMITTED_WORDS: usize = (PAGE - UNALIGNED_OFF) / 4;
        const READ_WORDS: usize = 1040;
        let expected_word = |i: usize| -> u32 { 0x5a00_0001u32.wrapping_add((i as u32).wrapping_mul(0x0101_0003)) };
        let expected_near_end = |i: usize| -> u32 { 0x7c00_0001u32.wrapping_add((i as u32).wrapping_mul(0x0001_0007)) };
        unsafe {
            let s0 = std::slice::from_raw_parts_mut(unaligned as *mut u32, COMMITTED_WORDS);
            for (i, slot) in s0.iter_mut().enumerate() {
                *slot = expected_word(i);
            }
            let s1 = std::slice::from_raw_parts_mut(near_end_unaligned as *mut u32, COMMITTED_WORDS);
            for (i, slot) in s1.iter_mut().enumerate() {
                *slot = expected_near_end(i);
            }
            let reg_words = std::slice::from_raw_parts_mut((cell0 + 0x1_0000) as *mut u32, PAGE / 4);
            for (i, slot) in reg_words.iter_mut().enumerate() {
                *slot = 0xa300_0000u32.wrapping_add(i as u32);
            }
        }

        const SHADER: &[u8] = br#"
#define RS "RootConstants(num32BitConstants=1, b1), CBV(b0), UAV(u0)"
cbuffer Params : register(b1) { uint dword_count; };
cbuffer Cb : register(b0) { uint4 cb_data[260]; };
RWStructuredBuffer<uint> out_buf : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void cs(uint3 tid : SV_DispatchThreadID) {
    uint i = tid.x;
    if (i < dword_count) {
        uint4 v = cb_data[i >> 2];
        uint lane = i & 3;
        out_buf[i] = lane == 0 ? v.x : (lane == 1 ? v.y : (lane == 2 ? v.z : v.w));
    }
}
"#;
        let (root_sig, pso) = unsafe {
            let mut blob: Option<ID3DBlob> = None;
            D3DCompile(
                SHADER.as_ptr().cast(),
                SHADER.len(),
                s!("root_cbv"),
                None,
                None,
                s!("cs"),
                s!("cs_5_1"),
                0,
                0,
                &mut blob,
                None,
            )
            .expect("compile compute shader");
            let cs = blob.unwrap();
            let cs_bytes = std::slice::from_raw_parts(cs.GetBufferPointer().cast::<u8>(), cs.GetBufferSize());
            let root_sig: ID3D12RootSignature = host.device.CreateRootSignature(0, cs_bytes).expect("root signature");
            let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root_sig),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: cs.GetBufferPointer(),
                    BytecodeLength: cs.GetBufferSize(),
                },
                ..Default::default()
            };
            let pso: ID3D12PipelineState = host.device.CreateComputePipelineState(&pso_desc).expect("compute PSO");
            (root_sig, pso)
        };

        let run_readback = |list: &crate::host::HostList, cbv_gpu: u64, dword_count: usize| -> Vec<u32> {
            assert!(dword_count > 0 && dword_count <= READ_WORDS);
            let (out_buf, out_ptr) = host.shared_buffer((dword_count * 4) as u64).expect("shared UAV");
            unsafe {
                list.list.SetComputeRootSignature(&root_sig);
                list.list.SetPipelineState(&pso);
                list.list.SetComputeRoot32BitConstant(0, dword_count as u32, 0);
                list.list.SetComputeRootConstantBufferView(1, cbv_gpu);
                list.list.SetComputeRootUnorderedAccessView(2, out_buf.GetGPUVirtualAddress());
                list.list.Dispatch(dword_count.div_ceil(64) as u32, 1, 1);
            }
            list.close();
            host.execute(&[list]);
            assert_eq!(host.log_messages(), None);
            unsafe { std::slice::from_raw_parts(out_ptr.cast::<u32>(), dword_count).to_vec() }
        };

        let is_grow = crate::shadow::is_grow_for_test();

        assert_eq!(crate::shadow::loose_covering(unaligned as u64), None);
        let list = host.new_list().expect("host list");
        let (gpu, refreshed) = root_view_len(&list, unaligned as u64, false).expect("unaligned loose root CBV");
        assert_eq!(refreshed, None, "unaligned loose root CBV must go through scratch");
        assert_eq!(gpu % 256, 0, "scratch root CBV GPU VA must be 256-byte aligned");
        if !is_grow {
            assert_eq!(
                crate::shadow::loose_covering(unaligned as u64),
                None,
                "unaligned loose root CBV must not allocate any LOOSE window"
            );
        }
        let avail1 = crate::shadow::expected_root_cbv_scratch_len(unaligned as u64);
        let words1 = READ_WORDS.min((avail1 / 4) as usize);
        let got = run_readback(&list, gpu, words1);
        for (i, &w) in got[..COMMITTED_WORDS].iter().enumerate() {
            assert_eq!(w, expected_word(i), "committed word mismatch at index {i}");
        }
        assert!(
            got[COMMITTED_WORDS..].iter().all(|&w| w == 0),
            "bytes past uncommitted page boundary must be zero-filled"
        );

        if !is_grow {
            assert_eq!(crate::shadow::loose_covering(near_end_unaligned as u64), None);
        }
        let list_near = host.new_list().expect("host list near cell end");
        let (gpu_near, refreshed_near) =
            root_view_len(&list_near, near_end_unaligned as u64, false).expect("near-end unaligned loose root CBV");
        assert_eq!(refreshed_near, None);
        assert_eq!(gpu_near % 256, 0);
        if !is_grow {
            assert_eq!(crate::shadow::loose_covering(near_end_unaligned as u64), None);
        }
        let avail_near = crate::shadow::expected_root_cbv_scratch_len(near_end_unaligned as u64);
        let words_near = READ_WORDS.min((avail_near / 4) as usize);
        let got_near = run_readback(&list_near, gpu_near, words_near);
        for (i, &w) in got_near[..COMMITTED_WORDS].iter().enumerate() {
            assert_eq!(w, expected_near_end(i), "near-end committed word mismatch at index {i}");
        }
        assert!(
            got_near[COMMITTED_WORDS..].iter().all(|&w| w == 0),
            "bytes past uncommitted cell boundary must be zero-filled"
        );

        let reg_start = (cell0 + 0x1_0000) as u64;
        let reg_len = PAGE as u64;
        crate::shadow::register(0x2024_d001, reg_start, reg_len);

        let list2 = host.new_list().expect("host list 2");
        let (gpu_reg_aligned, len_reg_aligned) =
            root_view_len(&list2, reg_start, false).expect("aligned registered root CBV");
        assert_eq!(gpu_reg_aligned % 256, 0);
        assert_eq!(len_reg_aligned, Some(reg_len));
        if !is_grow {
            assert_eq!(crate::shadow::loose_covering(reg_start), None);
        }
        let got_reg = run_readback(&list2, gpu_reg_aligned, (reg_len / 4) as usize);
        assert_eq!(got_reg[0], 0xa300_0000);
        assert_eq!(got_reg[1023], 0xa300_0000 + 1023);

        let list3 = host.new_list().expect("host list 3");
        let (gpu_reg_unaligned, len_reg_unaligned) =
            root_view_len(&list3, reg_start + 0x20, false).expect("unaligned registered root CBV");
        assert_eq!(gpu_reg_unaligned % 256, 0);
        assert_eq!(len_reg_unaligned, None);
        if !is_grow {
            assert_eq!(crate::shadow::loose_covering(reg_start + 0x20), None);
        }
        let got_reg_unaligned = run_readback(&list3, gpu_reg_unaligned, ((reg_len - 0x20) / 4) as usize);
        assert_eq!(got_reg_unaligned[0], 0xa300_0000 + 8);
        assert_eq!(got_reg_unaligned[1015], 0xa300_0000 + 1023);

        crate::shadow::unregister(0x2024_d001, reg_start);

        let aligned_loose = (cell1 - 256) as u64;
        let uav_shadow = crate::shadow::find(aligned_loose, 0).expect("shared loose window");
        let expected_aligned_len = uav_shadow.left(aligned_loose).min(crate::shadow::ROOT_CBV_LEN);
        let list4 = host.new_list().expect("host list 4");
        let (gpu_aligned_loose, len_aligned_loose) =
            root_view_len(&list4, aligned_loose, false).expect("aligned loose root CBV");
        assert_eq!(gpu_aligned_loose, uav_shadow.gpu(aligned_loose));
        assert_eq!(gpu_aligned_loose % 256, 0);
        assert_eq!(len_aligned_loose, Some(expected_aligned_len));
        let words_aligned = READ_WORDS.min((expected_aligned_len / 4) as usize);
        let got_aligned_loose = run_readback(&list4, gpu_aligned_loose, words_aligned);
        let word_start = (PAGE - 256 - UNALIGNED_OFF) / 4;
        for i in 0..64 {
            assert_eq!(
                got_aligned_loose[i],
                expected_near_end(word_start + i),
                "aligned boundary CBV mismatch at word {i}"
            );
        }
        assert!(
            got_aligned_loose[64..].iter().all(|&w| w == 0),
            "bytes past uncommitted cell1 boundary must be zero-filled"
        );

        let (win_start, win_len) = uav_shadow.span();
        drop(uav_shadow);
        crate::shadow::remove_loose_for_test(win_start, win_len);
        if let Some((s, l)) = crate::shadow::loose_covering(unaligned as u64) {
            crate::shadow::remove_loose_for_test(s, l);
        }
        unsafe {
            VirtualFree(base as *mut _, 0, MEM_RELEASE);
        }
    }
}
