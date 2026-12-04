use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::Host;

const TILE_BYTES: u64 = 64 << 10;
const CHUNK_TILES: u32 = 256;
const CHUNK_BYTES: u64 = CHUNK_TILES as u64 * TILE_BYTES;
const OVERFLOW_CHUNK_TILES: u32 = 64;
const MAX_OVERFLOW_TILES: usize = 32;
const MAX_SECTION_BYTES: u64 = 2 << 30;

static STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const ST_COUNT: usize = 0;
const ST_VIRTUAL: usize = 1;
const ST_PHYSICAL: usize = 2;
const ST_OVERFLOW: usize = 3;
const ST_FALLBACK: usize = 4;

pub(crate) fn mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LEILA_ALIAS_TARGETS").as_deref() {
        Ok("1") => 1,
        Ok("2") => 2,
        _ => 0,
    })
}

pub(crate) fn on() -> bool {
    mode() != 0
}

pub(crate) fn strict() -> bool {
    mode() == 2
}

pub(crate) fn depth_twins() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    strict() && *ON.get_or_init(|| std::env::var("LEILA_ALIAS_DEPTH_TWINS").as_deref() != Ok("0"))
}

pub(crate) fn check() -> u64 {
    static CHECK: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *CHECK.get_or_init(|| match std::env::var("LEILA_ALIAS_CHECK").as_deref() {
        Ok("1") => CHECK_SAMPLE,
        Ok("all") => 1,
        _ => 0,
    })
}

const CHECK_SAMPLE: u64 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Via {
    Barrier = 0,
    Bind = 1,
    Other = 2,
    Layer = 3,
    Idle = 4,
}

impl Via {
    fn name(self) -> &'static str {
        match self {
            Via::Barrier => "a title barrier",
            Via::Bind => "a draw's binding",
            Via::Other => "a title copy, resolve or clear",
            Via::Layer => "the layer's own use",
            Via::Idle => "a slot no shader sampled lately",
        }
    }

    fn from_bits(bits: u64) -> Self {
        match bits & 7 {
            0 => Via::Barrier,
            1 => Via::Bind,
            3 => Via::Layer,
            4 => Via::Idle,
            _ => Via::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Site {
    Unnamed = 0,
    Dlss = 1,
    HostUpscale = 2,
    FgSnapshot = 3,
    FgPresent = 4,
    HudCopy = 5,
    External = 6,
    Ambient = 7,
    MirrorLight = 8,
    FormatAlias = 9,
    Seed = 10,
    ReadBack = 11,
    Twin = 12,
}

const SITES: usize = 13;
const SITE_NAMES: [&str; SITES] = [
    "unnamed",
    "dlss",
    "host-upscale",
    "fg-snapshot",
    "fg-present",
    "hud-copy",
    "external",
    "ambient",
    "mirror-light",
    "format-alias",
    "seed",
    "read-back",
    "twin",
];

impl Site {
    fn name(self) -> &'static str {
        SITE_NAMES[self as usize]
    }

    fn from_index(i: usize) -> Self {
        match i {
            1 => Site::Dlss,
            2 => Site::HostUpscale,
            3 => Site::FgSnapshot,
            4 => Site::FgPresent,
            5 => Site::HudCopy,
            6 => Site::External,
            7 => Site::Ambient,
            8 => Site::MirrorLight,
            9 => Site::FormatAlias,
            10 => Site::Seed,
            11 => Site::ReadBack,
            12 => Site::Twin,
            _ => Site::Unnamed,
        }
    }

    fn stands_in(self) -> bool {
        matches!(
            self,
            Site::Dlss | Site::HostUpscale | Site::FgSnapshot | Site::FormatAlias | Site::Seed | Site::Twin
        )
    }
}

static SITE_COUNTS: [[AtomicU64; SITES]; 4] = [const { [const { AtomicU64::new(0) }; SITES] }; 4];
const SITE_HAZARD: usize = 0;
const SITE_STAND_IN: usize = 1;
const SITE_VOUCHED: usize = 2;
const SITE_HELD: usize = 3;
const SITE_ROWS: [&str; 4] = ["hazard", "stand-in", "vouched", "held"];

pub(crate) fn held(site: Site) {
    SITE_COUNTS[SITE_HELD][site as usize].fetch_add(1, Ordering::Relaxed);
}

fn take_site_counts() -> (String, u64) {
    let mut parts = Vec::new();
    let mut hazards = 0;
    for site in 0..SITES {
        let counts: Vec<u64> = (0..4).map(|row| SITE_COUNTS[row][site].swap(0, Ordering::Relaxed)).collect();
        hazards += counts[SITE_HAZARD];
        let said: Vec<String> = counts
            .iter()
            .zip(SITE_ROWS)
            .filter(|(n, _)| **n > 0)
            .map(|(n, row)| format!("{row} {n}"))
            .collect();
        if !said.is_empty() {
            parts.push(format!("{}: {}", SITE_NAMES[site], said.join(" ")));
        }
    }
    (if parts.is_empty() { "none".to_owned() } else { parts.join(", ") }, hazards)
}

const IDLE_FRAMES: u64 = 120;

thread_local! {
    static VIA: std::cell::Cell<Via> = const { std::cell::Cell::new(Via::Other) };
    static SLOT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    static INIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SITE: std::cell::Cell<Site> = const { std::cell::Cell::new(Site::Unnamed) };
}

pub(crate) fn layer<R>(site: Site, f: impl FnOnce() -> R) -> R {
    struct Back(Site);
    impl Drop for Back {
        fn drop(&mut self) {
            SITE.set(self.0);
        }
    }
    let _back = Back(SITE.replace(site));
    via(Via::Layer, f)
}

pub(crate) fn current_site() -> Site {
    if VIA.get() == Via::Layer { SITE.get() } else { Site::Unnamed }
}

pub(crate) fn in_slot<R>(index: u32, f: impl FnOnce() -> R) -> R {
    struct Back(Option<u32>);
    impl Drop for Back {
        fn drop(&mut self) {
            SLOT.set(self.0);
        }
    }
    let _back = Back(SLOT.replace(Some(index)));
    f()
}

pub(crate) fn whole_init<R>(whole: bool, f: impl FnOnce() -> R) -> R {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            INIT.set(self.0);
        }
    }
    let _back = Back(INIT.replace(whole));
    f()
}

pub(crate) fn current_init() -> bool {
    INIT.get()
}

thread_local! {
    static RESTORE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn restoring<R>(f: impl FnOnce() -> R) -> R {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            RESTORE.set(self.0);
        }
    }
    let _back = Back(RESTORE.replace(true));
    f()
}

pub(crate) fn is_restoring() -> bool {
    RESTORE.get()
}

pub(crate) fn whole_one_level(texture: &ID3D12Resource) -> bool {
    let d = unsafe { texture.GetDesc() };
    whole_desc(&d)
}

fn whole_desc(d: &D3D12_RESOURCE_DESC) -> bool {
    d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.MipLevels == 1 && d.DepthOrArraySize == 1 && d.SampleDesc.Count <= 1
}

pub(crate) fn has_stencil(texture: &ID3D12Resource) -> bool {
    stencil_format(unsafe { texture.GetDesc() }.Format.0)
}

fn stencil_format(format: i32) -> bool {
    matches!(format, 19..=22 | 44..=47)
}

pub(crate) fn use_via(wanted_state: u32) -> Via {
    let via = current_via();
    let is_write = wanted_state & WRITE_STATES != 0;
    if via != Via::Bind || is_write {
        return via;
    }
    let sampled = SLOT.get().and_then(|index| crate::sampled::sampled_lately(index, IDLE_FRAMES));
    idle_demoted(via, is_write, sampled)
}

fn idle_demoted(via: Via, is_write: bool, sampled: Option<bool>) -> Via {
    if via == Via::Bind && !is_write && sampled == Some(false) { Via::Idle } else { via }
}

pub(crate) fn via<R>(how: Via, f: impl FnOnce() -> R) -> R {
    struct Back(Via);
    impl Drop for Back {
        fn drop(&mut self) {
            VIA.set(self.0);
        }
    }
    let _back = Back(VIA.replace(how));
    f()
}

pub(crate) fn current_via() -> Via {
    VIA.get()
}

pub(crate) fn checked(serial: u64) -> bool {
    let every = check();
    every != 0 && serial.is_multiple_of(every)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    Shape,
    NotShared,
    Section,
    Create,
    Overflow,
    RepeatedPage,
    Coverage,
    DepthTwin,
    Boundary,
    Heap,
    SingleView,
    TwoSections,
}

const REFUSALS: usize = 12;
const REFUSAL_NAMES: [&str; REFUSALS] = [
    "shape",
    "not-shared",
    "section",
    "create",
    "overflow",
    "repeated-page",
    "coverage",
    "depth-twin",
    "boundary",
    "heap",
    "single-view",
    "two-sections",
];
static REFUSED: [AtomicU64; REFUSALS] = [const { AtomicU64::new(0) }; REFUSALS];
static REFUSED_BYTES: [AtomicU64; REFUSALS] = [const { AtomicU64::new(0) }; REFUSALS];

pub(crate) fn refuse(why: Refusal, bytes: u64) {
    REFUSED[why as usize].fetch_add(1, Ordering::Relaxed);
    REFUSED_BYTES[why as usize].fetch_add(bytes, Ordering::Relaxed);
}

pub(crate) fn single_view() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_ALIAS_SINGLE_VIEW").as_deref() == Ok("1"))
}

static EVENTS: [AtomicU64; 20] = [const { AtomicU64::new(0) }; 20];
const EV_IN_LIST: usize = 0;
const EV_PRELUDE: usize = 1;
const EV_DISCARDS: usize = 2;
const EV_NO_INIT: usize = 3;
const EV_LATE_SKIPPED: usize = 4;
const EV_CONFLICT_BARRIER: usize = 5;
const EV_CONFLICT_BIND: usize = 6;
const EV_CONFLICT_OTHER: usize = 7;
const EV_BOUNDARY_TILES: usize = 8;
const EV_SINGLE_VIEW: usize = 9;
const EV_CONFLICT_BOUND_WRITER: usize = 10;
const EV_CONFLICT_IDLE: usize = 11;
const EV_CONFLICT_LAYER_READ: usize = 12;
const EV_CONFLICT_LAYER_WRITER: usize = 13;
const EV_UAV_ONLY: usize = 14;
const EV_INIT_BY_CLEAR: usize = 15;
const EV_LAYER_REVIVALS: usize = 16;
const EV_CONFLICT_LAYER_STAND_IN: usize = 17;
const EV_CONFLICT_LAYER_VOUCHED: usize = 18;
const EV_KEPT: usize = 19;
static ALIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) fn allocated_bytes() -> u64 {
    STATS[ST_PHYSICAL].load(Ordering::Relaxed)
}

fn tiers(device: &ID3D12Device) -> (bool, i32) {
    static TIERS: std::sync::OnceLock<(bool, i32)> = std::sync::OnceLock::new();
    *TIERS.get_or_init(|| {
        let mut opts = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        let ok = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS,
                (&raw mut opts).cast(),
                std::mem::size_of_val(&opts) as u32,
            )
        }
        .is_ok();
        let heap2 = ok && opts.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0;
        let tiled = if ok { opts.TiledResourcesTier.0 } else { 0 };
        tracing::info!(
            enabled = on(),
            heap_tier = opts.ResourceHeapTier.0,
            tiled_tier = tiled,
            supported = heap2 && tiled >= D3D12_TILED_RESOURCES_TIER_2.0,
            "physical-page transient RT aliasing (LEILA_ALIAS_TARGETS=0: off)"
        );
        (heap2, tiled)
    })
}

struct HeapChunk {
    heap: ID3D12Heap,
}

unsafe impl Send for HeapChunk {}

struct OverflowSlots {
    chunks: usize,
    next_tile: u32,
    free: Vec<(usize, u32)>,
}

impl OverflowSlots {
    fn new() -> Self {
        Self { chunks: 0, next_tile: OVERFLOW_CHUNK_TILES, free: Vec::new() }
    }

    fn pop_free(&mut self) -> Option<(usize, u32)> {
        self.free.pop()
    }

    fn needs_chunk(&self) -> bool {
        self.next_tile >= OVERFLOW_CHUNK_TILES
    }

    fn push_chunk(&mut self) {
        self.chunks += 1;
        self.next_tile = 0;
    }

    fn take_fresh(&mut self) -> (usize, u32) {
        let tile = self.next_tile;
        self.next_tile += 1;
        (self.chunks - 1, tile)
    }

    fn release(&mut self, tiles: &mut Vec<(usize, u32)>) {
        self.free.append(tiles);
    }
}

struct OverflowPool {
    heaps: Vec<ID3D12Heap>,
    slots: OverflowSlots,
}

unsafe impl Send for OverflowPool {}

pub(crate) struct OverflowLease(Vec<(usize, u32)>, Vec<ID3D12Heap>);

unsafe impl Send for OverflowLease {}
unsafe impl Sync for OverflowLease {}

impl Drop for OverflowLease {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            release_overflow_tiles(&mut self.0);
        }
    }
}

pub(crate) const WRITE_STATES: u32 = 0x4 | 0x8 | 0x10 | 0x400 | 0x1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AliasFootprint {
    pub(crate) section: usize,
    pub(crate) ranges: Vec<(u32, u32)>,
    pub(crate) host_bytes: u64,
}

impl AliasFootprint {
    pub(crate) fn new(section: usize, pages: &[u32]) -> Self {
        let mut sorted = pages.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        Self { section, ranges: coalesce_runs(&sorted), host_bytes: 0 }
    }

    fn pages(&self) -> impl Iterator<Item = u32> + '_ {
        self.ranges.iter().flat_map(|&(s, c)| s..s.saturating_add(c))
    }
}

#[derive(Default)]
pub(crate) struct OwnerTable {
    sections: HashMap<usize, Vec<u64>>,
}

const VIA_SHIFT: u32 = 61;
const SERIAL_MASK: u64 = (1 << VIA_SHIFT) - 1;

fn who(entry: u64) -> u64 {
    entry & SERIAL_MASK
}

impl OwnerTable {
    pub(crate) fn needs_barrier(&self, fp: &AliasFootprint, serial: u64) -> bool {
        let Some(owners) = self.sections.get(&fp.section) else {
            return false;
        };
        for &(start, count) in &fp.ranges {
            let lo = start as usize;
            let hi = lo.saturating_add(count as usize).min(owners.len());
            if lo < hi && owners[lo..hi].iter().any(|&o| who(o) != 0 && who(o) != serial) {
                return true;
            }
        }
        false
    }

    pub(crate) fn set_owner_via(&mut self, fp: &AliasFootprint, serial: u64, via: Via) {
        let max_end = fp
            .ranges
            .iter()
            .map(|&(s, c)| (s as usize).saturating_add(c as usize))
            .max()
            .unwrap_or(0);
        if max_end == 0 {
            return;
        }
        let owners = self.sections.entry(fp.section).or_default();
        if owners.len() < max_end {
            owners.resize(max_end, 0);
        }
        let entry = (serial & SERIAL_MASK) | ((via as u64) << VIA_SHIFT);
        for &(start, count) in &fp.ranges {
            let lo = start as usize;
            let hi = lo.saturating_add(count as usize);
            owners[lo..hi].fill(entry);
        }
    }

    pub(crate) fn needs_activation(&self, fp: &AliasFootprint, serial: u64) -> bool {
        let Some(owners) = self.sections.get(&fp.section) else {
            return !fp.ranges.is_empty();
        };
        fp.pages().any(|p| owners.get(p as usize).is_none_or(|&o| who(o) != serial))
    }

    #[cfg(test)]
    pub(crate) fn owner(&self, section: usize, page: u32) -> u64 {
        who(self.entry(section, page))
    }

    #[cfg(test)]
    fn entry(&self, section: usize, page: u32) -> u64 {
        self.sections.get(&section).and_then(|o| o.get(page as usize)).copied().unwrap_or(0)
    }

    fn other_writer(&self, section: usize, ranges: &[(u32, u32)], serial: u64) -> Option<(u64, Via)> {
        let owners = self.sections.get(&section)?;
        for &(start, end) in ranges {
            let lo = (start as usize).min(owners.len());
            let hi = (end as usize).min(owners.len());
            if let Some(&o) = owners[lo..hi].iter().find(|&&o| who(o) != 0 && who(o) != serial) {
                return Some((who(o), Via::from_bits(o >> VIA_SHIFT)));
            }
        }
        None
    }

    fn prelude_uses(&mut self, uses: &[PreludeUse<'_>]) -> (Vec<bool>, Vec<ReadConflict>) {
        let mut activate = Vec::with_capacity(uses.len());
        let mut conflicts = Vec::new();
        for u in uses {
            if u.write {
                activate.push(self.needs_activation(u.footprint, u.serial));
                self.set_owner_via(u.footprint, u.serial, Via::Other);
            } else {
                activate.push(false);
                let ranges: Vec<(u32, u32)> =
                    u.footprint.ranges.iter().map(|&(s, c)| (s, s.saturating_add(c))).collect();
                if let Some((writer, writer_via)) = self.other_writer(u.footprint.section, &ranges, u.serial) {
                    conflicts.push(ReadConflict {
                        serial: u.serial,
                        via: Via::Other,
                        writer,
                        writer_via,
                        at_submission: true,
                        site: Site::Unnamed,
                        vouched: false,
                    });
                }
            }
        }
        (activate, conflicts)
    }

    pub(crate) fn section_gone(&mut self, section: usize) {
        self.sections.remove(&section);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    section: usize,
    start: u32,
    end: u32,
    serial: u64,
    via: Via,
}

struct FirstWrite<T> {
    serial: u64,
    footprint: AliasFootprint,
    handle: T,
    wrote: bool,
    init: bool,
}

struct FinalWrite {
    serial: u64,
    footprint: AliasFootprint,
    via: Via,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingRead {
    serial: u64,
    section: usize,
    ranges: Vec<(u32, u32)>,
    vias: u8,
    sites: u16,
    vouched: bool,
}

const MAX_PENDING_READS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReadConflict {
    pub(crate) serial: u64,
    pub(crate) via: Via,
    pub(crate) writer: u64,
    pub(crate) writer_via: Via,
    pub(crate) at_submission: bool,
    pub(crate) site: Site,
    pub(crate) vouched: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Touch {
    pub(crate) activate: bool,
    pub(crate) conflict: Option<ReadConflict>,
    pub(crate) init: bool,
    pub(crate) kept: bool,
}

pub(crate) struct ListAliasTracker<T = std::sync::Arc<crate::resource::HostTexture>> {
    touched: Vec<Span>,
    written: Vec<Span>,
    prelude_candidates: Vec<FirstWrite<T>>,
    writes: Vec<FinalWrite>,
    reads: Vec<PendingRead>,
    vouch: Vec<Span>,
    strict: bool,
    check_reads: bool,
}

impl<T> Default for ListAliasTracker<T> {
    fn default() -> Self {
        Self::new(false)
    }
}

impl<T> ListAliasTracker<T> {
    pub(crate) fn new(strict: bool) -> Self {
        Self {
            touched: Vec::new(),
            written: Vec::new(),
            prelude_candidates: Vec::new(),
            writes: Vec::new(),
            reads: Vec::new(),
            vouch: Vec::new(),
            strict,
            check_reads: strict,
        }
    }

    pub(crate) fn with_reads(mut self, on: bool) -> Self {
        self.check_reads = on;
        self
    }
}

impl<T: Clone> ListAliasTracker<T> {
    pub(crate) fn clear(&mut self) {
        self.touched.clear();
        self.written.clear();
        self.prelude_candidates.clear();
        self.writes.clear();
        self.reads.clear();
        self.vouch.clear();
    }

    pub(crate) fn held_by(&self, serial: u64, fp: &AliasFootprint) -> bool {
        if fp.ranges.is_empty() {
            return false;
        }
        fp.ranges.iter().all(|&(start, count)| {
            let end = start.saturating_add(count);
            let mut at = start;
            for v in &self.vouch {
                if v.section < fp.section || (v.section == fp.section && v.end <= at) {
                    continue;
                }
                if v.section > fp.section || v.start > at {
                    return false;
                }
                if v.serial != serial || v.via != Via::Other {
                    return false;
                }
                at = v.end;
                if at >= end {
                    return true;
                }
            }
            at >= end
        })
    }

    fn note_vouch(&mut self, serial: u64, fp: &AliasFootprint, vouches: bool) {
        for &(start, count) in &fp.ranges {
            let end = start.saturating_add(count);
            if vouches {
                insert_range(&mut self.vouch, fp.section, start, end, serial, Via::Other);
                continue;
            }
            let mut gaps = Vec::new();
            let mut at = start;
            for v in &self.vouch {
                if v.section < fp.section || (v.section == fp.section && v.end <= at) {
                    continue;
                }
                if v.section > fp.section || v.start >= end {
                    break;
                }
                if v.serial == serial {
                    if v.start > at {
                        gaps.push((at, v.start));
                    }
                    at = v.end.max(at);
                }
            }
            if at < end {
                gaps.push((at, end));
            }
            for (a, b) in gaps {
                insert_range(&mut self.vouch, fp.section, a, b.min(end), serial, Via::Layer);
            }
        }
    }

    pub(crate) fn written_by_other(&self, serial: u64, fp: &AliasFootprint) -> Option<u64> {
        self.local_writer_conflict(serial, fp, |_| None)
    }

    fn local_writer_conflict(
        &self,
        serial: u64,
        fp: &AliasFootprint,
        mut global: impl FnMut(u32) -> Option<u64>,
    ) -> Option<u64> {
        for page in fp.pages() {
            let local = self
                .written
                .iter()
                .find(|s| s.section == fp.section && s.start <= page && page < s.end)
                .map(|s| s.serial);
            let writer = match local {
                Some(w) => Some(w),
                None => global(page),
            };
            if let Some(w) = writer
                && w != 0
                && w != serial
            {
                return Some(w);
            }
        }
        None
    }

    fn split_by_local_writes(&self, serial: u64, fp: &AliasFootprint) -> (Option<(u64, Via)>, Vec<(u32, u32)>) {
        let mut other = None;
        let mut unwritten = Vec::new();
        for &(start, count) in &fp.ranges {
            let end = start.saturating_add(count);
            let mut at = start;
            for s in &self.written {
                if s.section < fp.section || (s.section == fp.section && s.end <= at) {
                    continue;
                }
                if s.section > fp.section || s.start >= end {
                    break;
                }
                if s.start > at {
                    unwritten.push((at, s.start));
                }
                if other.is_none() && s.serial != serial {
                    other = Some((s.serial, s.via));
                }
                at = s.end.min(end);
                if at >= end {
                    break;
                }
            }
            if at < end {
                unwritten.push((at, end));
            }
        }
        (other, unwritten)
    }

    pub(crate) fn has_writes(&self) -> bool {
        !self.writes.is_empty() || !self.prelude_candidates.is_empty()
    }

    pub(crate) fn has_reads(&self) -> bool {
        !self.reads.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn record_touch(
        &mut self,
        serial: u64,
        handle: &T,
        fp: &AliasFootprint,
        wanted_state: u32,
    ) -> bool {
        self.record_use(serial, handle, fp, wanted_state, Via::Other).activate
    }

    #[cfg(test)]
    pub(crate) fn record_use(
        &mut self,
        serial: u64,
        handle: &T,
        fp: &AliasFootprint,
        wanted_state: u32,
        via: Via,
    ) -> Touch {
        self.record_use_init(serial, handle, fp, wanted_state, via, false)
    }

    #[cfg(test)]
    pub(crate) fn record_use_init(
        &mut self,
        serial: u64,
        handle: &T,
        fp: &AliasFootprint,
        wanted_state: u32,
        via: Via,
        init: bool,
    ) -> Touch {
        self.record_use_site(serial, handle, fp, wanted_state, via, init, Site::Unnamed)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_use_site(
        &mut self,
        serial: u64,
        handle: &T,
        fp: &AliasFootprint,
        wanted_state: u32,
        via: Via,
        init: bool,
        site: Site,
    ) -> Touch {
        let is_write = wanted_state & WRITE_STATES != 0;
        let via = if is_write && via == Via::Idle { Via::Bind } else { via };
        let init = init && is_write;
        let site = if via == Via::Layer { site } else { Site::Unnamed };
        let mut conflict = None;
        if !is_write && self.check_reads {
            let vouched = via == Via::Layer && self.held_by(serial, fp);
            let (other, unwritten) = self.split_by_local_writes(serial, fp);
            conflict = other.map(|(writer, writer_via)| ReadConflict {
                serial,
                via,
                writer,
                writer_via,
                at_submission: false,
                site,
                vouched,
            });
            if !unwritten.is_empty() {
                let bit = 1u8 << (via as u8);
                let site_bit = if via == Via::Layer { 1u16 << (site as u8) } else { 0 };
                let layer_vouched = via != Via::Layer || vouched;
                if let Some(r) = self
                    .reads
                    .iter_mut()
                    .find(|r| r.serial == serial && r.section == fp.section && r.ranges == unwritten)
                {
                    r.vias |= bit;
                    r.sites |= site_bit;
                    r.vouched &= layer_vouched;
                } else if self.reads.len() < MAX_PENDING_READS {
                    self.reads.push(PendingRead {
                        serial,
                        section: fp.section,
                        ranges: unwritten,
                        vias: bit,
                        sites: site_bit,
                        vouched: layer_vouched,
                    });
                }
            }
        }
        if self.check_reads {
            self.note_vouch(serial, fp, is_write || matches!(via, Via::Bind | Via::Other));
        }
        let own_pages = self.strict && is_write && {
            let (other, unwritten) = self.split_by_local_writes(serial, fp);
            other.is_none() && unwritten.is_empty() && !fp.ranges.is_empty()
        };
        let (mut had_other, mut had_same) = (false, false);
        for &(start, count) in &fp.ranges {
            if count == 0 {
                continue;
            }
            let end = start.saturating_add(count);
            for s in &self.touched {
                if s.section < fp.section {
                    continue;
                }
                if s.section > fp.section || s.start >= end {
                    break;
                }
                if s.end > start {
                    if s.serial == serial {
                        had_same = true;
                    } else {
                        had_other = true;
                    }
                }
            }
        }
        for &(start, count) in &fp.ranges {
            insert_range(&mut self.touched, fp.section, start, start.saturating_add(count), serial, Via::Other);
            if is_write {
                insert_range(&mut self.written, fp.section, start, start.saturating_add(count), serial, via);
            }
        }
        if self.strict {
            if is_write && self.writes.last().is_none_or(|w| w.serial != serial) {
                self.writes.push(FinalWrite { serial, footprint: fp.clone(), via });
            }
            if !had_same && !had_other {
                self.prelude_candidates.push(FirstWrite {
                    serial,
                    footprint: fp.clone(),
                    handle: handle.clone(),
                    wrote: is_write,
                    init,
                });
            } else if is_write
                && !had_other
                && let Some(c) = self.prelude_candidates.iter_mut().rev().find(|c| c.serial == serial)
            {
                c.wrote = true;
            }
            let activate = is_write && had_other;
            let kept = activate && own_pages && !init;
            if kept {
                EVENTS[EV_KEPT].fetch_add(1, Ordering::Relaxed);
            }
            return Touch { activate, conflict, init, kept };
        }
        if !is_write {
            return Touch { activate: false, conflict, init: false, kept: false };
        }
        if self.writes.last().is_none_or(|w| w.serial != serial) {
            self.writes.push(FinalWrite { serial, footprint: fp.clone(), via });
        }
        if had_other {
            return Touch { activate: true, conflict, init, kept: false };
        }
        if !had_same {
            self.prelude_candidates.push(FirstWrite {
                serial,
                footprint: fp.clone(),
                handle: handle.clone(),
                wrote: true,
                init,
            });
        }
        Touch { activate: false, conflict, init, kept: false }
    }

    pub(crate) fn read_conflicts(&self, owners: &OwnerTable) -> Vec<ReadConflict> {
        let mut out = Vec::new();
        for r in &self.reads {
            if let Some((writer, writer_via)) = owners.other_writer(r.section, &r.ranges, r.serial) {
                let via = [Via::Layer, Via::Bind, Via::Other, Via::Idle]
                    .into_iter()
                    .find(|&v| r.vias & (1 << v as u8) != 0)
                    .unwrap_or(Via::Barrier);
                let site = (1..SITES).find(|&i| r.sites & (1 << i) != 0).map_or(Site::Unnamed, Site::from_index);
                let vouched = via == Via::Layer && (r.vouched || r.vias & (1 << Via::Bind as u8) != 0);
                out.push(ReadConflict { serial: r.serial, via, writer, writer_via, at_submission: true, site, vouched });
            }
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn resolve_prelude(&self, owners: &mut OwnerTable) -> Vec<T> {
        self.resolve_prelude_init(owners).into_iter().map(|(h, _)| h).collect()
    }

    pub(crate) fn resolve_prelude_init(&self, owners: &mut OwnerTable) -> Vec<(T, bool)> {
        let mut need = Vec::new();
        for cand in &self.prelude_candidates {
            let needed = if self.strict {
                cand.wrote && owners.needs_activation(&cand.footprint, cand.serial)
            } else {
                owners.needs_barrier(&cand.footprint, cand.serial)
            };
            if needed {
                need.push((cand.handle.clone(), cand.init));
            }
        }
        for w in &self.writes {
            let via = if w.via == Via::Layer && !owners.needs_activation(&w.footprint, w.serial) {
                Via::Other
            } else {
                w.via
            };
            if via == Via::Layer {
                EVENTS[EV_LAYER_REVIVALS].fetch_add(1, Ordering::Relaxed);
            }
            owners.set_owner_via(&w.footprint, w.serial, via);
        }
        need
    }
}

fn insert_range(spans: &mut Vec<Span>, section: usize, start: u32, end: u32, serial: u64, via: Via) {
    if start >= end {
        return;
    }
    let new = Span { section, start, end, serial, via };
    let mut out = Vec::with_capacity(spans.len() + 2);
    let mut inserted = false;
    for &s in spans.iter() {
        if s.section < section || (s.section == section && s.end <= start) {
            out.push(s);
            continue;
        }
        if !inserted && (s.section > section || s.start >= end) {
            out.push(new);
            inserted = true;
        }
        if s.section > section || s.start >= end {
            out.push(s);
            continue;
        }
        if s.start < start {
            out.push(Span { end: start, ..s });
        }
        if !inserted {
            out.push(new);
            inserted = true;
        }
        if s.end > end {
            out.push(Span { start: end, ..s });
        }
    }
    if !inserted {
        out.push(new);
    }
    spans.clear();
    for s in out {
        match spans.last_mut() {
            Some(last)
                if last.section == s.section && last.end == s.start && last.serial == s.serial && last.via == s.via =>
            {
                last.end = s.end;
            }
            _ => spans.push(s),
        }
    }
}

pub(crate) fn aliasing_barrier(texture: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                pResourceBefore: std::mem::ManuallyDrop::new(None),
                pResourceAfter: unsafe { std::mem::transmute_copy(texture) },
            }),
        },
    }
}

pub(crate) struct PreludeUse<'a> {
    pub(crate) serial: u64,
    pub(crate) footprint: &'a AliasFootprint,
    pub(crate) write: bool,
}

pub(crate) fn resolve_prelude_after(
    tracker: &ListAliasTracker,
    before: &[PreludeUse<'_>],
) -> (Vec<(std::sync::Arc<crate::resource::HostTexture>, bool)>, Vec<bool>) {
    if before.is_empty() && !tracker.has_writes() && !tracker.has_reads() {
        return (Vec::new(), Vec::new());
    }
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let (activate, mut conflicts) = st.owners.prelude_uses(before);
    if tracker.has_reads() {
        conflicts.extend(tracker.read_conflicts(&st.owners));
    }
    let need = tracker.resolve_prelude_init(&mut st.owners);
    drop(st);
    for c in conflicts {
        read_conflict(c);
    }
    (need, activate)
}

pub(crate) fn present_read(serial: u64, fp: &AliasFootprint) {
    if !strict() && check() == 0 {
        return;
    }
    let ranges: Vec<(u32, u32)> = fp.ranges.iter().map(|&(s, c)| (s, s.saturating_add(c))).collect();
    let found = STATE.lock().unwrap_or_else(|e| e.into_inner()).owners.other_writer(fp.section, &ranges, serial);
    if let Some((writer, writer_via)) = found {
        read_conflict(ReadConflict {
            serial,
            via: Via::Layer,
            writer,
            writer_via,
            at_submission: true,
            site: Site::FgPresent,
            vouched: false,
        });
    }
}

fn described() -> bool {
    strict() || check() != 0
}

static DESCRIPTIONS: std::sync::LazyLock<Mutex<HashMap<u64, String>>> = std::sync::LazyLock::new(Default::default);

pub(crate) fn made(serial: u64, fp: &AliasFootprint, describe: impl FnOnce() -> String) {
    ALIVE[0].fetch_add(1, Ordering::Relaxed);
    ALIVE[1].fetch_add(fp.host_bytes, Ordering::Relaxed);
    if described() {
        let text = format!(
            "{} (serial {serial}, section {:#x}, pages {:?}, host {} KiB)",
            describe(),
            fp.section,
            &fp.ranges[..fp.ranges.len().min(8)],
            fp.host_bytes >> 10
        );
        DESCRIPTIONS.lock().unwrap_or_else(|e| e.into_inner()).insert(serial, text);
    }
}

pub(crate) fn dropped(serial: u64, fp: &AliasFootprint) {
    ALIVE[0].fetch_sub(1, Ordering::Relaxed);
    ALIVE[1].fetch_sub(fp.host_bytes, Ordering::Relaxed);
    if described() {
        DESCRIPTIONS.lock().unwrap_or_else(|e| e.into_inner()).remove(&serial);
    }
}

fn conflict_kind(c: &ReadConflict) -> ConflictKind {
    match (c.via, c.writer_via) {
        (Via::Barrier, _) => ConflictKind::Barrier,
        (Via::Idle, _) => ConflictKind::Unsampled,
        (Via::Layer, _) if c.site.stands_in() => ConflictKind::LayerStandIn,
        (Via::Layer, _) if c.vouched => ConflictKind::LayerVouched,
        (Via::Layer, _) => ConflictKind::LayerRead,
        (_, Via::Layer) => ConflictKind::LayerWriter,
        (Via::Bind, _) => ConflictKind::TitleBound,
        (Via::Other, _) => ConflictKind::TitleCopied,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConflictKind {
    Barrier,
    Unsampled,
    LayerRead,
    LayerStandIn,
    LayerVouched,
    LayerWriter,
    TitleBound,
    TitleCopied,
}

impl ConflictKind {
    fn event(self) -> usize {
        match self {
            ConflictKind::Barrier => EV_CONFLICT_BARRIER,
            ConflictKind::Unsampled => EV_CONFLICT_IDLE,
            ConflictKind::LayerRead => EV_CONFLICT_LAYER_READ,
            ConflictKind::LayerStandIn => EV_CONFLICT_LAYER_STAND_IN,
            ConflictKind::LayerVouched => EV_CONFLICT_LAYER_VOUCHED,
            ConflictKind::LayerWriter => EV_CONFLICT_LAYER_WRITER,
            ConflictKind::TitleBound => EV_CONFLICT_BIND,
            ConflictKind::TitleCopied => EV_CONFLICT_OTHER,
        }
    }

    fn hazard(self) -> bool {
        matches!(self, ConflictKind::LayerRead | ConflictKind::LayerWriter)
    }
}

pub(crate) fn read_conflict(c: ReadConflict) {
    let kind = conflict_kind(&c);
    EVENTS[kind.event()].fetch_add(1, Ordering::Relaxed);
    if matches!(kind, ConflictKind::TitleBound | ConflictKind::TitleCopied) && c.writer_via == Via::Bind {
        EVENTS[EV_CONFLICT_BOUND_WRITER].fetch_add(1, Ordering::Relaxed);
    }
    if c.via == Via::Layer {
        let row = match kind {
            ConflictKind::LayerStandIn => SITE_STAND_IN,
            ConflictKind::LayerVouched => SITE_VOUCHED,
            _ => SITE_HAZARD,
        };
        SITE_COUNTS[row][c.site as usize].fetch_add(1, Ordering::Relaxed);
    }
    if kind.hazard() && strict() && check() == 0 {
        let site = if c.via == Via::Layer { c.site.name() } else { "a title read of a layer write" };
        let what = format!(
            "[{kind:?}] a read at {site} ({}), its tiles written by {}",
            if c.at_submission { "against the lists submitted before" } else { "in the list's own order" },
            c.writer_via.name()
        );
        if HAZARDS_SAID.load(Ordering::Relaxed) < HAZARDS_A_PERIOD && warn_conflict(&what, c.serial, c.writer) {
            HAZARDS_SAID.fetch_add(1, Ordering::Relaxed);
        }
        return;
    }
    if check() != 0 && (kind.hazard() || checked(c.serial)) {
        let what = format!(
            "[{kind:?}] a use by {} ({}), its tiles written by {}",
            c.via.name(),
            if c.at_submission { "against the lists submitted before" } else { "in the list's own order" },
            c.writer_via.name()
        );
        warn_conflict(&what, c.serial, c.writer);
    }
}

static HAZARDS_SAID: AtomicU64 = AtomicU64::new(0);
const HAZARDS_A_PERIOD: u64 = 4;

pub(crate) fn warn_conflict(what: &str, serial: u64, other: u64) -> bool {
    static SAID: std::sync::LazyLock<Mutex<std::collections::HashSet<(u64, u64)>>> =
        std::sync::LazyLock::new(Default::default);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.len() >= 256 || !said.insert((serial, other)) {
        return false;
    }
    drop(said);
    let descriptions = DESCRIPTIONS.lock().unwrap_or_else(|e| e.into_inner());
    let name = |s: u64| descriptions.get(&s).cloned().unwrap_or_else(|| format!("serial {s} (not described: unchecked or gone)"));
    tracing::warn!(
        mode = mode(),
        "alias check: {what} of {} while its tiles hold what {} wrote since: two textures in use at once share a tile",
        name(serial),
        name(other)
    );
    true
}

pub(crate) fn discard_state(flags: u32) -> Option<u32> {
    if flags & 0x1 != 0 {
        Some(0x4)
    } else if flags & 0x2 != 0 {
        Some(0x10)
    } else {
        None
    }
}

pub(crate) unsafe fn record_activation(
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    flags: u32,
    state: u32,
    prelude: bool,
    init: bool,
) {
    EVENTS[if prelude { EV_PRELUDE } else { EV_IN_LIST }].fetch_add(1, Ordering::Relaxed);
    let host_state = |s: u32| D3D12_RESOURCE_STATES(s as i32);
    let mut first = vec![aliasing_barrier(texture)];
    let Some(discard) = discard_state(flags).filter(|_| !init) else {
        EVENTS[activation_without_discard(flags, init)].fetch_add(1, Ordering::Relaxed);
        unsafe { crate::barstat::rb(list, &first) };
        return;
    };
    if discard != state {
        first.push(crate::host::transition(texture, host_state(state), host_state(discard)));
    }
    unsafe {
        crate::barstat::rb(list, &first);
        list.DiscardResource(texture, None);
        if discard != state {
            crate::barstat::rb(list, &[crate::host::transition(texture, host_state(discard), host_state(state))]);
        }
    }
    EVENTS[EV_DISCARDS].fetch_add(1, Ordering::Relaxed);
}

fn activation_without_discard(flags: u32, init: bool) -> usize {
    if discard_state(flags).is_some() && init {
        EV_INIT_BY_CLEAR
    } else if flags & 0x4 != 0 {
        EV_UAV_ONLY
    } else {
        EV_NO_INIT
    }
}

pub(crate) fn late_read_skipped() {
    EVENTS[EV_LATE_SKIPPED].fetch_add(1, Ordering::Relaxed);
    held(Site::ReadBack);
}

pub(crate) fn report(frame: u64) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let last = LAST.load(Ordering::Relaxed);
    if !on() || frame < last.saturating_add(600) || LAST.compare_exchange(last, frame, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    if last == 0 {
        return;
    }
    let take = |a: &AtomicU64| a.swap(0, Ordering::Relaxed);
    let virt = ALIVE[1].load(Ordering::Relaxed);
    let phys = STATS[ST_PHYSICAL].load(Ordering::Relaxed);
    let refusals: Vec<String> = REFUSAL_NAMES
        .iter()
        .zip(REFUSED.iter().zip(&REFUSED_BYTES))
        .filter_map(|(name, (n, bytes))| {
            let (n, bytes) = (take(n), take(bytes));
            (n > 0).then(|| format!("{name} {n} ({} MB)", bytes >> 20))
        })
        .collect();
    let (barrier, bind, other) = (
        take(&EVENTS[EV_CONFLICT_BARRIER]),
        take(&EVENTS[EV_CONFLICT_BIND]),
        take(&EVENTS[EV_CONFLICT_OTHER]),
    );
    let (layer_read, layer_writer) = (take(&EVENTS[EV_CONFLICT_LAYER_READ]), take(&EVENTS[EV_CONFLICT_LAYER_WRITER]));
    let (layer_sites, _) = take_site_counts();
    HAZARDS_SAID.store(0, Ordering::Relaxed);
    tracing::info!(
        mode = mode(),
        frame,
        aliased = ALIVE[0].load(Ordering::Relaxed),
        host_mb = virt >> 20,
        heaps_mb = phys >> 20,
        saved_mb = virt.saturating_sub(phys) >> 20,
        activations_in_list = take(&EVENTS[EV_IN_LIST]),
        activations_prelude = take(&EVENTS[EV_PRELUDE]),
        discards = take(&EVENTS[EV_DISCARDS]),
        activations_uav_only = take(&EVENTS[EV_UAV_ONLY]),
        activations_init_by_clear = take(&EVENTS[EV_INIT_BY_CLEAR]),
        activations_kept = take(&EVENTS[EV_KEPT]),
        without_init = take(&EVENTS[EV_NO_INIT]),
        late_reads_skipped = take(&EVENTS[EV_LATE_SKIPPED]),
        real_read_conflicts = layer_read + layer_writer,
        conflicts_layer_read = layer_read,
        conflicts_layer_writer = layer_writer,
        conflicts_layer_stand_in = take(&EVENTS[EV_CONFLICT_LAYER_STAND_IN]),
        conflicts_layer_vouched = take(&EVENTS[EV_CONFLICT_LAYER_VOUCHED]),
        layer_sites = %layer_sites,
        console_same = bind + other,
        host_undefined_reads = bind + other,
        conflicts_bound = bind,
        conflicts_copied = other,
        conflicts_bound_writer = take(&EVENTS[EV_CONFLICT_BOUND_WRITER]),
        conflicts_unsampled = take(&EVENTS[EV_CONFLICT_IDLE]),
        layer_revivals = take(&EVENTS[EV_LAYER_REVIVALS]),
        barrier_conflicts = barrier,
        boundary_tiles = take(&EVENTS[EV_BOUNDARY_TILES]),
        single_view = take(&EVENTS[EV_SINGLE_VIEW]),
        "aliased targets, last 600 frames; refused: {}",
        if refusals.is_empty() { "none".to_owned() } else { refusals.join(", ") }
    );
}

pub(crate) fn whole_pages(address: usize, bytes: u64, pages: &[u32]) -> Result<Vec<u32>, Refusal> {
    let mut sorted = pages.to_vec();
    sorted.sort_unstable();
    if sorted.windows(2).any(|w| w[0] == w[1]) {
        return Err(Refusal::RepeatedPage);
    }
    let mut out = pages.to_vec();
    let end = (address as u64).saturating_add(bytes);
    if !end.is_multiple_of(TILE_BYTES) {
        out.pop();
    }
    if !(address as u64).is_multiple_of(TILE_BYTES) && !out.is_empty() {
        out.remove(0);
    }
    if out.is_empty() {
        return Err(Refusal::Boundary);
    }
    Ok(out)
}

pub(crate) fn covers_exactly(total: usize, plans: &[(usize, usize)]) -> bool {
    let mut seen = vec![false; total];
    for &(start, count) in plans {
        let Some(end) = start.checked_add(count).filter(|&e| e <= total) else {
            return false;
        };
        for s in &mut seen[start..end] {
            if std::mem::replace(s, true) {
                return false;
            }
        }
    }
    seen.iter().all(|&s| s)
}

#[derive(Default)]
struct State {
    sections: HashMap<usize, HashMap<u32, HeapChunk>>,
    overflow: Option<OverflowPool>,
    owners: OwnerTable,
}

static STATE: std::sync::LazyLock<Mutex<State>> = std::sync::LazyLock::new(Default::default);

pub(crate) fn section_gone(section: usize) {
    let removed = {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        st.owners.section_gone(section);
        st.sections.remove(&section)
    };
    if let Some(chunks) = removed {
        let bytes = chunks.len() as u64 * CHUNK_BYTES;
        STATS[ST_PHYSICAL].fetch_sub(bytes, Ordering::Relaxed);
        crate::host::retire(chunks);
    }
}

fn create_tier2_heap(device: &ID3D12Device, size: u64) -> Option<ID3D12Heap> {
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: size,
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_NONE | crate::host::not_resident(),
    };
    let mut heap: Option<ID3D12Heap> = None;
    if let Err(e) = unsafe { device.CreateHeap(&desc, &mut heap) } {
        crate::residency::allocation_error(&e);
        tracing::warn!(error = %e, size_mb = size >> 20, "alias_rt: failed to create Tier-2 heap chunk");
        return None;
    }
    let heap = heap?;
    crate::cardledger::heap(&heap, crate::cardledger::Kind::AliasHeap);
    crate::host::prioritise_target_heap(device, &heap);
    if let Err(e) = crate::host::resident(device, &heap).and_then(|()| crate::host::mapped(device)) {
        tracing::warn!(error = %e, "alias_rt: heap chunk failed residency");
        return None;
    }
    crate::host::name(&heap, || format!("aliased RT physical chunk ({} MiB)", size >> 20));
    Some(heap)
}

fn ensure_chunks(
    device: &ID3D12Device,
    section: usize,
    pages: &[u32],
) -> Option<HashMap<u32, ID3D12Heap>> {
    let mut needed: Vec<u32> = pages.iter().map(|&p| p / CHUNK_TILES).collect();
    needed.sort_unstable();
    needed.dedup();
    let mut out = HashMap::with_capacity(needed.len());
    let mut missing = Vec::new();
    {
        let st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sec) = st.sections.get(&section) {
            for &c in &needed {
                if let Some(chunk) = sec.get(&c) {
                    out.insert(c, chunk.heap.clone());
                } else {
                    missing.push(c);
                }
            }
        } else {
            missing = needed;
        }
    }
    if missing.is_empty() {
        return Some(out);
    }
    let mut created = Vec::with_capacity(missing.len());
    for c in missing {
        let heap = create_tier2_heap(device, CHUNK_BYTES)?;
        created.push((c, heap));
    }
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let sec = st.sections.entry(section).or_default();
    let mut added_bytes = 0u64;
    for (c, heap) in created {
        if let Some(existing) = sec.get(&c) {
            out.insert(c, existing.heap.clone());
        } else {
            out.insert(c, heap.clone());
            sec.insert(c, HeapChunk { heap });
            added_bytes += CHUNK_BYTES;
        }
    }
    drop(st);
    if added_bytes > 0 {
        STATS[ST_PHYSICAL].fetch_add(added_bytes, Ordering::Relaxed);
    }
    Some(out)
}

fn release_overflow_tiles(tiles: &mut Vec<(usize, u32)>) {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pool) = st.overflow.as_mut() {
        let count = tiles.len() as u64;
        pool.slots.release(tiles);
        STATS[ST_OVERFLOW].fetch_sub(count, Ordering::Relaxed);
    }
}

fn take_overflow_tiles(device: &ID3D12Device, count: usize) -> Option<(Vec<(usize, ID3D12Heap, u32)>, OverflowLease)> {
    if count == 0 {
        return Some((Vec::new(), OverflowLease(Vec::new(), Vec::new())));
    }
    let mut out = Vec::with_capacity(count);
    let mut leased = Vec::with_capacity(count);
    {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let pool = st.overflow.get_or_insert_with(|| OverflowPool {
            heaps: Vec::new(),
            slots: OverflowSlots::new(),
        });
        for _ in 0..count {
            let (heap_idx, tile) = if let Some(reused) = pool.slots.pop_free() {
                reused
            } else {
                if pool.slots.needs_chunk() {
                    let Some(heap) = create_tier2_heap(device, u64::from(OVERFLOW_CHUNK_TILES) * TILE_BYTES) else {
                        pool.slots.release(&mut leased);
                        return None;
                    };
                    STATS[ST_PHYSICAL].fetch_add(u64::from(OVERFLOW_CHUNK_TILES) * TILE_BYTES, Ordering::Relaxed);
                    pool.heaps.push(heap);
                    pool.slots.push_chunk();
                }
                pool.slots.take_fresh()
            };
            let heap = pool.heaps[heap_idx].clone();
            out.push((heap_idx, heap, tile));
            leased.push((heap_idx, tile));
        }
    }
    STATS[ST_OVERFLOW].fetch_add(count as u64, Ordering::Relaxed);
    Some((out, OverflowLease(leased, Vec::new())))
}

#[derive(Clone)]
struct TileTarget {
    heap_key: usize,
    heap: ID3D12Heap,
    tile: u32,
}

fn coalesce_runs(tiles: &[u32]) -> Vec<(u32, u32)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &t in tiles {
        match runs.last_mut() {
            Some(last) if last.0 + last.1 == t => last.1 += 1,
            _ => runs.push((t, 1)),
        }
    }
    runs
}

pub(crate) fn try_create(
    host: &Host,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
    clear: Option<&D3D12_CLEAR_VALUE>,
    address: usize,
    xbox_bytes: u64,
) -> Option<(ID3D12Resource, AliasFootprint, OverflowLease)> {
    if !on() || address == 0 || xbox_bytes < TILE_BYTES {
        return None;
    }
    if desc.SampleDesc.Count > 1 {
        refuse(Refusal::Shape, xbox_bytes);
        return None;
    }
    let (heap2, tiled_tier) = tiers(&host.device);
    if !heap2 || tiled_tier < D3D12_TILED_RESOURCES_TIER_2.0 {
        return None;
    }
    match desc.Dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => {}
        D3D12_RESOURCE_DIMENSION_TEXTURE3D if tiled_tier >= D3D12_TILED_RESOURCES_TIER_3.0 => {}
        _ => {
            refuse(Refusal::Shape, xbox_bytes);
            return None;
        }
    }
    let found = if strict() {
        crate::inplace::section_pages(address, xbox_bytes as usize)
    } else {
        crate::inplace::aliased_section_pages(address, xbox_bytes as usize).map(|(s, b, p)| (s, b, p, true))
    };
    let Some((section, section_bytes, pages, shared)) = found else {
        let why = if crate::inplace::spans_sections(address, xbox_bytes as usize) {
            Refusal::TwoSections
        } else {
            Refusal::NotShared
        };
        refuse(why, xbox_bytes);
        return None;
    };
    if !shared && !single_view() {
        refuse(Refusal::SingleView, xbox_bytes);
        return None;
    }
    if section_bytes == 0 || section_bytes > MAX_SECTION_BYTES || pages.is_empty() {
        refuse(Refusal::Section, xbox_bytes);
        return None;
    }
    let all_pages = pages.len();
    let pages = if strict() {
        match whole_pages(address, xbox_bytes, &pages) {
            Ok(p) => p,
            Err(why) => {
                refuse(why, xbox_bytes);
                return None;
            }
        }
    } else {
        pages
    };
    let mut d = *desc;
    d.Layout = D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE;
    d.Alignment = 0;
    let mut texture: Option<ID3D12Resource> = None;
    let made = unsafe {
        host.device.CreateReservedResource(
            &d,
            state,
            clear.map(|c| c as *const D3D12_CLEAR_VALUE),
            &mut texture,
        )
    };
    if made.is_err() {
        STATS[ST_FALLBACK].fetch_add(1, Ordering::Relaxed);
        refuse(Refusal::Create, xbox_bytes);
        return None;
    }
    let texture = texture?;

    let subresource_count = u32::from(d.MipLevels.max(1))
        * if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize.max(1)) };
    let mut total_tiles = 0u32;
    let mut packed = D3D12_PACKED_MIP_INFO::default();
    let mut tile_shape = D3D12_TILE_SHAPE::default();
    let mut num_sub = subresource_count;
    let mut tilings = vec![D3D12_SUBRESOURCE_TILING::default(); subresource_count as usize];
    unsafe {
        host.device.GetResourceTiling(
            &texture,
            Some(&mut total_tiles),
            Some(&mut packed),
            Some(&mut tile_shape),
            Some(&mut num_sub),
            0,
            tilings.as_mut_ptr(),
        );
    }
    if total_tiles == 0 {
        STATS[ST_FALLBACK].fetch_add(1, Ordering::Relaxed);
        refuse(Refusal::Create, xbox_bytes);
        return None;
    }
    let total = total_tiles as usize;
    let overflow_needed = total.saturating_sub(pages.len());
    if overflow_needed > MAX_OVERFLOW_TILES {
        STATS[ST_FALLBACK].fetch_add(1, Ordering::Relaxed);
        refuse(Refusal::Overflow, xbox_bytes);
        tracing::debug!(
            total_tiles,
            xbox_pages = pages.len(),
            width = d.Width,
            height = d.Height,
            format = d.Format.0,
            "alias_rt: tile count exceeds xbox pages by >32, falling back to committed"
        );
        return None;
    }
    struct SubPlan {
        subresource: u32,
        w: u32,
        h: u32,
        packed: bool,
        start_tile: usize,
        count: usize,
    }
    let mut plans: Vec<SubPlan> = Vec::new();
    let mut cursor = 0usize;
    let mips = u32::from(d.MipLevels.max(1));
    let slices = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize.max(1)) };
    let std_mips = u32::from(packed.NumStandardMips);
    for slice in 0..slices {
        for mip in 0..std_mips.min(mips) {
            let sub = slice * mips + mip;
            let t = tilings.get(sub as usize)?;
            let cnt = (t.WidthInTiles * u32::from(t.HeightInTiles) * u32::from(t.DepthInTiles)) as usize;
            if cnt > 0 && t.StartTileIndexInOverallResource != D3D12_PACKED_TILE {
                let start = t.StartTileIndexInOverallResource as usize;
                if start + cnt > total {
                    refuse(Refusal::Coverage, xbox_bytes);
                    return None;
                }
                plans.push(SubPlan {
                    subresource: sub,
                    w: t.WidthInTiles.max(1),
                    h: u32::from(t.HeightInTiles).max(1),
                    packed: false,
                    start_tile: start,
                    count: cnt,
                });
                cursor = cursor.max(start + cnt);
            }
        }
        if packed.NumTilesForPackedMips > 0 && std_mips < mips {
            let sub = slice * mips + std_mips;
            let cnt = packed.NumTilesForPackedMips as usize;
            let start = if slices == 1 {
                packed.StartTileIndexInOverallResource as usize
            } else {
                cursor
            };
            if start + cnt > total {
                refuse(Refusal::Coverage, xbox_bytes);
                return None;
            }
            plans.push(SubPlan {
                subresource: sub,
                w: cnt as u32,
                h: 1,
                packed: true,
                start_tile: start,
                count: cnt,
            });
            cursor = cursor.max(start + cnt);
        }
    }
    if plans.is_empty() {
        refuse(Refusal::Coverage, xbox_bytes);
        return None;
    }
    if strict() {
        let runs: Vec<(usize, usize)> = plans.iter().map(|p| (p.start_tile, p.count)).collect();
        if !covers_exactly(total, &runs) {
            refuse(Refusal::Coverage, xbox_bytes);
            tracing::debug!(
                total_tiles,
                planes_or_tail = ?runs,
                format = d.Format.0,
                "alias_rt: the mapping plan does not cover every tile once, committed instead"
            );
            return None;
        }
    }

    let Some(chunks) = ensure_chunks(&host.device, section, &pages[..total.min(pages.len())]) else {
        refuse(Refusal::Heap, xbox_bytes);
        return None;
    };
    let Some((overflow, mut overflow_lease)) = take_overflow_tiles(&host.device, overflow_needed) else {
        refuse(Refusal::Heap, xbox_bytes);
        return None;
    };
    let mut targets: Vec<TileTarget> = Vec::with_capacity(total);
    for &p in &pages[..total.min(pages.len())] {
        let c = p / CHUNK_TILES;
        let Some(h) = chunks.get(&c) else {
            refuse(Refusal::Heap, xbox_bytes);
            return None;
        };
        targets.push(TileTarget { heap_key: c as usize, heap: h.clone(), tile: p % CHUNK_TILES });
    }
    for (heap_idx, h, tile) in overflow {
        let key = usize::MAX - heap_idx - 1;
        targets.push(TileTarget { heap_key: key, heap: h, tile });
    }
    if strict() {
        let mut keys: Vec<usize> = Vec::new();
        for t in &targets {
            if !keys.contains(&t.heap_key) {
                keys.push(t.heap_key);
                overflow_lease.1.push(t.heap.clone());
            }
        }
        let shared_left_out = all_pages.saturating_sub(pages.len()) as u64;
        if shared_left_out > 0 {
            EVENTS[EV_BOUNDARY_TILES].fetch_add(shared_left_out, Ordering::Relaxed);
        }
    }

    let mapped = crate::host::with_copy_queue_sync(&host.device, |queue| {
        for plan in &plans {
            let mut off = 0usize;
            while off < plan.count {
                let first = &targets[plan.start_tile + off];
                let key = first.heap_key;
                let mut span = 1usize;
                while off + span < plan.count && targets[plan.start_tile + off + span].heap_key == key {
                    span += 1;
                }
                let tile_indices: Vec<u32> = (0..span).map(|k| targets[plan.start_tile + off + k].tile).collect();
                let runs = coalesce_runs(&tile_indices);
                let flags = vec![D3D12_TILE_RANGE_FLAG_NONE; runs.len()];
                let starts: Vec<u32> = runs.iter().map(|r| r.0).collect();
                let counts: Vec<u32> = runs.iter().map(|r| r.1).collect();
                let (x, y, z) = if plan.packed {
                    (off as u32, 0, 0)
                } else {
                    let o = off as u32;
                    let wh = plan.w * plan.h;
                    (o % plan.w, (o / plan.w) % plan.h, o / wh)
                };
                let coord = D3D12_TILED_RESOURCE_COORDINATE {
                    X: x,
                    Y: y,
                    Z: z,
                    Subresource: plan.subresource,
                };
                let region = D3D12_TILE_REGION_SIZE {
                    NumTiles: span as u32,
                    UseBox: false.into(),
                    ..Default::default()
                };
                unsafe {
                    queue.UpdateTileMappings(
                        &texture,
                        1,
                        Some(&raw const coord),
                        Some(&raw const region),
                        &first.heap,
                        runs.len() as u32,
                        Some(flags.as_ptr()),
                        Some(starts.as_ptr()),
                        Some(counts.as_ptr()),
                        D3D12_TILE_MAPPING_FLAG_NONE,
                    );
                }
                off += span;
            }
        }
    });
    if let Err(e) = mapped {
        tracing::warn!(error = %e, "alias_rt: UpdateTileMappings failed, falling back to committed");
        STATS[ST_FALLBACK].fetch_add(1, Ordering::Relaxed);
        refuse(Refusal::Heap, xbox_bytes);
        return None;
    }

    let n = STATS[ST_COUNT].fetch_add(1, Ordering::Relaxed) + 1;
    let virt = STATS[ST_VIRTUAL].fetch_add(u64::from(total_tiles) * TILE_BYTES, Ordering::Relaxed)
        + u64::from(total_tiles) * TILE_BYTES;
    let phys = STATS[ST_PHYSICAL].load(Ordering::Relaxed);
    if n == 1 || n.is_power_of_two() || n.is_multiple_of(50) {
        tracing::info!(
            aliased_rts = n,
            virtual_mb = virt >> 20,
            physical_mb = phys >> 20,
            saved_mb = virt.saturating_sub(phys) >> 20,
            overflow_tiles = STATS[ST_OVERFLOW].load(Ordering::Relaxed),
            fallbacks = STATS[ST_FALLBACK].load(Ordering::Relaxed),
            "physical-page transient RT aliasing active"
        );
    }
    if !shared {
        EVENTS[EV_SINGLE_VIEW].fetch_add(1, Ordering::Relaxed);
    }
    let mut footprint = AliasFootprint::new(section, &pages[..total.min(pages.len())]);
    footprint.host_bytes = u64::from(total_tiles) * TILE_BYTES;
    Some((texture, footprint, overflow_lease))
}

#[cfg(test)]
fn test_device(test: &str) -> Option<ID3D12Device> {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    let Some((adapter, name, _)) = leila_shader::emit::host::hardware_adapter() else {
        eprintln!("{test}: not run: no hardware adapter");
        return None;
    };
    if name.contains("5070") || std::env::var_os("LEILA_ADAPTER").is_none() {
        eprintln!("{test}: not run: LEILA_ADAPTER must name a card other than the RTX 5070 (it is {name})");
        return None;
    }
    let mut dev: Option<ID3D12Device> = None;
    if unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut dev) }.is_err() {
        eprintln!("{test}: not run: no device on {name}");
        return None;
    }
    let device = dev?;
    let mut opts = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    let ok = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut opts).cast(), std::mem::size_of_val(&opts) as u32)
    }
    .is_ok();
    if !ok
        || opts.ResourceHeapTier.0 < D3D12_RESOURCE_HEAP_TIER_2.0
        || opts.TiledResourcesTier.0 < D3D12_TILED_RESOURCES_TIER_2.0
    {
        eprintln!("{test}: not run: {name} lacks heap tier 2 or tiled resources tier 2");
        return None;
    }
    eprintln!("{test}: on {name}");
    Some(device)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RTV: u32 = 0x4;
    const UAV: u32 = 0x8;
    const SRV: u32 = 0x80;
    const COPY_SRC: u32 = 0x800;

    #[test]
    fn overflow_slots_recycle_released_tiles_without_growing_chunks() {
        let mut slots = OverflowSlots::new();
        let mut batch = Vec::new();
        for _ in 0..8 {
            if let Some(reused) = slots.pop_free() {
                batch.push(reused);
            } else {
                if slots.needs_chunk() {
                    slots.push_chunk();
                }
                batch.push(slots.take_fresh());
            }
        }
        assert_eq!(slots.chunks, 1);
        assert_eq!(slots.next_tile, 8);
        slots.release(&mut batch);
        assert!(batch.is_empty());

        for _ in 0..100 {
            let mut next = Vec::new();
            for _ in 0..8 {
                next.push(slots.pop_free().expect("reused tile"));
            }
            assert_eq!(slots.chunks, 1);
            assert_eq!(slots.next_tile, 8);
            slots.release(&mut next);
        }
    }

    #[test]
    fn coalesce_runs_merges_contiguous_tile_ranges() {
        assert_eq!(coalesce_runs(&[]), vec![]);
        assert_eq!(coalesce_runs(&[5]), vec![(5, 1)]);
        assert_eq!(coalesce_runs(&[0, 1, 2, 10, 11, 3, 4]), vec![(0, 3), (10, 2), (3, 2)]);
        assert_eq!(coalesce_runs(&[7, 7, 8]), vec![(7, 1), (7, 2)]);
    }

    #[test]
    fn read_only_list_emits_no_aliasing_barrier() {
        let mut owners = OwnerTable::default();
        let fp = AliasFootprint::new(1, &[0, 1, 2, 3]);

        let mut list1 = ListAliasTracker::<u64>::default();
        assert!(!list1.record_touch(10, &10, &fp, RTV));
        assert!(list1.resolve_prelude(&mut owners).is_empty());

        let mut list2 = ListAliasTracker::<u64>::default();
        assert!(!list2.record_touch(10, &10, &fp, SRV));
        assert!(!list2.record_touch(10, &10, &fp, COPY_SRC));
        assert!(!list2.has_writes());
        assert!(list2.resolve_prelude(&mut owners).is_empty());
    }

    #[test]
    fn same_resource_rmw_emits_no_spurious_aliasing_barrier() {
        let mut owners = OwnerTable::default();
        let fp = AliasFootprint::new(1, &[4, 5, 6, 7]);

        let mut list1 = ListAliasTracker::<u64>::default();
        assert!(!list1.record_touch(10, &10, &fp, RTV));
        assert!(!list1.record_touch(10, &10, &fp, SRV));
        assert!(!list1.record_touch(10, &10, &fp, RTV));
        assert!(list1.resolve_prelude(&mut owners).is_empty());

        let mut list2 = ListAliasTracker::<u64>::default();
        assert!(!list2.record_touch(10, &10, &fp, RTV));
        assert!(list2.resolve_prelude(&mut owners).is_empty());
    }

    #[test]
    fn cross_list_and_partial_overlap_handoffs_emit_prelude_barrier() {
        let mut owners = OwnerTable::default();
        let fp_a = AliasFootprint::new(1, &[0, 1, 2, 3]);
        let fp_b = AliasFootprint::new(1, &[2, 3, 4, 5]);
        let fp_c = AliasFootprint::new(1, &[6, 7]);

        let mut list1 = ListAliasTracker::<u64>::default();
        assert!(!list1.record_touch(1, &1, &fp_a, RTV));
        assert!(list1.resolve_prelude(&mut owners).is_empty());

        let mut list2 = ListAliasTracker::<u64>::default();
        assert!(!list2.record_touch(2, &2, &fp_b, UAV));
        assert!(!list2.record_touch(3, &3, &fp_c, RTV));
        assert_eq!(list2.resolve_prelude(&mut owners), vec![2]);

        let mut list3 = ListAliasTracker::<u64>::default();
        assert!(!list3.record_touch(1, &1, &fp_a, RTV));
        assert_eq!(list3.resolve_prelude(&mut owners), vec![1]);

        owners.section_gone(1);
        let mut list4 = ListAliasTracker::<u64>::default();
        assert!(!list4.record_touch(2, &2, &fp_b, RTV));
        assert!(list4.resolve_prelude(&mut owners).is_empty());
    }

    #[test]
    fn intra_list_read_then_alias_write_defers_barrier_past_read() {
        let mut owners = OwnerTable::default();
        let fp = AliasFootprint::new(7, &[10, 11]);

        let mut list1 = ListAliasTracker::<u64>::default();
        assert!(!list1.record_touch(100, &100, &fp, RTV));
        assert!(list1.resolve_prelude(&mut owners).is_empty());

        let mut list2 = ListAliasTracker::<u64>::default();
        assert!(!list2.record_touch(100, &100, &fp, SRV));
        assert!(list2.record_touch(200, &200, &fp, RTV));
        assert!(!list2.record_touch(200, &200, &fp, SRV));
        assert!(!list2.record_touch(200, &200, &fp, RTV));
        assert!(list2.resolve_prelude(&mut owners).is_empty());

        let mut list3 = ListAliasTracker::<u64>::default();
        assert!(!list3.record_touch(100, &100, &fp, RTV));
        assert_eq!(list3.resolve_prelude(&mut owners), vec![100]);

        list2.clear();
        assert!(!list2.has_writes());
        assert!(!list2.record_touch(200, &200, &fp, SRV));
    }

    #[test]
    fn aliased_rt_read_after_write_and_handoff_on_d3d12() {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

        let Some(device) = test_device("aliased_rt_read_after_write_and_handoff_on_d3d12") else { return };

        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("direct queue");
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .expect("allocator");
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .expect("command list");
            list.Close().expect("initial close");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            let event = CreateEventW(None, false, false, None).expect("event");
            let mut fence_val = 0u64;

            let mut heap: Option<ID3D12Heap> = None;
            device
                .CreateHeap(
                    &D3D12_HEAP_DESC {
                        SizeInBytes: TILE_BYTES,
                        Properties: D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        Flags: D3D12_HEAP_FLAG_NONE,
                        ..Default::default()
                    },
                    &mut heap,
                )
                .expect("tier-2 heap");
            let heap = heap.expect("heap");

            let rt_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 64,
                Height: 64,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let make_rt = |init_state| -> ID3D12Resource {
                let mut r: Option<ID3D12Resource> = None;
                device
                    .CreateReservedResource(&rt_desc, init_state, None, &mut r)
                    .expect("reserved RT");
                let r = r.expect("reserved RT");
                let coord = D3D12_TILED_RESOURCE_COORDINATE::default();
                let region = D3D12_TILE_REGION_SIZE { NumTiles: 1, ..Default::default() };
                let flag = D3D12_TILE_RANGE_FLAG_NONE;
                let start = 0u32;
                let count = 1u32;
                queue.UpdateTileMappings(
                    &r,
                    1,
                    Some(&raw const coord),
                    Some(&raw const region),
                    &heap,
                    1,
                    Some(&raw const flag),
                    Some(&raw const start),
                    Some(&raw const count),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
                r
            };
            let rt_a = make_rt(D3D12_RESOURCE_STATE_RENDER_TARGET);
            let rt_b = make_rt(D3D12_RESOURCE_STATE_RENDER_TARGET);

            let rtv_heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 2,
                    ..Default::default()
                })
                .expect("rtv heap");
            let inc = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
            let rtv_a = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            let rtv_b = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_a.ptr + inc as usize };
            device.CreateRenderTargetView(&rt_a, None, rtv_a);
            device.CreateRenderTargetView(&rt_b, None, rtv_b);

            let mut rb: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256 * 64 * 2,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut rb,
                )
                .expect("readback buffer");
            let rb = rb.expect("readback");

            let mut run = |f: &dyn Fn(&ID3D12GraphicsCommandList)| {
                alloc.Reset().expect("alloc reset");
                list.Reset(&alloc, None).expect("list reset");
                f(&list);
                list.Close().expect("list close");
                let cmd: ID3D12CommandList = windows::core::Interface::cast(&list).expect("cast");
                queue.ExecuteCommandLists(&[Some(cmd)]);
                fence_val += 1;
                queue.Signal(&fence, fence_val).expect("signal");
                if fence.GetCompletedValue() < fence_val {
                    fence.SetEventOnCompletion(fence_val, event).expect("event");
                    WaitForSingleObject(event, INFINITE);
                }
            };
            let copy_rt = |cmd: &ID3D12GraphicsCommandList, src: &ID3D12Resource, dst_off: u64| {
                let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(rb.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: dst_off,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                                Width: 64,
                                Height: 64,
                                Depth: 1,
                                RowPitch: 256,
                            },
                        },
                    },
                };
                let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(src.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                cmd.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                let _ = std::mem::ManuallyDrop::into_inner(dst_loc.pResource);
                let _ = std::mem::ManuallyDrop::into_inner(src_loc.pResource);
            };
            let trans = |r: &ID3D12Resource, before, after| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(r),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: before,
                        StateAfter: after,
                    }),
                },
            };
            let read_pixel = |off: usize| -> [u8; 4] {
                let mut ptr = std::ptr::null_mut();
                rb.Map(0, None, Some(&mut ptr)).expect("map");
                let px = *(ptr.cast::<u8>().add(off) as *const [u8; 4]);
                rb.Unmap(0, None);
                px
            };
            let assert_px = |got: [u8; 4], exp: [u8; 4], label: &str| {
                for i in 0..4 {
                    assert!(
                        got[i].abs_diff(exp[i]) <= 1,
                        "{label}: got {got:?}, expected {exp:?}"
                    );
                }
            };

            let fp = AliasFootprint::new(1, &[0]);
            let mut owners = OwnerTable::default();

            let mut t1 = ListAliasTracker::<usize>::default();
            assert!(!t1.record_touch(1, &0, &fp, RTV));
            assert!(!t1.record_touch(1, &0, &fp, COPY_SRC));
            assert!(t1.resolve_prelude(&mut owners).is_empty());
            run(&|cmd| {
                cmd.ClearRenderTargetView(rtv_a, &[0.25, 0.5, 0.75, 1.0], None);
                let b = trans(&rt_a, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
                cmd.ResourceBarrier(&[b]);
            });

            let mut t2 = ListAliasTracker::<usize>::default();
            assert!(!t2.record_touch(1, &0, &fp, COPY_SRC));
            assert!(t2.resolve_prelude(&mut owners).is_empty());
            run(&|cmd| copy_rt(cmd, &rt_a, 0));
            assert_px(read_pixel(0), [64, 128, 191, 255], "list 2 readback of RT A");

            let mut t3 = ListAliasTracker::<usize>::default();
            assert!(!t3.record_touch(2, &1, &fp, RTV));
            assert!(!t3.record_touch(2, &1, &fp, COPY_SRC));
            assert_eq!(t3.resolve_prelude(&mut owners), vec![1]);
            run(&|cmd| {
                cmd.ResourceBarrier(&[aliasing_barrier(&rt_b)]);
                cmd.ClearRenderTargetView(rtv_b, &[0.75, 0.25, 0.5, 1.0], None);
                let b = trans(&rt_b, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
                cmd.ResourceBarrier(&[b]);
            });

            let mut t4 = ListAliasTracker::<usize>::default();
            assert!(!t4.record_touch(2, &1, &fp, COPY_SRC));
            assert!(t4.resolve_prelude(&mut owners).is_empty());
            run(&|cmd| copy_rt(cmd, &rt_b, 0));
            assert_px(read_pixel(0), [191, 64, 128, 255], "list 4 readback of RT B");

            let mut t5 = ListAliasTracker::<usize>::default();
            assert!(!t5.record_touch(2, &1, &fp, COPY_SRC));
            assert!(t5.record_touch(1, &0, &fp, RTV));
            assert!(!t5.record_touch(1, &0, &fp, COPY_SRC));
            assert!(t5.resolve_prelude(&mut owners).is_empty());
            run(&|cmd| {
                copy_rt(cmd, &rt_b, 0);
                cmd.ResourceBarrier(&[aliasing_barrier(&rt_a)]);
                let b1 = trans(&rt_a, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
                cmd.ResourceBarrier(&[b1]);
                cmd.ClearRenderTargetView(rtv_a, &[0.1, 0.9, 0.2, 1.0], None);
                let b2 = trans(&rt_a, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
                cmd.ResourceBarrier(&[b2]);
                copy_rt(cmd, &rt_a, 256 * 64);
            });
            assert_px(read_pixel(0), [191, 64, 128, 255], "list 5 RT B read before handoff");
            assert_px(read_pixel(256 * 64), [26, 230, 51, 255], "list 5 RT A write after handoff");

            let _ = CloseHandle(event);
        }
    }
}

#[cfg(test)]
mod strict_tests {
    use super::*;

    const RTV: u32 = 0x4;
    const UAV: u32 = 0x8;
    const SRV: u32 = 0x80;

    #[test]
    fn mode1_leaves_a_write_after_a_first_read_without_any_barrier() {
        let mut owners = OwnerTable::default();
        let fp = AliasFootprint::new(1, &[0, 1]);
        let mut l1 = ListAliasTracker::<u64>::new(false);
        assert!(!l1.record_touch(1, &1, &fp, RTV));
        l1.resolve_prelude(&mut owners);
        let mut l2 = ListAliasTracker::<u64>::new(false);
        assert!(!l2.record_touch(2, &2, &fp, SRV));
        assert!(!l2.record_touch(2, &2, &fp, RTV));
        assert!(l2.resolve_prelude(&mut owners).is_empty(), "mode 1 emits nothing here");
        let mut owners = OwnerTable::default();
        let mut l1 = ListAliasTracker::<u64>::new(true);
        assert!(!l1.record_touch(1, &1, &fp, RTV));
        assert_eq!(l1.resolve_prelude(&mut owners), vec![1], "first write on never-written pages");
        let mut l2 = ListAliasTracker::<u64>::new(true);
        assert!(!l2.record_touch(2, &2, &fp, SRV));
        assert!(!l2.record_touch(2, &2, &fp, RTV));
        assert_eq!(l2.resolve_prelude(&mut owners), vec![2]);
    }

    #[test]
    fn strict_keeps_a_texture_others_only_read_since_its_own_write() {
        let a = AliasFootprint::new(3, &[4, 5, 6]);
        let b = AliasFootprint::new(3, &[6, 7]);
        let mut l = ListAliasTracker::<u64>::new(true);
        let t = l.record_use(10, &10, &a, RTV, Via::Bind);
        assert!(!t.activate && !t.kept);
        assert!(!l.record_use(11, &11, &b, SRV, Via::Bind).activate);
        let t = l.record_use(10, &10, &a, RTV, Via::Bind);
        assert!(t.activate, "another texture touched its pages");
        assert!(t.kept, "but only read them: no discard");
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(10, &10, &a, UAV, Via::Bind);
        l.record_use(11, &11, &b, SRV, Via::Barrier);
        let t = l.record_use(10, &10, &a, UAV, Via::Bind);
        assert!(t.activate && t.kept);
    }

    #[test]
    fn strict_discards_where_another_texture_wrote_or_the_list_did_not_write_it() {
        let a = AliasFootprint::new(3, &[4, 5, 6]);
        let b = AliasFootprint::new(3, &[6, 7]);
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(10, &10, &a, RTV, Via::Bind);
        l.record_use(11, &11, &b, RTV, Via::Bind);
        let t = l.record_use(10, &10, &a, RTV, Via::Bind);
        assert!(t.activate && !t.kept);
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(10, &10, &a, SRV, Via::Bind);
        l.record_use(11, &11, &b, SRV, Via::Bind);
        let t = l.record_use(10, &10, &a, RTV, Via::Bind);
        assert!(t.activate && !t.kept);
        let part = AliasFootprint::new(3, &[4]);
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(12, &12, &part, RTV, Via::Bind);
        l.record_use(10, &10, &a, RTV, Via::Bind);
        l.record_use(11, &11, &b, SRV, Via::Bind);
        let t = l.record_use(12, &12, &part, RTV, Via::Bind);
        assert!(t.activate && !t.kept, "page 4's last write is texture 10's");
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(10, &10, &a, RTV, Via::Bind);
        l.record_use(11, &11, &b, SRV, Via::Bind);
        let t = l.record_use_init(10, &10, &a, RTV, Via::Other, true);
        assert!(t.activate && t.init && !t.kept);
        let mut l = ListAliasTracker::<u64>::new(false);
        l.record_use(10, &10, &a, RTV, Via::Bind);
        l.record_use(11, &11, &b, SRV, Via::Bind);
        assert!(!l.record_use(10, &10, &a, RTV, Via::Bind).kept);
    }

    #[test]
    fn strict_activates_once_per_takeover_and_never_for_reads_only() {
        let mut owners = OwnerTable::default();
        let a = AliasFootprint::new(3, &[4, 5, 6]);
        let b = AliasFootprint::new(3, &[6, 7]);
        let mut l1 = ListAliasTracker::<u64>::new(true);
        assert!(!l1.record_touch(10, &10, &a, RTV));
        assert_eq!(l1.resolve_prelude(&mut owners), vec![10]);
        let mut l2 = ListAliasTracker::<u64>::new(true);
        assert!(!l2.record_touch(10, &10, &a, RTV));
        assert!(l2.resolve_prelude(&mut owners).is_empty());
        let mut l3 = ListAliasTracker::<u64>::new(true);
        assert!(!l3.record_touch(20, &20, &b, SRV));
        assert!(l3.resolve_prelude(&mut owners).is_empty());
        let mut l4 = ListAliasTracker::<u64>::new(true);
        assert!(!l4.record_touch(10, &10, &a, SRV));
        assert!(l4.record_touch(20, &20, &b, RTV));
        assert!(!l4.record_touch(20, &20, &b, RTV), "a second write of B is no activation");
        assert!(l4.resolve_prelude(&mut owners).is_empty());
        let mut l5 = ListAliasTracker::<u64>::new(true);
        assert!(!l5.record_touch(10, &10, &a, RTV));
        assert_eq!(l5.resolve_prelude(&mut owners), vec![10]);
    }

    #[test]
    fn tile_ownership_finds_two_live_textures_on_one_tile() {
        let mut owners = OwnerTable::default();
        let a = AliasFootprint::new(9, &[0, 1, 2, 3]);
        let b = AliasFootprint::new(9, &[3, 4]);
        let c = AliasFootprint::new(9, &[8]);
        let mut l1 = ListAliasTracker::<u64>::new(true);
        l1.record_touch(1, &1, &a, RTV);
        l1.resolve_prelude(&mut owners);
        let mut l2 = ListAliasTracker::<u64>::new(true);
        l2.record_touch(2, &2, &b, RTV);
        assert_eq!(l2.written_by_other(1, &a), Some(2));
        assert_eq!(l2.written_by_other(2, &b), None);
        assert_eq!(l2.written_by_other(3, &c), None);
        l2.resolve_prelude(&mut owners);
        let l3 = ListAliasTracker::<u64>::new(true);
        assert_eq!(l3.local_writer_conflict(1, &a, |p| Some(owners.owner(9, p))), Some(2));
        assert_eq!(l3.local_writer_conflict(2, &b, |p| Some(owners.owner(9, p))), None);
        let mut l4 = ListAliasTracker::<u64>::new(true);
        l4.record_touch(1, &1, &a, RTV);
        assert_eq!(l4.local_writer_conflict(1, &a, |p| Some(owners.owner(9, p))), None);
        assert_eq!(l4.local_writer_conflict(2, &b, |p| Some(owners.owner(9, p))), Some(1));
    }

    #[test]
    fn whole_pages_leave_out_pages_shared_with_neighbours() {
        let k = TILE_BYTES as usize;
        assert_eq!(whole_pages(4 * k, 2 * TILE_BYTES, &[7, 8]), Ok(vec![7, 8]));
        assert_eq!(whole_pages(4 * k + 4096, 2 * TILE_BYTES, &[7, 8, 9]), Ok(vec![8]));
        assert_eq!(whole_pages(4 * k, TILE_BYTES + 4096, &[7, 8]), Ok(vec![7]));
        assert_eq!(whole_pages(4 * k + 4096, TILE_BYTES, &[7, 8]), Err(Refusal::Boundary));
        assert_eq!(whole_pages(4 * k, 3 * TILE_BYTES, &[7, 8, 7]), Err(Refusal::RepeatedPage));
    }

    #[test]
    fn coverage_needs_every_tile_once() {
        assert!(covers_exactly(4, &[(0, 2), (2, 2)]));
        assert!(!covers_exactly(4, &[(0, 2)]), "a second plane left unmapped");
        assert!(!covers_exactly(4, &[(0, 3), (2, 2)]), "a tile mapped twice");
        assert!(!covers_exactly(4, &[(3, 2)]), "past the end");
        assert!(covers_exactly(0, &[]));
    }

    #[test]
    fn reads_are_judged_in_submission_order_not_recording_order() {
        let mut owners = OwnerTable::default();
        let a = AliasFootprint::new(5, &[10, 11, 12]);
        let b = AliasFootprint::new(5, &[11, 12, 13]);
        let mut m = ListAliasTracker::<u64>::new(true);
        m.record_use(2, &2, &b, RTV, Via::Bind);
        assert!(m.read_conflicts(&owners).is_empty());
        m.resolve_prelude(&mut owners);
        let mut l = ListAliasTracker::<u64>::new(true);
        let touch = l.record_use(1, &1, &a, SRV, Via::Bind);
        assert_eq!(touch.conflict, None, "nothing written in L before the read");
        assert_eq!(l.local_writer_conflict(1, &a, |p| Some(owners.owner(5, p))), Some(2));
        let mut k = ListAliasTracker::<u64>::new(true);
        assert!(!k.record_use(1, &1, &a, RTV, Via::Bind).activate);
        assert!(k.read_conflicts(&owners).is_empty());
        assert_eq!(k.resolve_prelude(&mut owners), vec![1], "K activates A");
        assert!(l.read_conflicts(&owners).is_empty(), "at L's submission A is A's");
        l.resolve_prelude(&mut owners);
        let mut m2 = ListAliasTracker::<u64>::new(true);
        m2.record_use(2, &2, &b, RTV, Via::Bind);
        m2.resolve_prelude(&mut owners);
        let mut l2 = ListAliasTracker::<u64>::new(true);
        l2.record_use(1, &1, &a, SRV, Via::Barrier);
        l2.record_use(1, &1, &a, SRV, Via::Bind);
        assert_eq!(l2.reads.len(), 1, "the same pages, one read");
        assert_eq!(l2.read_conflicts(&owners), vec![ReadConflict {
            serial: 1,
            via: Via::Bind,
            writer: 2,
            writer_via: Via::Bind,
            at_submission: true,
            site: Site::Unnamed,
            vouched: false,
        }]);
    }

    #[test]
    fn a_read_after_another_write_in_the_list_is_found_at_once() {
        let owners = OwnerTable::default();
        let a = AliasFootprint::new(5, &[0, 1, 2, 3]);
        let b = AliasFootprint::new(5, &[2, 3]);
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(1, &1, &a, RTV, Via::Bind);
        assert!(l.record_use(2, &2, &b, 0x8, Via::Barrier).activate, "B takes A's pages in the list");
        let touch = l.record_use(1, &1, &a, SRV, Via::Bind);
        assert_eq!(
            touch.conflict,
            Some(ReadConflict {
                serial: 1,
                via: Via::Bind,
                writer: 2,
                writer_via: Via::Barrier,
                at_submission: false,
                site: Site::Unnamed,
                vouched: false,
            })
        );
        assert!(!l.has_reads(), "every page of A was written in the list");
        assert!(l.read_conflicts(&owners).is_empty());
        let touch = l.record_use(1, &1, &a, 0x0, Via::Barrier);
        assert_eq!(touch.conflict.map(|c| c.via), Some(Via::Barrier));
    }

    #[test]
    fn pages_the_list_did_not_write_wait_for_submission() {
        let mut owners = OwnerTable::default();
        let a = AliasFootprint::new(5, &[0, 1, 2, 3, 4, 5]);
        let c = AliasFootprint::new(5, &[0, 1]);
        let d = AliasFootprint::new(5, &[4]);
        let mut before = ListAliasTracker::<u64>::new(true);
        before.record_use(3, &3, &c, RTV, Via::Other);
        before.resolve_prelude(&mut owners);
        let mut l = ListAliasTracker::<u64>::new(true);
        let part = AliasFootprint::new(5, &[2, 3]);
        l.record_use(1, &1, &part, RTV, Via::Bind);
        l.record_use(4, &4, &d, RTV, Via::Bind);
        let touch = l.record_use(1, &1, &a, SRV, Via::Other);
        assert_eq!(touch.conflict.map(|c| c.writer), Some(4), "page 4: D in the list");
        assert_eq!(l.reads[0].ranges, vec![(0, 2), (5, 6)], "pages 0, 1 and 5 wait");
        let found = l.read_conflicts(&owners);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].writer, found[0].writer_via, found[0].via), (3, Via::Other, Via::Other));
    }

    #[test]
    fn reads_are_not_kept_unless_checked() {
        let a = AliasFootprint::new(5, &[0, 1]);
        let mut l = ListAliasTracker::<u64>::new(false);
        l.record_use(1, &1, &a, SRV, Via::Bind);
        assert!(!l.has_reads());
        let mut l = ListAliasTracker::<u64>::new(false).with_reads(true);
        l.record_use(1, &1, &a, SRV, Via::Bind);
        assert!(l.has_reads());
        l.clear();
        assert!(!l.has_reads());
    }

    #[test]
    fn owner_via_bits_leave_the_serial_compare_alone() {
        let mut owners = OwnerTable::default();
        let a = AliasFootprint::new(6, &[7, 8]);
        owners.set_owner_via(&a, 9, Via::Other);
        assert_eq!(owners.owner(6, 7), 9);
        assert!(!owners.needs_activation(&a, 9));
        assert!(!owners.needs_barrier(&a, 9));
        assert!(owners.needs_activation(&a, 10));
        assert_eq!(owners.other_writer(6, &[(7, 9)], 10), Some((9, Via::Other)));
        assert_eq!(owners.other_writer(6, &[(7, 9)], 9), None);
        assert_eq!(owners.other_writer(6, &[(100, 200)], 10), None, "past the table");
    }

    #[test]
    fn discard_states_follow_the_flags() {
        assert_eq!(discard_state(0x1 | 0x4), Some(0x4));
        assert_eq!(discard_state(0x2), Some(0x10));
        assert_eq!(discard_state(0x4), None, "unordered access only: the aliasing barrier alone");
        assert_eq!(discard_state(0x8), None);
        assert_eq!(activation_without_discard(0x4, false), EV_UAV_ONLY);
        assert_eq!(activation_without_discard(0x4, true), EV_UAV_ONLY);
        assert_eq!(activation_without_discard(0x1 | 0x4, true), EV_INIT_BY_CLEAR);
        assert_eq!(activation_without_discard(0x2, true), EV_INIT_BY_CLEAR);
        assert_eq!(activation_without_discard(0x0, false), EV_NO_INIT);
    }

    #[test]
    fn output_bindings_are_writes_not_reads() {
        const UAV: u32 = 0x8;
        const DEPTH_WRITE: u32 = 0x10;
        const DEPTH_READ: u32 = 0x20;
        let a = AliasFootprint::new(2, &[0, 1, 2, 3]);
        let b = AliasFootprint::new(2, &[2, 3]);
        for wanted in [RTV, UAV, DEPTH_WRITE, RTV | UAV] {
            let mut l = ListAliasTracker::<u64>::new(true);
            l.record_use(1, &1, &a, RTV, Via::Bind);
            let touch = l.record_use(2, &2, &b, wanted, Via::Bind);
            assert!(touch.activate, "{wanted:#x}: an activation in the list");
            assert_eq!(touch.conflict, None, "{wanted:#x}: no read");
            assert!(!l.has_reads());
            let mut owners = OwnerTable::default();
            let mut k = ListAliasTracker::<u64>::new(true);
            k.record_use(1, &1, &a, RTV, Via::Bind);
            k.resolve_prelude(&mut owners);
            let mut m = ListAliasTracker::<u64>::new(true);
            let touch = m.record_use(2, &2, &b, wanted, Via::Bind);
            assert_eq!((touch.activate, touch.conflict), (false, None));
            assert!(m.read_conflicts(&owners).is_empty(), "{wanted:#x}: no read at submission");
            assert_eq!(m.resolve_prelude(&mut owners), vec![2]);
        }
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(2, &2, &b, RTV, Via::Bind);
        let touch = l.record_use(1, &1, &a, DEPTH_READ, Via::Bind);
        assert_eq!(touch.conflict.map(|c| (c.via, c.writer)), Some((Via::Bind, 2)));
        assert_eq!(idle_demoted(Via::Bind, false, Some(false)), Via::Idle);
        assert_eq!(idle_demoted(Via::Bind, false, Some(true)), Via::Bind);
        assert_eq!(idle_demoted(Via::Bind, false, None), Via::Bind, "marks off: a read");
        assert_eq!(idle_demoted(Via::Bind, true, Some(false)), Via::Bind);
        assert_eq!(idle_demoted(Via::Other, false, Some(false)), Via::Other);
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(1, &1, &a, RTV, Via::Bind);
        let touch = l.record_use(2, &2, &b, RTV, Via::Idle);
        assert!(touch.activate);
        assert_eq!(l.writes.last().map(|w| w.via), Some(Via::Bind), "an output binding is a binding's write");
    }

    #[test]
    fn partial_page_overlap_is_judged_per_page() {
        let mut owners = OwnerTable::default();
        let w = AliasFootprint::new(7, &(10..20).collect::<Vec<_>>());
        let r = AliasFootprint::new(7, &[14, 15]);
        let s = AliasFootprint::new(7, &[21, 22]);
        let straddle = AliasFootprint::new(7, &[19, 20]);
        let mut l0 = ListAliasTracker::<u64>::new(true);
        l0.record_use(2, &2, &r, RTV, Via::Bind);
        l0.record_use(3, &3, &s, RTV, Via::Bind);
        l0.record_use(4, &4, &straddle, RTV, Via::Bind);
        l0.resolve_prelude(&mut owners);
        let mut l1 = ListAliasTracker::<u64>::new(true);
        l1.record_use(1, &1, &w, RTV, Via::Bind);
        l1.resolve_prelude(&mut owners);
        let mut l2 = ListAliasTracker::<u64>::new(true);
        l2.record_use(2, &2, &r, SRV, Via::Bind);
        l2.record_use(3, &3, &s, SRV, Via::Bind);
        l2.record_use(4, &4, &straddle, SRV, Via::Bind);
        let found: Vec<(u64, u64)> = l2.read_conflicts(&owners).iter().map(|c| (c.serial, c.writer)).collect();
        assert_eq!(found, vec![(2, 1), (4, 1)], "R inside W and the straddler's page 19; S beside W is intact");
        let half = AliasFootprint::new(7, &[14]);
        let mut l3 = ListAliasTracker::<u64>::new(true);
        l3.record_use(2, &2, &half, RTV, Via::Bind);
        let touch = l3.record_use(2, &2, &r, SRV, Via::Bind);
        assert_eq!(touch.conflict, None);
        assert_eq!(l3.reads[0].ranges, vec![(15, 16)], "only page 15 waits for submission");
        assert_eq!(l3.read_conflicts(&owners).iter().map(|c| c.writer).collect::<Vec<_>>(), vec![1]);
        let mut l4 = ListAliasTracker::<u64>::new(true);
        l4.record_use(2, &2, &r, RTV, Via::Bind);
        l4.record_use(2, &2, &r, SRV, Via::Bind);
        assert!(!l4.has_reads());
    }

    #[test]
    fn lists_of_one_submission_are_judged_in_its_order() {
        let r = AliasFootprint::new(4, &[0, 1]);
        let w = AliasFootprint::new(4, &[0, 1, 2]);
        let start = || {
            let mut owners = OwnerTable::default();
            let mut l0 = ListAliasTracker::<u64>::new(true);
            l0.record_use(1, &1, &r, RTV, Via::Bind);
            l0.resolve_prelude(&mut owners);
            owners
        };
        let list = |serial, fp: &AliasFootprint, state| {
            let mut l = ListAliasTracker::<u64>::new(true);
            l.record_use(serial, &serial, fp, state, Via::Bind);
            l
        };
        let mut owners = start();
        let (k, l) = (list(2, &w, RTV), list(1, &r, SRV));
        assert!(k.read_conflicts(&owners).is_empty());
        assert_eq!(k.resolve_prelude(&mut owners), vec![2]);
        let found = l.read_conflicts(&owners);
        assert_eq!(found.iter().map(|c| (c.serial, c.writer, c.at_submission)).collect::<Vec<_>>(), vec![(1, 2, true)]);
        l.resolve_prelude(&mut owners);
        let mut owners = start();
        let (k, l) = (list(2, &w, RTV), list(1, &r, SRV));
        assert!(l.read_conflicts(&owners).is_empty(), "R is still R's when L runs");
        assert!(l.resolve_prelude(&mut owners).is_empty());
        assert_eq!(k.resolve_prelude(&mut owners), vec![2]);
        let mut owners = start();
        let mut one = ListAliasTracker::<u64>::new(true);
        assert_eq!(one.record_use(1, &1, &r, SRV, Via::Bind).conflict, None);
        assert!(one.record_use(2, &2, &w, RTV, Via::Bind).activate);
        assert!(one.read_conflicts(&owners).is_empty());
        one.resolve_prelude(&mut owners);
    }

    #[test]
    fn conflicts_are_told_apart_by_who_made_them() {
        let c = |via, writer_via| ReadConflict { serial: 1, via, writer: 2, writer_via, at_submission: true, site: Site::Unnamed, vouched: false };
        assert_eq!(conflict_kind(&c(Via::Bind, Via::Bind)), ConflictKind::TitleBound);
        assert_eq!(conflict_kind(&c(Via::Other, Via::Barrier)), ConflictKind::TitleCopied);
        assert_eq!(conflict_kind(&c(Via::Layer, Via::Bind)), ConflictKind::LayerRead);
        assert_eq!(conflict_kind(&c(Via::Bind, Via::Layer)), ConflictKind::LayerWriter);
        assert_eq!(conflict_kind(&c(Via::Idle, Via::Layer)), ConflictKind::Unsampled);
        assert_eq!(conflict_kind(&c(Via::Barrier, Via::Layer)), ConflictKind::Barrier);
        assert!(ConflictKind::LayerRead.hazard() && ConflictKind::LayerWriter.hazard());
        assert!(!ConflictKind::TitleBound.hazard() && !ConflictKind::Unsampled.hazard());
        let mut owners = OwnerTable::default();
        let a = AliasFootprint::new(6, &[7]);
        for via in [Via::Barrier, Via::Bind, Via::Other, Via::Layer, Via::Idle] {
            owners.set_owner_via(&a, SERIAL_MASK, via);
            assert_eq!(owners.other_writer(6, &[(7, 8)], 1), Some((SERIAL_MASK, via)));
        }
        let t = AliasFootprint::new(11, &[0, 1]);
        let r = AliasFootprint::new(11, &[1]);
        let mut owners = OwnerTable::default();
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(5, &5, &t, RTV, Via::Bind);
        l.resolve_prelude(&mut owners);
        let mut up = ListAliasTracker::<u64>::new(true);
        up.record_use(5, &5, &t, 0x8, Via::Layer);
        up.resolve_prelude(&mut owners);
        assert_eq!(owners.other_writer(11, &[(1, 2)], 6), Some((5, Via::Other)), "the upscaler's output, live");
        let mut take = ListAliasTracker::<u64>::new(true);
        take.record_use(6, &6, &r, RTV, Via::Bind);
        take.resolve_prelude(&mut owners);
        let mut up = ListAliasTracker::<u64>::new(true);
        up.record_use(5, &5, &t, 0x8, Via::Layer);
        assert_eq!(up.resolve_prelude(&mut owners), vec![5], "revived: activated");
        assert_eq!(owners.other_writer(11, &[(1, 2)], 6), Some((5, Via::Layer)));
        let mut read = ListAliasTracker::<u64>::new(true);
        read.record_use(6, &6, &r, SRV, Via::Bind);
        let found = read.read_conflicts(&owners);
        assert_eq!(found.iter().map(conflict_kind).collect::<Vec<_>>(), vec![ConflictKind::LayerWriter]);
        let mut before = ListAliasTracker::<u64>::new(true);
        let mut owners = OwnerTable::default();
        let b = AliasFootprint::new(6, &[7, 8]);
        before.record_use(2, &2, &b, RTV, Via::Bind);
        before.resolve_prelude(&mut owners);
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(1, &1, &a, SRV, Via::Idle);
        assert_eq!(l.read_conflicts(&owners)[0].via, Via::Idle);
        l.record_use(1, &1, &a, SRV, Via::Bind);
        assert_eq!(l.read_conflicts(&owners)[0].via, Via::Bind);
        l.record_use(1, &1, &a, SRV, Via::Layer);
        assert_eq!(l.read_conflicts(&owners)[0].via, Via::Layer);
    }

    #[test]
    fn a_whole_clear_first_needs_no_discard() {
        let a = AliasFootprint::new(8, &[0, 1]);
        let b = AliasFootprint::new(8, &[1, 2]);
        let taken = || {
            let mut owners = OwnerTable::default();
            let mut l = ListAliasTracker::<u64>::new(true);
            l.record_use(2, &2, &b, RTV, Via::Bind);
            l.resolve_prelude(&mut owners);
            owners
        };
        let mut owners = taken();
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use_init(1, &1, &a, RTV, Via::Other, true);
        l.record_use(1, &1, &a, RTV, Via::Bind);
        assert_eq!(l.resolve_prelude_init(&mut owners), vec![(1, true)]);
        let mut owners = taken();
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(1, &1, &a, RTV, Via::Bind);
        assert_eq!(l.resolve_prelude_init(&mut owners), vec![(1, false)], "a draw first: discarded");
        let mut owners = taken();
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(1, &1, &a, SRV, Via::Bind);
        l.record_use_init(1, &1, &a, RTV, Via::Other, true);
        assert_eq!(l.resolve_prelude_init(&mut owners), vec![(1, false)], "a read first: discarded");
        let mut l = ListAliasTracker::<u64>::new(true);
        assert!(!l.record_use_init(1, &1, &a, SRV, Via::Other, true).init);
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(1, &1, &a, RTV, Via::Bind);
        let touch = l.record_use_init(2, &2, &b, RTV, Via::Other, true);
        assert!(touch.activate && touch.init);
        let touch = l.record_use(1, &1, &a, RTV, Via::Bind);
        assert!(touch.activate && !touch.init);
        let d = |levels, layers| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 64,
            MipLevels: levels,
            DepthOrArraySize: layers,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        assert!(whole_desc(&d(1, 1)));
        assert!(!whole_desc(&d(2, 1)), "a view is one level of several");
        assert!(!whole_desc(&d(1, 6)), "a view may be one layer");
        assert!(stencil_format(45) && stencil_format(19) && stencil_format(44));
        assert!(!stencil_format(40) && !stencil_format(55), "D32 and D16 have no stencil");
    }

    #[test]
    fn the_title_vouches_for_a_layer_read_in_its_list() {
        let a = AliasFootprint::new(1, &[0, 1]);
        let b = AliasFootprint::new(1, &[1, 2]);
        let layer_read = |l: &mut ListAliasTracker<u64>, serial: u64, fp: &AliasFootprint| {
            l.record_use_site(serial, &serial, fp, SRV, Via::Layer, false, Site::MirrorLight)
        };
        let mut l = ListAliasTracker::<u64>::new(true);
        assert!(!l.held_by(1, &a), "nothing in the list yet");
        l.record_use(1, &1, &a, SRV, Via::Bind);
        assert!(l.held_by(1, &a), "the mask's draw read it");
        layer_read(&mut l, 1, &a);
        assert!(l.held_by(1, &a), "the layer's read changes nothing");
        assert!(!l.held_by(2, &b));
        l.record_use(2, &2, &b, RTV, Via::Bind);
        assert!(!l.held_by(1, &a), "B took page 1");
        assert!(l.held_by(1, &AliasFootprint::new(1, &[0])), "page 0 is still A's");
        assert!(l.held_by(2, &b));
        for via in [Via::Barrier, Via::Idle, Via::Layer] {
            let mut l = ListAliasTracker::<u64>::new(true);
            l.record_use(1, &1, &a, SRV, via);
            assert!(!l.held_by(1, &a), "{via:?}");
        }
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(1, &1, &a, UAV, Via::Layer);
        assert!(l.held_by(1, &a));
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(1, &1, &a, RTV, Via::Bind);
        l.record_use(1, &1, &a, SRV, Via::Barrier);
        assert!(l.held_by(1, &a), "its own barrier after its write");
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(1, &1, &AliasFootprint::new(1, &[0]), SRV, Via::Bind);
        l.record_use(3, &3, &AliasFootprint::new(1, &[1]), SRV, Via::Bind);
        layer_read(&mut l, 1, &a);
        assert!(l.held_by(1, &AliasFootprint::new(1, &[0])));
        assert!(!l.held_by(1, &a));
        assert!(!l.held_by(3, &AliasFootprint::new(1, &[1])), "A touched page 1 after T");
        assert!(!l.held_by(1, &AliasFootprint::new(2, &[0])));
        let mut l = ListAliasTracker::<u64>::new(false);
        l.record_use(1, &1, &a, SRV, Via::Bind);
        assert!(!l.held_by(1, &a));
        l.clear();
    }

    #[test]
    fn layer_reads_are_told_apart_by_site_and_vouch() {
        let a = AliasFootprint::new(4, &[0, 1]);
        let b = AliasFootprint::new(4, &[1, 2]);
        let taken = || {
            let mut owners = OwnerTable::default();
            let mut l = ListAliasTracker::<u64>::new(true);
            l.record_use(1, &1, &a, RTV, Via::Bind);
            l.resolve_prelude(&mut owners);
            let mut l = ListAliasTracker::<u64>::new(true);
            l.record_use(2, &2, &b, RTV, Via::Bind);
            l.resolve_prelude(&mut owners);
            owners
        };
        let owners = taken();
        let found = |l: &ListAliasTracker<u64>| -> Vec<(ConflictKind, Site)> {
            l.read_conflicts(&owners).iter().map(|c| (conflict_kind(c), c.site)).collect()
        };
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use_site(1, &1, &a, SRV, Via::Layer, false, Site::Ambient);
        assert_eq!(found(&l), vec![(ConflictKind::LayerRead, Site::Ambient)]);
        assert!(ConflictKind::LayerRead.hazard());
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(1, &1, &a, SRV, Via::Bind);
        l.record_use_site(1, &1, &a, SRV, Via::Layer, false, Site::MirrorLight);
        assert_eq!(l.reads.len(), 1);
        assert_eq!(found(&l), vec![(ConflictKind::LayerVouched, Site::MirrorLight)]);
        assert!(!ConflictKind::LayerVouched.hazard());
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(1, &1, &a, SRV, Via::Barrier);
        l.record_use_site(1, &1, &a, SRV, Via::Layer, false, Site::HudCopy);
        assert_eq!(found(&l), vec![(ConflictKind::LayerRead, Site::HudCopy)]);
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use_site(1, &1, &a, SRV, Via::Layer, false, Site::Dlss);
        assert_eq!(found(&l), vec![(ConflictKind::LayerStandIn, Site::Dlss)]);
        assert!(!ConflictKind::LayerStandIn.hazard());
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use_site(1, &1, &a, SRV, Via::Bind, false, Site::Ambient);
        assert_eq!(found(&l), vec![(ConflictKind::TitleBound, Site::Unnamed)]);
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(1, &1, &a, RTV, Via::Bind);
        l.record_use(2, &2, &b, RTV, Via::Bind);
        assert!(!l.held_by(1, &a));
        let c = l.record_use_site(1, &1, &a, SRV, Via::Layer, false, Site::Ambient).conflict.expect("found at once");
        assert_eq!((conflict_kind(&c), c.site, c.vouched), (ConflictKind::LayerRead, Site::Ambient, false));
        for i in 0..SITES {
            assert_eq!(Site::from_index(i) as usize, i);
            assert_eq!(Site::from_index(i).name(), SITE_NAMES[i]);
        }
        const { assert!(SITES <= 16, "a bit each in PendingRead::sites") };
    }

    #[test]
    fn prelude_twin_copies_are_judged_ahead_of_the_list() {
        let d = AliasFootprint::new(9, &[0, 1, 2]);
        let y = AliasFootprint::new(9, &[2, 3]);
        let mut owners = OwnerTable::default();
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(1, &1, &d, RTV, Via::Bind);
        l.resolve_prelude(&mut owners);
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(2, &2, &y, RTV, Via::Bind);
        l.resolve_prelude(&mut owners);
        let (activate, conflicts) = owners.prelude_uses(&[PreludeUse { serial: 1, footprint: &d, write: false }]);
        assert_eq!(activate, vec![false]);
        assert_eq!(conflicts.iter().map(|c| (c.writer, conflict_kind(c))).collect::<Vec<_>>(), vec![(2, ConflictKind::TitleCopied)]);
        let (activate, conflicts) = owners.prelude_uses(&[PreludeUse { serial: 1, footprint: &d, write: true }]);
        assert_eq!((activate, conflicts.len()), (vec![true], 0));
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(1, &1, &d, SRV, Via::Bind);
        assert!(l.read_conflicts(&owners).is_empty());
        assert!(l.resolve_prelude(&mut owners).is_empty());
        let (activate, _) = owners.prelude_uses(&[PreludeUse { serial: 1, footprint: &d, write: true }]);
        assert_eq!(activate, vec![false]);
        let mut l = ListAliasTracker::<u64>::new(true);
        l.record_use(2, &2, &y, RTV, Via::Bind);
        assert_eq!(l.resolve_prelude(&mut owners), vec![2]);
    }

    #[test]
    fn activation_and_idle_remap_on_the_adapter() {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob};
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
        use windows::core::s;

        let Some(device) = test_device("activation_and_idle_remap_on_the_adapter") else { return };
        const W: u32 = 256;
        const H: u32 = 256;
        const SHADER: &[u8] = br#"
#define RS "RootFlags(0), RootConstants(num32BitConstants=4, b0)"
cbuffer C : register(b0) { float4 colour; };
[RootSignature(RS)]
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 uv = float2((id << 1) & 2, id & 2);
    return float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
}
[RootSignature(RS)]
float4 ps() : SV_Target { return colour; }
"#;
        unsafe {
            let compile = |entry, target| -> ID3DBlob {
                let mut blob = None;
                D3DCompile(SHADER.as_ptr().cast(), SHADER.len(), s!("alias"), None, None, entry, target, 0, 0, &mut blob, None)
                    .expect("compile");
                blob.expect("blob")
            };
            let (vs, ps) = (compile(s!("vs"), s!("vs_5_1")), compile(s!("ps"), s!("ps_5_1")));
            let vs_bytes = std::slice::from_raw_parts(vs.GetBufferPointer().cast::<u8>(), vs.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, vs_bytes).expect("root");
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
            let pso: ID3D12PipelineState = device.CreateGraphicsPipelineState(&pso_desc).expect("pso");

            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .expect("queue");
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("allocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).expect("list");
            list.Close().expect("close");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            let event = CreateEventW(None, false, false, None).expect("event");
            let mut fence_val = 0u64;
            let mut run = |f: &dyn Fn(&ID3D12GraphicsCommandList)| {
                alloc.Reset().expect("alloc reset");
                list.Reset(&alloc, None).expect("list reset");
                f(&list);
                list.Close().expect("list close");
                queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&list).expect("cast"))]);
                fence_val += 1;
                queue.Signal(&fence, fence_val).expect("signal");
                if fence.GetCompletedValue() < fence_val {
                    fence.SetEventOnCompletion(fence_val, event).expect("event");
                    WaitForSingleObject(event, INFINITE);
                }
            };

            let mut heap: Option<ID3D12Heap> = None;
            device
                .CreateHeap(
                    &D3D12_HEAP_DESC {
                        SizeInBytes: 8 * TILE_BYTES,
                        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        ..Default::default()
                    },
                    &mut heap,
                )
                .expect("heap");
            let heap = heap.expect("heap");
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(W),
                Height: H,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let map = |r: &ID3D12Resource, first_tile: u32| {
                let coord = D3D12_TILED_RESOURCE_COORDINATE::default();
                let region = D3D12_TILE_REGION_SIZE { NumTiles: 4, ..Default::default() };
                let flag = D3D12_TILE_RANGE_FLAG_NONE;
                let count = 4u32;
                queue.UpdateTileMappings(
                    r,
                    1,
                    Some(&raw const coord),
                    Some(&raw const region),
                    &heap,
                    1,
                    Some(&raw const flag),
                    Some(&raw const first_tile),
                    Some(&raw const count),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
            };
            let reserved = || -> ID3D12Resource {
                let mut r: Option<ID3D12Resource> = None;
                device
                    .CreateReservedResource(&desc, D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut r)
                    .expect("reserved");
                r.expect("reserved")
            };
            let (a, b) = (reserved(), reserved());
            let mut total = 0u32;
            device.GetResourceTiling(&a, Some(&mut total), None, None, None, 0, std::ptr::null_mut());
            assert_eq!(total, 4, "a 256x256 RGBA8 texture is 4 tiles");
            map(&a, 0);
            map(&b, 0);
            let rtv_heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 2,
                    ..Default::default()
                })
                .expect("rtv heap");
            let inc = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            let rtv_a = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            let rtv_b = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv_a.ptr + inc };
            device.CreateRenderTargetView(&a, None, rtv_a);
            device.CreateRenderTargetView(&b, None, rtv_b);
            let mut rb: Option<ID3D12Resource> = None;
            let pitch = W * 4;
            let slot_bytes = u64::from(pitch * H);
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: slot_bytes * 2,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut rb,
                )
                .expect("readback");
            let rb = rb.expect("readback");
            let draw = |cmd: &ID3D12GraphicsCommandList, rtv: D3D12_CPU_DESCRIPTOR_HANDLE, colour: [f32; 4]| {
                cmd.SetPipelineState(&pso);
                cmd.SetGraphicsRootSignature(&root);
                cmd.SetGraphicsRoot32BitConstants(0, 4, colour.as_ptr().cast(), 0);
                cmd.OMSetRenderTargets(1, Some(&raw const rtv), false, None);
                cmd.RSSetViewports(&[D3D12_VIEWPORT { Width: W as f32, Height: H as f32, MaxDepth: 1.0, ..Default::default() }]);
                cmd.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: 0, top: 0, right: W as i32, bottom: H as i32 }]);
                cmd.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                cmd.DrawInstanced(3, 1, 0, 0);
            };
            let trans = |r: &ID3D12Resource, before: u32, after: u32| {
                crate::host::transition(r, D3D12_RESOURCE_STATES(before as i32), D3D12_RESOURCE_STATES(after as i32))
            };
            let copy_out = |cmd: &ID3D12GraphicsCommandList, src: &ID3D12Resource, slot: u64| {
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(rb.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: slot * slot_bytes,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                                Width: W,
                                Height: H,
                                Depth: 1,
                                RowPitch: pitch,
                            },
                        },
                    },
                };
                let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(src.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                cmd.CopyTextureRegion(&dst, 0, 0, 0, &src_loc, None);
                let _ = std::mem::ManuallyDrop::into_inner(dst.pResource);
                let _ = std::mem::ManuallyDrop::into_inner(src_loc.pResource);
            };
            let all_pixels = |slot: u64, want: [u8; 4], label: &str| {
                let mut ptr = std::ptr::null_mut();
                rb.Map(0, None, Some(&mut ptr)).expect("map");
                let bytes = std::slice::from_raw_parts(ptr.cast::<u8>().add((slot * slot_bytes) as usize), slot_bytes as usize);
                let bad = |px: &&[u8]| px.iter().zip(want).any(|(g, w)| g.abs_diff(w) > 1);
                let wrong = bytes.chunks_exact(4).filter(bad).count();
                let first = bytes.chunks_exact(4).find(bad).map(<[u8]>::to_vec);
                rb.Unmap(0, None);
                assert_eq!(wrong, 0, "{label}: {wrong} of {} pixels wrong, first {first:?}", W * H);
            };
            const RT: u32 = 0x4;
            const COPY_SRC: u32 = 0x800;
            let rt_flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 as u32;

            run(&|cmd| {
                cmd.DiscardResource(&a, None);
                draw(cmd, rtv_a, [1.0, 0.0, 0.0, 1.0]);
                cmd.ResourceBarrier(&[trans(&a, RT, COPY_SRC)]);
                copy_out(cmd, &a, 0);
            });
            all_pixels(0, [255, 0, 0, 255], "A");

            run(&|cmd| {
                cmd.ResourceBarrier(&[trans(&b, RT, COPY_SRC)]);
                record_activation(cmd, &b, rt_flags, COPY_SRC, false, false);
                cmd.ResourceBarrier(&[trans(&b, COPY_SRC, RT)]);
                draw(cmd, rtv_b, [0.0, 1.0, 0.0, 1.0]);
                cmd.ResourceBarrier(&[trans(&b, RT, COPY_SRC)]);
                copy_out(cmd, &b, 1);
            });
            all_pixels(1, [0, 255, 0, 255], "B after activation");

            run(&|cmd| {
                cmd.ResourceBarrier(&[trans(&a, COPY_SRC, RT)]);
                record_activation(cmd, &a, rt_flags, RT, false, false);
                draw(cmd, rtv_a, [0.0, 0.0, 1.0, 1.0]);
                cmd.ResourceBarrier(&[trans(&a, RT, COPY_SRC)]);
                copy_out(cmd, &a, 0);
            });
            all_pixels(0, [0, 0, 255, 255], "A activated again");

            map(&b, 4);
            run(&|cmd| {
                record_activation(cmd, &b, rt_flags, COPY_SRC, false, false);
                record_activation(cmd, &a, rt_flags, COPY_SRC, false, false);
                cmd.ResourceBarrier(&[trans(&a, COPY_SRC, RT), trans(&b, COPY_SRC, RT)]);
                draw(cmd, rtv_a, [1.0, 1.0, 0.0, 1.0]);
                draw(cmd, rtv_b, [0.0, 1.0, 1.0, 1.0]);
                cmd.ResourceBarrier(&[trans(&a, RT, COPY_SRC), trans(&b, RT, COPY_SRC)]);
                copy_out(cmd, &a, 0);
                copy_out(cmd, &b, 1);
            });
            all_pixels(0, [255, 255, 0, 255], "A beside B after B's remap");
            all_pixels(1, [0, 255, 255, 255], "B on its own tiles after the remap");
            run(&|cmd| {
                cmd.ResourceBarrier(&[trans(&a, COPY_SRC, RT)]);
                draw(cmd, rtv_a, [1.0, 0.0, 1.0, 1.0]);
                copy_out(cmd, &b, 1);
            });
            all_pixels(1, [0, 255, 255, 255], "B untouched by A after the remap");
            let _ = CloseHandle(event);
        }
    }

    #[test]
    fn twin_copy_into_an_activated_depth_texture_on_the_adapter() {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

        let Some(device) = test_device("twin_copy_into_an_activated_depth_texture_on_the_adapter") else { return };
        const W: u32 = 128;
        const H: u32 = 128;
        const HEAP_TILES: u32 = 8;
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .expect("queue");
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("allocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).expect("list");
            list.Close().expect("close");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            let event = CreateEventW(None, false, false, None).expect("event");
            let mut fence_val = 0u64;
            let mut run = |f: &dyn Fn(&ID3D12GraphicsCommandList)| {
                alloc.Reset().expect("alloc reset");
                list.Reset(&alloc, None).expect("list reset");
                f(&list);
                list.Close().expect("list close");
                queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&list).expect("cast"))]);
                fence_val += 1;
                queue.Signal(&fence, fence_val).expect("signal");
                if fence.GetCompletedValue() < fence_val {
                    fence.SetEventOnCompletion(fence_val, event).expect("event");
                    WaitForSingleObject(event, INFINITE);
                }
            };
            let mut heap: Option<ID3D12Heap> = None;
            device
                .CreateHeap(
                    &D3D12_HEAP_DESC {
                        SizeInBytes: u64::from(HEAP_TILES) * TILE_BYTES,
                        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        ..Default::default()
                    },
                    &mut heap,
                )
                .expect("heap");
            let heap = heap.expect("heap");
            let texture_desc = |format, flags| D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(W),
                Height: H,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE,
                Flags: flags,
                ..Default::default()
            };
            let reserved = |desc: &D3D12_RESOURCE_DESC, state| -> (ID3D12Resource, u32) {
                let mut r: Option<ID3D12Resource> = None;
                device.CreateReservedResource(desc, state, None, &mut r).expect("reserved");
                let r = r.expect("reserved");
                let mut total = 0u32;
                device.GetResourceTiling(&r, Some(&mut total), None, None, None, 0, std::ptr::null_mut());
                assert!((1..=HEAP_TILES).contains(&total), "{total} tiles");
                let coord = D3D12_TILED_RESOURCE_COORDINATE::default();
                let region = D3D12_TILE_REGION_SIZE { NumTiles: total, ..Default::default() };
                let flag = D3D12_TILE_RANGE_FLAG_NONE;
                let start = 0u32;
                queue.UpdateTileMappings(
                    &r,
                    1,
                    Some(&raw const coord),
                    Some(&raw const region),
                    &heap,
                    1,
                    Some(&raw const flag),
                    Some(&raw const start),
                    Some(&raw const total),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
                (r, total)
            };
            let depth_desc = texture_desc(DXGI_FORMAT_R32_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
            let (depth, depth_tiles) = reserved(&depth_desc, D3D12_RESOURCE_STATE_COPY_DEST);
            let (target, target_tiles) = reserved(
                &texture_desc(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET),
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            );
            eprintln!("depth texture {depth_tiles} tiles, target {target_tiles} tiles, from tile 0 both");
            let mut twin: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                        ..texture_desc(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut twin,
                )
                .expect("twin");
            let twin = twin.expect("twin");
            let buffer = |kind, bytes: u64, state| -> ID3D12Resource {
                let mut r: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: bytes,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            ..Default::default()
                        },
                        state,
                        None,
                        &mut r,
                    )
                    .expect("buffer");
                r.expect("buffer")
            };
            let pitch = W * 4;
            let slot_bytes = u64::from(pitch * H);
            let pattern: Vec<u32> = (0..W * H).map(|i| (i as f32 / (W * H) as f32).to_bits()).collect();
            let upload = buffer(D3D12_HEAP_TYPE_UPLOAD, slot_bytes, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut ptr = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut ptr)).expect("map upload");
            std::ptr::copy_nonoverlapping(pattern.as_ptr().cast::<u8>(), ptr.cast::<u8>(), slot_bytes as usize);
            upload.Unmap(0, None);
            let rb = buffer(D3D12_HEAP_TYPE_READBACK, slot_bytes * 2, D3D12_RESOURCE_STATE_COPY_DEST);
            let rtv_heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .expect("rtv heap");
            let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateRenderTargetView(&target, None, rtv);
            let trans = |r: &ID3D12Resource, before: u32, after: u32| {
                crate::host::transition(r, D3D12_RESOURCE_STATES(before as i32), D3D12_RESOURCE_STATES(after as i32))
            };
            let location = |r: &ID3D12Resource, footprint: Option<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>| match footprint {
                Some(f) => D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(r.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: f },
                },
                None => D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(r.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                },
            };
            let copy = |cmd: &ID3D12GraphicsCommandList, dst: D3D12_TEXTURE_COPY_LOCATION, src: D3D12_TEXTURE_COPY_LOCATION| {
                cmd.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                let _ = std::mem::ManuallyDrop::into_inner(dst.pResource);
                let _ = std::mem::ManuallyDrop::into_inner(src.pResource);
            };
            let footprint = |r: &ID3D12Resource, offset: u64| {
                let desc = r.GetDesc();
                let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                device.GetCopyableFootprints(&desc, 0, 1, offset, Some(&mut f), None, None, None);
                f
            };
            let read = |slot: u64, f: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| -> Vec<u32> {
                let mut ptr = std::ptr::null_mut();
                rb.Map(0, None, Some(&mut ptr)).expect("map readback");
                let base = ptr.cast::<u8>().add((slot * slot_bytes) as usize);
                let mut out = Vec::with_capacity((W * H) as usize);
                for row in 0..H as usize {
                    let at = base.add(row * f.Footprint.RowPitch as usize).cast::<u32>();
                    out.extend_from_slice(std::slice::from_raw_parts(at, W as usize));
                }
                rb.Unmap(0, None);
                out
            };
            const RT: u32 = 0x4;
            const COPY_DEST: u32 = 0x400;
            const COPY_SRC: u32 = 0x800;
            let rt_flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 as u32;
            let ds_flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 as u32;
            let target_fp = footprint(&target, 0);
            let depth_fp = footprint(&depth, slot_bytes);
            eprintln!("depth texture's copy footprint: format {} pitch {}", depth_fp.Footprint.Format.0, depth_fp.Footprint.RowPitch);
            assert!(depth_fp.Footprint.RowPitch as u64 * u64::from(H) <= slot_bytes);
            run(&|cmd| {
                let twin_fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32_FLOAT, Width: W, Height: H, Depth: 1, RowPitch: pitch },
                };
                copy(cmd, location(&twin, None), location(&upload, Some(twin_fp)));
                cmd.ResourceBarrier(&[trans(&twin, COPY_DEST, COPY_SRC)]);
            });
            let clear_target = |cmd: &ID3D12GraphicsCommandList, colour: [f32; 4]| {
                record_activation(cmd, &target, rt_flags, RT, false, true);
                cmd.ClearRenderTargetView(rtv, &colour, None);
                cmd.ResourceBarrier(&[trans(&target, RT, COPY_SRC)]);
                copy(cmd, location(&rb, Some(target_fp)), location(&target, None));
                cmd.ResourceBarrier(&[trans(&target, COPY_SRC, RT)]);
            };
            let twin_into_depth = |cmd: &ID3D12GraphicsCommandList| {
                record_activation(cmd, &depth, ds_flags, COPY_DEST, false, false);
                cmd.CopyResource(&depth, &twin);
                cmd.ResourceBarrier(&[trans(&depth, COPY_DEST, COPY_SRC)]);
                copy(cmd, location(&rb, Some(depth_fp)), location(&depth, None));
                cmd.ResourceBarrier(&[trans(&depth, COPY_SRC, COPY_DEST)]);
            };
            let target_is = |want: [u8; 4], label: &str| {
                let got = read(0, &target_fp);
                let want = u32::from_le_bytes(want);
                let wrong = got.iter().filter(|&&p| p != want).count();
                assert_eq!(wrong, 0, "{label}: {wrong} of {} texels wrong, first {:?}", W * H, got.iter().find(|&&p| p != want));
            };
            let depth_is_twin = |label: &str| {
                let got = read(1, &depth_fp);
                let wrong = got.iter().zip(&pattern).filter(|(g, w)| g != w).count();
                let first = got.iter().zip(&pattern).position(|(g, w)| g != w);
                assert_eq!(wrong, 0, "{label}: {wrong} of {} texels differ from the twin, first at {first:?}", W * H);
            };
            run(&|cmd| clear_target(cmd, [1.0, 0.0, 0.0, 1.0]));
            target_is([255, 0, 0, 255], "the target, cleared red");
            run(&twin_into_depth);
            depth_is_twin("the depth texture after the twin copy over the target's tiles");
            run(&|cmd| clear_target(cmd, [0.0, 1.0, 0.0, 1.0]));
            target_is([0, 255, 0, 255], "the target again, cleared green over the depth texture's tiles");
            run(&|cmd| {
                clear_target(cmd, [0.0, 0.0, 1.0, 1.0]);
                twin_into_depth(cmd);
            });
            target_is([0, 0, 255, 255], "the target in the list before the depth texture took its tiles");
            depth_is_twin("the depth texture after the target in the same list");
            let _ = CloseHandle(event);
        }
    }
}
