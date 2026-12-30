use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::View;

const BUFFER: u32 = 1;
const BOUND: u64 = 256 << 20;
const ARENA: u64 = 32 << 20;
const OWN_UPLOAD: u64 = 8 << 20;

fn bound_bytes() -> u64 {
    if crate::perf_flags::heap_hold() { 128 << 20 } else { BOUND }
}
fn arena_bytes() -> u64 {
    if crate::perf_flags::heap_hold() { 16 << 20 } else { ARENA }
}
const PLACEMENT: u64 = 512;
const SHADER_READ: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0);

fn address(desc: &[u32; 16]) -> u64 {
    u64::from(desc[10]) | u64::from(desc[11]) << 32
}

pub(crate) fn takes(view: &View) -> bool {
    matches!(view, View::Placed(false, r, d) if r[0] != BUFFER
        && (crate::mips::is_handle(address(d)) || crate::resource::object_at(address(d)).is_none()))
}

pub(crate) struct Shape {
    layout: leila_formats::texture::Layout,
    base: u32,
    held: u32,
    levels: u32,
    size: usize,
    runs: Vec<(u64, u64)>,
    len: u64,
    desc: [u32; 14],
    footprints: OnceLock<Option<Footprints>>,
}

struct Footprints {
    parts: Vec<crate::texture::Part>,
    subresources: Vec<u32>,
    total: u64,
}

impl Shape {
    pub(crate) fn layout(&self) -> &leila_formats::texture::Layout {
        &self.layout
    }

    pub(crate) fn levels(&self) -> (u32, u32) {
        (self.base, self.held)
    }

    fn footprints(&self, host: &D3D12_RESOURCE_DESC) -> Option<&Footprints> {
        self.footprints.get_or_init(|| footprints(host, self.held - self.base, self.base)).as_ref()
    }

    fn meets(&self, start: u64, from: u64, to: u64) -> bool {
        if self.runs.len() > 1 {
            self.runs.iter().any(|&(at, len)| start + at < to && start + at + len > from)
        } else {
            start < to && start + self.len.max(1) > from
        }
    }

    fn span(&self) -> u64 {
        if self.runs.len() > 1 {
            self.runs.iter().map(|&(at, len)| at.saturating_add(len)).max().unwrap_or(0)
        } else {
            self.len.max(1)
        }
    }
}

fn footprints(d: &D3D12_RESOURCE_DESC, first: u32, base: u32) -> Option<Footprints> {
    let host = crate::host::host()?;
    let mips = u32::from(d.MipLevels).max(1);
    let three_d = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let slices = if three_d { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    let subresources = mips * slices;
    let ranges: Vec<(u32, u32)> = if first == 0 || slices == 1 {
        let first = first.min(subresources - 1);
        vec![(first, subresources - first)]
    } else {
        let first = first.min(mips - 1);
        (0..slices).map(|s| (s * mips + first, mips - first)).collect()
    };
    let mut parts = Vec::with_capacity(subresources as usize);
    let mut subs = Vec::with_capacity(subresources as usize);
    let mut total = 0u64;
    for (start, count) in ranges {
        total = total.next_multiple_of(PLACEMENT);
        let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
        let mut rows = vec![0u32; count as usize];
        let mut bytes = 0;
        unsafe {
            host.device.GetCopyableFootprints(
                d,
                start,
                count,
                0,
                Some(footprints.as_mut_ptr()),
                Some(rows.as_mut_ptr()),
                None,
                Some(&mut bytes),
            );
        }
        for (i, (mut footprint, rows)) in footprints.into_iter().zip(rows).enumerate() {
            footprint.Offset += total;
            let sub = start + i as u32;
            let (mip, slice) = if three_d { (sub, 0) } else { (sub % mips, sub / mips) };
            parts.push(crate::texture::Part { mip: base + mip, slice, footprint, rows });
            subs.push(sub);
        }
        total += bytes;
    }
    Some(Footprints { parts, subresources: subs, total })
}

fn runs(layout: &leila_formats::texture::Layout, first: u32) -> Option<Vec<(u64, u64)>> {
    let d = &layout.desc;
    if first == 0 || first >= d.mips {
        return Some(vec![(0, layout.size)]);
    }
    if layout.slices == 1 {
        return Some(vec![(0, layout.bytes_from(first))]);
    }
    if layout.thick || d.dimension == leila_formats::texture::Dimension::Tex3d || d.samples != 1 {
        return None;
    }
    let end = layout.mips[first as usize..]
        .iter()
        .map(|m| match m.tail {
            Some(_) => layout.alignment,
            None => m.offset + u64::from(m.pitch) * u64::from(m.rows) * u64::from(d.element_bytes),
        })
        .max()
        .unwrap_or(layout.slice_size)
        .min(layout.slice_size);
    Some((0..u64::from(layout.slices)).map(|s| (s * layout.slice_size, end)).collect())
}

pub(crate) fn placed_in(base: u64, len: u64) -> (u64, u64, u64) {
    fn pages((start, end): (u64, u64)) -> u64 {
        (end & !0xFFF).saturating_sub((start + 0xFFF) & !0xFFF)
    }
    with_registry(|r| {
        let (mut textures, mut bytes, mut whole) = (0u64, 0u64, 0u64);
        let mut run: Option<(u64, u64)> = None;
        for (&at, e) in r.entries.range(base..base.saturating_add(len)) {
            let end = at + e.shape.size as u64;
            textures += 1;
            bytes += e.shape.size as u64;
            run = match run {
                Some((start, reached)) if at <= reached => Some((start, reached.max(end))),
                Some(closed) => {
                    whole += pages(closed);
                    Some((at, end))
                }
                None => Some((at, end)),
            };
        }
        whole += run.map_or(0, pages);
        (textures, bytes, whole)
    })
}

pub(crate) fn handle_shape(key: &[u32; 14], first: u32) -> Option<Arc<Shape>> {
    shape(key, first, true)
}

fn union(mut all: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    all.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(all.len());
    for (at, len) in all {
        match out.last_mut() {
            Some((a, l)) if *a + *l >= at => *l = (*l).max(at + len - *a),
            _ => out.push((at, len)),
        }
    }
    out
}

fn hash_runs(bytes: &[u8], runs: &[(u64, u64)]) -> blake3::Hash {
    if let [(0, len)] = runs {
        return blake3::hash(&bytes[..*len as usize]);
    }
    let mut h = blake3::Hasher::new();
    for &(at, len) in runs {
        h.update(&bytes[at as usize..(at + len) as usize]);
    }
    h.finalize()
}

fn unaligned_blocks() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let Some(host) = crate::host::host() else { return false };
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS8::default();
        let asked = unsafe {
            host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS8, (&raw mut o).cast(), size_of_val(&o) as u32)
        };
        let on = asked.is_ok() && o.UnalignedBlockTexturesSupported.as_bool();
        tracing::debug!(
            unaligned_blocks = on,
            "texture events: block-compressed host textures that start at a level smaller than the block{}",
            if on { " are made with that level on top" } else { " keep the title's top level" }
        );
        on
    })
}

fn base_mip_aligned_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_TEX_BASE_MIP_ALIGNED"))
}

static SHAPES: Mutex<BTreeMap<([u32; 14], u32, bool, bool, bool), Option<Arc<Shape>>>> =
    Mutex::new(BTreeMap::new());

fn shape(key: &[u32; 14], first: u32, handle: bool) -> Option<Arc<Shape>> {
    shape_with(key, first, handle, unaligned_blocks(), base_mip_aligned_enabled())
}

fn shape_with(
    key: &[u32; 14],
    first: u32,
    handle: bool,
    unaligned_ok: bool,
    aligned_base: bool,
) -> Option<Arc<Shape>> {
    let entry = (*key, first, handle, unaligned_ok, aligned_base);
    if let Some(s) = SHAPES.lock().unwrap_or_else(|e| e.into_inner()).get(&entry).cloned() {
        return s;
    }
    let made = make_shape(key, first, handle, unaligned_ok, aligned_base).map(Arc::new);
    SHAPES.lock().unwrap_or_else(|e| e.into_inner()).entry(entry).or_insert(made).clone()
}

fn choose_base_mip(held: u32, block: u32, unaligned_ok: bool, w: u32, h: u32) -> u32 {
    if held == 0 || block <= 1 || unaligned_ok {
        return held;
    }
    (0..=held)
        .rev()
        .find(|&m| {
            let mw = w.checked_shr(m).unwrap_or(0).max(1);
            let mh = h.checked_shr(m).unwrap_or(0).max(1);
            mw.is_multiple_of(block) && mh.is_multiple_of(block)
        })
        .unwrap_or(0)
}

fn make_shape(
    key: &[u32; 14],
    first: u32,
    handle: bool,
    unaligned_ok: bool,
    aligned_base: bool,
) -> Option<Shape> {
    let layout = crate::resource::placed_layout(key)?;
    let mips = layout.desc.mips;
    if layout.desc.swizzle.xor() || mips == 0 {
        return None;
    }
    let shown = first > 0 && first < mips;
    let held = if shown && (layout.bytes_from(first) < layout.size || handle) { first } else { 0 };
    let block = layout.desc.block.max(1);
    let base = if aligned_base {
        choose_base_mip(held, block, unaligned_ok, layout.desc.width, layout.desc.height)
    } else {
        let top = |n: u32| (n >> held).max(1);
        let unaligned =
            block > 1 && (top(layout.desc.width) % block != 0 || top(layout.desc.height) % block != 0);
        if held > 0 && unaligned && !unaligned_ok { 0 } else { held }
    };
    let size = layout.bytes_from(held);
    let (size, runs) = (size as usize, vec![(0, size)]);
    let len = crate::resource::placed_bytes_from(key, first).unwrap_or(size as u64);
    Some(Shape {
        base,
        held,
        levels: mips - base,
        size,
        runs,
        len,
        desc: crate::resource::placed_desc_from(key, base, mips),
        footprints: OnceLock::new(),
        layout,
    })
}

const NEW: usize = 0;
const LEVELS: usize = 1;
const OTHER: usize = 2;
const AGAIN: usize = 3;
const MIP_HANDLE: usize = 3;

pub(crate) struct Hosted {
    desc: D3D12_RESOURCE_DESC,
    title: [u32; 14],
    made: OnceLock<Option<(ID3D12Resource, u64)>>,
    heap: std::sync::atomic::AtomicUsize,
    kind: usize,
    ready: AtomicBool,
    sent: AtomicU64,
    queued: std::sync::atomic::AtomicU32,
    left: AtomicBool,
    entries: std::sync::atomic::AtomicU32,
    early: Early<(ID3D12Resource, u64)>,
    early_state: EarlyTrack,
    rest: D3D12_RESOURCE_STATES,
    #[cfg(feature = "diagnostics")]
    present: std::sync::atomic::AtomicU32,
}
unsafe impl Send for Hosted {}
unsafe impl Sync for Hosted {}

static ALIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static ALIVE_BY: [[AtomicU64; 2]; SIZES.len() + 1] = [const { [AtomicU64::new(0), AtomicU64::new(0)] }; SIZES.len() + 1];
const SIZES: [u64; 7] = [16 << 10, 32 << 10, 64 << 10, 128 << 10, 256 << 10, 1 << 20, 4 << 20];

fn size_class(bytes: u64) -> usize {
    SIZES.iter().position(|&most| bytes <= most).unwrap_or(SIZES.len())
}
static MADE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static RETIRED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static MADE_BY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static NOT_MADE: AtomicU64 = AtomicU64::new(0);

pub(crate) struct Early<T>(Mutex<EarlyState<T>>);

enum EarlyState<T> {
    Open,
    Made(T),
    Closed,
}

impl<T> Early<T> {
    pub(crate) fn new() -> Self {
        Early(Mutex::new(EarlyState::Open))
    }

    pub(crate) fn make(&self, make: impl FnOnce() -> Option<T>) -> MadeEarly {
        let mut state = lock(&self.0);
        if !matches!(*state, EarlyState::Open) {
            return MadeEarly::Already;
        }
        match make() {
            Some(made) => {
                *state = EarlyState::Made(made);
                MadeEarly::Made
            }
            None => MadeEarly::NotMade,
        }
    }

    pub(crate) fn close(&self) -> Option<T> {
        self.close_timed().0
    }

    pub(crate) fn close_timed(&self) -> (Option<T>, Option<std::time::Duration>) {
        let (mut state, waited) = match self.0.try_lock() {
            Ok(state) => (state, None),
            Err(std::sync::TryLockError::Poisoned(e)) => (e.into_inner(), None),
            Err(std::sync::TryLockError::WouldBlock) => {
                let _zone = leila_tracy::zone!("texture events: a drain waits for one made early");
                let started = std::time::Instant::now();
                let state = lock(&self.0);
                (state, Some(started.elapsed()))
            }
        };
        let made = match std::mem::replace(&mut *state, EarlyState::Closed) {
            EarlyState::Made(made) => Some(made),
            _ => None,
        };
        (made, waited)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum MadeEarly {
    Made,
    NotMade,
    Already,
}

#[derive(Default)]
pub(crate) struct Undrained {
    now: AtomicU64,
    most: AtomicU64,
    bytes: AtomicU64,
    bytes_most: AtomicU64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct UndrainedNow {
    pub(crate) count: u64,
    pub(crate) count_most: u64,
    pub(crate) bytes: u64,
    pub(crate) bytes_most: u64,
}

impl Undrained {
    pub(crate) const fn new() -> Self {
        Undrained {
            now: AtomicU64::new(0),
            most: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            bytes_most: AtomicU64::new(0),
        }
    }

    pub(crate) fn get(&self) -> UndrainedNow {
        UndrainedNow {
            count: self.now.load(Relaxed),
            count_most: self.most.load(Relaxed),
            bytes: self.bytes.load(Relaxed),
            bytes_most: self.bytes_most.load(Relaxed),
        }
    }

    pub(crate) fn has_room(&self, bytes: u64, most: u64, bytes_most: u64) -> bool {
        let now = self.get();
        now.count < most && now.bytes.saturating_add(bytes) <= bytes_most
    }

    fn add(&self, bytes: u64) {
        let now = self.now.fetch_add(1, Relaxed) + 1;
        self.most.fetch_max(now, Relaxed);
        let bytes = self.bytes.fetch_add(bytes, Relaxed) + bytes;
        self.bytes_most.fetch_max(bytes, Relaxed);
    }

    fn take(&self, bytes: u64) {
        self.now.fetch_sub(1, Relaxed);
        self.bytes.fetch_sub(bytes, Relaxed);
    }
}

static UNDRAINED: Undrained = Undrained::new();

pub(crate) fn early_undrained() -> UndrainedNow {
    UNDRAINED.get()
}

pub(crate) fn early_has_room(bytes: u64, most: u64, bytes_most: u64) -> bool {
    UNDRAINED.has_room(bytes, most, bytes_most)
}

static EARLY_WAITS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn early_waited(waited: std::time::Duration) {
    let ns = u64::try_from(waited.as_nanos()).unwrap_or(u64::MAX);
    EARLY_WAITS[0].fetch_add(1, Relaxed);
    EARLY_WAITS[1].fetch_add(ns, Relaxed);
    EARLY_WAITS[2].fetch_max(ns, Relaxed);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn early_waits() -> [u64; 3] {
    EARLY_WAITS.each_ref().map(|n| n.swap(0, Relaxed))
}

#[derive(Default)]
pub(crate) struct EarlyTrack(std::sync::atomic::AtomicU8, AtomicU64);

const EARLY_GIVEN: u8 = 1;
const EARLY_UNDRAINED: u8 = 2;
const EARLY_DONE: u8 = 3;

impl EarlyTrack {
    pub(crate) fn give(&self) -> bool {
        self.0.compare_exchange(0, EARLY_GIVEN, Relaxed, Relaxed).is_ok()
    }

    pub(crate) fn not_given(&self) {
        let _ = self.0.compare_exchange(EARLY_GIVEN, 0, Relaxed, Relaxed);
    }

    pub(crate) fn made(&self, undrained: &Undrained, bytes: u64) {
        self.1.store(bytes, Relaxed);
        if self.0.compare_exchange(EARLY_GIVEN, EARLY_UNDRAINED, std::sync::atomic::Ordering::Release, Relaxed).is_ok()
        {
            undrained.add(bytes);
        }
    }

    pub(crate) fn dealt_with(&self) {
        let _ = self.0.compare_exchange(EARLY_GIVEN, EARLY_DONE, Relaxed, Relaxed);
    }

    pub(crate) fn drained(&self, undrained: &Undrained) {
        if self.0.compare_exchange(EARLY_UNDRAINED, EARLY_DONE, std::sync::atomic::Ordering::Acquire, Relaxed).is_ok() {
            undrained.take(self.1.load(Relaxed));
        }
    }
}

pub(crate) fn make_early_counted<T>(
    early: &Early<T>,
    track: &EarlyTrack,
    undrained: &Undrained,
    make: impl FnOnce() -> Option<T>,
    bytes: impl FnOnce(&T) -> u64,
) -> MadeEarly {
    early.make(|| {
        let made = make()?;
        track.made(undrained, bytes(&made));
        Some(made)
    })
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
static MADE_UNLIKE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
pub(crate) enum Maker {
    Thread = 0,
    Drain = 1,
    Slot = 2,
}

impl Hosted {
    fn make(shape: &Shape, kind: usize) -> Option<Hosted> {
        crate::host::host()?;
        let desc = crate::resource::placed_host_desc(&shape.desc)?;
        Some(Hosted {
            desc,
            title: shape.desc,
            made: OnceLock::new(),
            heap: Default::default(),
            kind,
            ready: AtomicBool::new(false),
            sent: AtomicU64::new(0),
            queued: Default::default(),
            left: AtomicBool::new(false),
            entries: Default::default(),
            early: Early::new(),
            early_state: Default::default(),
            rest: rest_read(),
            #[cfg(feature = "diagnostics")]
            present: std::sync::atomic::AtomicU32::new(crate::texlevels::NEVER_READ),
        })
    }

    pub(crate) fn for_handle(shape: &Shape) -> Option<Arc<Hosted>> {
        Hosted::make(shape, MIP_HANDLE).map(Arc::new)
    }

    pub(crate) fn for_loaded(shape: &Shape) -> Option<Arc<Hosted>> {
        let mut hosted = Hosted::make(shape, MIP_HANDLE)?;
        if !crate::queues::async_compute() {
            hosted.rest = D3D12_RESOURCE_STATES(SHADER_READ.0 | D3D12_RESOURCE_STATE_COPY_SOURCE.0);
        }
        Some(Arc::new(hosted))
    }

    pub(crate) fn rest(&self) -> D3D12_RESOURCE_STATES {
        self.rest
    }

    pub(crate) fn desc(&self) -> &D3D12_RESOURCE_DESC {
        &self.desc
    }

    pub(crate) fn drained(&self) {
        self.ready.store(true, Relaxed);
        self.early_drained();
    }

    #[cfg(feature = "diagnostics")]
    fn read_for_copy(&self, address: u64, shape: &Shape, missing: u64) {
        let present = if missing == 0 { shape.held } else { complete_from(address, shape) };
        self.present.store(present, Relaxed);
    }

    pub(crate) fn texture(&self, by: Maker) -> Option<&ID3D12Resource> {
        self.made
            .get_or_init(|| {
                let (early, waited) = self.early.close_timed();
                if let Some(waited) = waited {
                    early_waited(waited);
                }
                if let Some(made) = early {
                    return Some(made);
                }
                let made = self.make_texture(by);
                if made.is_none() {
                    NOT_MADE.fetch_add(1, Relaxed);
                }
                made
            })
            .as_ref()
            .map(|(texture, _)| texture)
    }

    pub(crate) fn make_early(&self) -> MadeEarly {
        if self.made.get().is_some() {
            return MadeEarly::Already;
        }
        let make = || self.make_texture(Maker::Thread);
        let made = make_early_counted(&self.early, &self.early_state, &UNDRAINED, make, |(_, bytes)| *bytes);
        if made == MadeEarly::Made {
            let _ = self.texture(Maker::Thread);
        }
        made
    }

    pub(crate) fn bytes_estimate(&self) -> Option<u64> {
        let host = crate::host::host()?;
        let info = unsafe { host.device.GetResourceAllocationInfo(0, &[self.desc]) };
        (info.SizeInBytes != u64::MAX).then_some(info.SizeInBytes)
    }

    pub(crate) fn give_early(&self) -> bool {
        self.early_state.give()
    }

    pub(crate) fn not_given_early(&self) {
        self.early_state.not_given();
    }

    pub(crate) fn early_dealt_with(&self) {
        self.early_state.dealt_with();
    }

    fn early_drained(&self) {
        self.early_state.drained(&UNDRAINED);
    }

    fn make_texture(&self, by: Maker) -> Option<(ID3D12Resource, u64)> {
        let _zone = leila_tracy::zone!("texture events: a host texture for the placement");
        let host = crate::host::host()?;
        let texture = crate::resource::placed_host_texture(&self.title)?;
        let (made, bytes) = unsafe {
            let made = texture.GetDesc();
            (made, host.device.GetResourceAllocationInfo(0, &[made]).SizeInBytes)
        };
        let d = &self.desc;
        let unlike = (made.Dimension, made.Width, made.Height, made.DepthOrArraySize, made.MipLevels)
            != (d.Dimension, d.Width, d.Height, d.DepthOrArraySize, d.MipLevels)
            || (made.Format, made.SampleDesc.Count) != (d.Format, d.SampleDesc.Count);
        if unlike && MADE_UNLIKE.fetch_add(1, Relaxed) == 0 {
            tracing::error!(
                ?made,
                described = ?d,
                "texture events: a host texture was made with another description than the one its levels' \
                 footprints were worked out from (said once; counted)"
            );
        }
        self.heap.store(crate::texheap::heap_of(&texture), Relaxed);
        ALIVE[0].fetch_add(1, Relaxed);
        ALIVE[1].fetch_add(bytes, Relaxed);
        let sized = &ALIVE_BY[size_class(bytes)];
        sized[0].fetch_add(1, Relaxed);
        sized[1].fetch_add(bytes, Relaxed);
        MADE[self.kind].fetch_add(1, Relaxed);
        MADE_BY[by as usize].fetch_add(1, Relaxed);
        Some((texture, bytes))
    }

    pub(crate) fn twin_elsewhere(&self) -> Option<Arc<Hosted>> {
        let twin = Hosted {
            desc: self.desc,
            title: self.title,
            made: OnceLock::new(),
            heap: Default::default(),
            kind: self.kind,
            ready: AtomicBool::new(false),
            sent: AtomicU64::new(0),
            queued: Default::default(),
            left: AtomicBool::new(false),
            entries: Default::default(),
            early: Early::new(),
            early_state: Default::default(),
            rest: self.rest,
            #[cfg(feature = "diagnostics")]
            present: std::sync::atomic::AtomicU32::new(self.present.load(Relaxed)),
        };
        let made = crate::texheap::with_no_new_heap(|| twin.make_texture(Maker::Drain))?;
        let _ = twin.made.set(Some(made));
        Some(Arc::new(twin))
    }

    pub(crate) fn heap(&self) -> usize {
        self.heap.load(Relaxed)
    }

    pub(crate) fn made(&self) -> Option<&ID3D12Resource> {
        self.made.get()?.as_ref().map(|(texture, _)| texture)
    }

    pub(crate) fn bytes(&self) -> Option<u64> {
        self.made.get()?.as_ref().map(|(_, bytes)| *bytes)
    }

    pub(crate) fn unmade(&self) -> bool {
        matches!(self.made.get(), Some(None))
    }

    fn enter(&self) {
        self.entries.fetch_add(1, Relaxed);
        self.left.store(false, Relaxed);
    }

    fn leave(&self) {
        if self.entries.fetch_sub(1, Relaxed) <= 1 {
            self.entries.store(0, Relaxed);
            self.left.store(true, Relaxed);
        }
    }

    pub(crate) fn ready(&self) -> bool {
        self.ready.load(Relaxed)
    }

    pub(crate) fn set_sent(&self, number: u64) {
        let _ = self.sent.compare_exchange(0, number, Relaxed, Relaxed);
        self.ready.store(true, Relaxed);
    }

    pub(crate) fn copied_before_any_reader(&self) -> bool {
        let sent = self.sent.load(Relaxed);
        sent != 0 && crate::host::finished() + 1 >= sent
    }
}

impl Drop for Hosted {
    fn drop(&mut self) {
        self.early_drained();
        let early = self.early.close();
        let Some((texture, bytes)) = self.made.take().flatten().or(early) else { return };
        ALIVE[0].fetch_sub(1, Relaxed);
        ALIVE[1].fetch_sub(bytes, Relaxed);
        let by = &ALIVE_BY[size_class(bytes)];
        by[0].fetch_sub(1, Relaxed);
        by[1].fetch_sub(bytes, Relaxed);
        RETIRED[self.kind].fetch_add(1, Relaxed);
        crate::host::retire(texture);
    }
}

static SERIAL: AtomicU64 = AtomicU64::new(1);

struct Entry {
    key: [u32; 14],
    first: u32,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    serial: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    kind: usize,
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    hash: Option<blake3::Hash>,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
    #[cfg(feature = "diagnostics")]
    chain: [u64; crate::writers::DEPTH],
}

#[derive(Default)]
struct Registry {
    entries: BTreeMap<u64, Entry>,
    max_span: u64,
    max_span_owners: usize,
    by_handle: BTreeMap<u64, Shown>,
    written: BTreeMap<u64, u64>,
    by_address: BTreeMap<u64, Vec<(u64, Arc<Hosted>)>>,
    lingering: BTreeMap<u64, (Shown, Arc<Hosted>)>,
    waiting: BTreeMap<u64, Vec<Entry>>,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    cursor: u64,
}

impl Registry {
    fn show(&mut self, handle: u64, view: &View, found: &Found) {
        self.forget_slot(handle);
        let (Ok((hosted, _)), View::Placed(_, resource, desc)) = (&found.texture, view) else { return };
        let at = address(desc);
        let mut words = [0; 10];
        words.copy_from_slice(&desc[..10]);
        self.by_handle.insert(handle, Shown { address: at, key: crate::resource::placed_desc_key(resource), view: words });
        self.by_address.entry(at).or_default().push((handle, hosted.clone()));
    }

    fn forget_slot(&mut self, handle: u64) {
        self.lingering.remove(&handle);
        let Some(Shown { address: at, .. }) = self.by_handle.remove(&handle) else { return };
        if let Some(slots) = self.by_address.get_mut(&at) {
            slots.retain(|(h, _)| *h != handle);
            if slots.is_empty() {
                self.by_address.remove(&at);
            }
        }
    }

    fn unplace(&mut self, address: u64) {
        self.remove_entry(address);
        crate::descriptor::stage::left(address, address + 1);
    }

    fn remove_entry(&mut self, address: u64) {
        if let Some(e) = self.entries.remove(&address) {
            self.remove_span(e.shape.span());
            e.hosted.leave();
        }
        if !self.waiting.is_empty()
            && let Some(waiting) = self.waiting.remove(&address)
        {
            for e in waiting {
                e.hosted.leave();
            }
        }
    }

    fn add_span(&mut self, span: u64) {
        if span > self.max_span {
            self.max_span = span;
            self.max_span_owners = 1;
        } else if span == self.max_span {
            self.max_span_owners += 1;
        }
    }

    fn remove_span(&mut self, span: u64) -> bool {
        if span != self.max_span {
            return false;
        }
        debug_assert!(self.max_span_owners > 0);
        if self.max_span_owners > 1 {
            self.max_span_owners -= 1;
            return false;
        }

        self.max_span = 0;
        self.max_span_owners = 0;
        for entry in self.entries.values() {
            let span = entry.shape.span();
            if span > self.max_span {
                self.max_span = span;
                self.max_span_owners = 1;
            } else if span == self.max_span {
                self.max_span_owners += 1;
            }
        }
        true
    }

    fn replace_span(&mut self, old: u64, new: u64) {
        if old != new && !self.remove_span(old) {
            self.add_span(new);
        }
    }

    fn insert_entry(&mut self, address: u64, entry: Entry) -> Option<Entry> {
        let span = entry.shape.span();
        let replaced = self.entries.insert(address, entry);
        if let Some(old) = &replaced {
            self.replace_span(old.shape.span(), span);
        } else {
            self.add_span(span);
        }
        replaced
    }

    fn replace_existing_entry(&mut self, address: u64, entry: Entry) -> Option<Entry> {
        let span = entry.shape.span();
        let (old_span, old) = {
            let Some(shown) = self.entries.get_mut(&address) else {
                entry.hosted.leave();
                return None;
            };
            let old_span = shown.shape.span();
            let old = std::mem::replace(shown, entry);
            (old_span, old)
        };
        self.replace_span(old_span, span);
        Some(old)
    }

    fn meeting_before(&self, start: u64, end: u64) -> impl Iterator<Item = u64> + '_ {
        let earliest = start.saturating_sub(self.max_span);
        self.entries.range(earliest..start).filter(move |(a, e)| e.shape.meets(**a, start, end)).map(|(&a, _)| a)
    }

    fn meeting(&self, start: u64, end: u64) -> Vec<u64> {
        if start >= end {
            return Vec::new();
        }
        self.meeting_before(start, end).chain(self.entries.range(start..end).map(|(&a, _)| a)).collect()
    }
}

#[cfg(test)]
mod registry_meeting_tests {
    use super::*;
    use leila_formats::texture::{Desc, Dimension, Layout, Swizzle};

    fn entry(len: u64, runs: Vec<(u64, u64)>) -> Entry {
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width: 4,
            height: 4,
            depth: 1,
            mips: 1,
            element_bytes: 4,
            block: 1,
            samples: 1,
            swizzle: Swizzle::LINEAR,
        })
        .unwrap();
        Entry {
            key: [0; 14],
            first: 0,
            serial: 0,
            kind: NEW,
            shape: Arc::new(Shape {
                layout,
                base: 0,
                held: 0,
                levels: 1,
                size: len as usize,
                runs,
                len,
                desc: [0; 14],
                footprints: OnceLock::new(),
            }),
            hosted: Arc::new(Hosted {
                desc: unsafe { std::mem::zeroed() },
                title: [0; 14],
                made: OnceLock::new(),
                heap: Default::default(),
                kind: NEW,
                ready: AtomicBool::new(false),
                sent: AtomicU64::new(0),
                queued: Default::default(),
                left: AtomicBool::new(false),
                entries: 1.into(),
                early: Early::new(),
                early_state: Default::default(),
                rest: SHADER_READ,
                #[cfg(feature = "diagnostics")]
                present: std::sync::atomic::AtomicU32::new(crate::texlevels::NEVER_READ),
            }),
            hash: None,
            frame: 0,
            #[cfg(feature = "diagnostics")]
            chain: Default::default(),
        }
    }

    #[test]
    fn meeting_finds_earlier_textures_even_if_the_nearest_entry_misses() {
        let mut registry = Registry::default();
        registry.insert_entry(0x1000, entry(0x3000, Vec::new()));
        registry.insert_entry(0x2000, entry(0x100, Vec::new()));
        assert_eq!(registry.meeting(0x2800, 0x2900), [0x1000]);

        registry.insert_entry(0x2400, entry(0x500, Vec::new()));
        registry.insert_entry(0x2840, entry(0x80, Vec::new()));
        assert_eq!(registry.meeting(0x2800, 0x2900), [0x1000, 0x2400, 0x2840]);
        registry.insert_entry(0x1000, entry(0x200, Vec::new()));
        registry.remove_entry(0x2400);
        assert_eq!(registry.meeting(0x2800, 0x2900), [0x2840]);
        assert!(registry.meeting(0x28c0, 0x2900).is_empty());
        assert!(registry.meeting(0x2800, 0x2800).is_empty());
    }

    #[test]
    fn max_span_shrinks_when_last_owner_is_removed() {
        let mut registry = Registry::default();
        registry.insert_entry(0x1000, entry(0x3000, Vec::new()));
        registry.insert_entry(0x2000, entry(0x100, Vec::new()));

        registry.remove_entry(0x1000);

        assert_eq!(registry.max_span, 0x100);
    }

    #[test]
    fn max_span_tracks_equal_owners_replacements_and_removals() {
        let mut registry = Registry::default();
        registry.insert_entry(0x1000, entry(0x3000, Vec::new()));
        registry.insert_entry(0x2000, entry(0x3000, Vec::new()));
        registry.insert_entry(0x4000, entry(0x100, Vec::new()));
        assert_eq!(registry.max_span, 0x3000);

        let old = registry
            .insert_entry(0x1000, entry(0x2000, Vec::new()))
            .expect("entry inserted above");
        old.hosted.leave();
        assert_eq!(registry.max_span, 0x3000);
        registry.remove_entry(0x2000);
        assert_eq!(registry.max_span, 0x2000);

        let old = registry
            .insert_entry(0x1000, entry(0x80, Vec::new()))
            .expect("entry inserted above");
        old.hosted.leave();
        assert_eq!(registry.max_span, 0x100);
        let old = registry
            .replace_existing_entry(0x4000, entry(0x40, Vec::new()))
            .expect("entry inserted above");
        old.hosted.leave();
        assert_eq!(registry.max_span, 0x80);
        registry.insert_entry(0x5000, entry(0x200, Vec::new()));
        assert_eq!(registry.max_span, 0x200);
        registry.remove_entry(0x5000);
        assert_eq!(registry.max_span, 0x80);
        registry.remove_entry(0x1000);
        assert_eq!(registry.max_span, 0x40);
    }

    #[test]
    fn meeting_before_respects_gaps_and_finds_the_last_run() {
        let mut registry = Registry::default();
        registry.insert_entry(0x1000, entry(0x200, vec![(0, 0x100), (0x3000, 0x100)]));
        registry.insert_entry(0x1800, entry(0x100, Vec::new()));
        assert!(registry.meeting(0x1a00, 0x1b00).is_empty());
        assert_eq!(registry.meeting(0x4000, 0x4100), [0x1000]);
        assert!(registry.meeting(0x4100, 0x4200).is_empty());
    }
}

static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);

fn with_registry<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    let mut g = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Registry::default))
}

struct Pending {
    late: Arc<Late>,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
}

struct Late {
    hosted: Arc<Hosted>,
    shape: Arc<Shape>,
    address: u64,
    state: Mutex<Bytes>,
    settled: std::sync::Condvar,
}
unsafe impl Send for Late {}
unsafe impl Sync for Late {}

enum Bytes {
    Waiting,
    Reading,
    Read(Option<(ID3D12Resource, u64)>, u64),
    Dropped,
}

impl Late {
    fn new(hosted: Arc<Hosted>, shape: Arc<Shape>, address: u64) -> Arc<Late> {
        Arc::new(Late { hosted, shape, address, state: Mutex::new(Bytes::Waiting), settled: std::sync::Condvar::new() })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Bytes> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn drop_for_release(state: &Mutex<Bytes>, settled: &std::sync::Condvar) -> Option<u64> {
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    let freed = match std::mem::replace(&mut *guard, Bytes::Dropped) {
        Bytes::Dropped => return None,
        Bytes::Read(_, bytes) => bytes,
        Bytes::Waiting | Bytes::Reading => 0,
    };
    drop(guard);
    settled.notify_all();
    Some(freed)
}

fn settle_reading(
    state: &Mutex<Bytes>,
    settled: &std::sync::Condvar,
    to: Bytes,
    reserved: u64,
    by_drain: bool,
    release_bytes: impl FnOnce(u64),
) -> bool {
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    let kept = matches!(*guard, Bytes::Reading);
    if kept {
        *guard = to;
    }
    drop(guard);
    settled.notify_all();
    if !kept && !by_drain {
        release_bytes(reserved);
    }
    kept
}

fn read_late(late: &Late, by_drain: bool) {
    {
        let mut state = late.state();
        while by_drain && matches!(*state, Bytes::Reading) {
            state = late.settled.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        if !matches!(*state, Bytes::Waiting) {
            return;
        }
        *state = Bytes::Reading;
    }
    let _zone = leila_tracy::zone!("texture events: detile");
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    let settle = |to: Bytes| settle_reading(&late.state, &late.settled, to, 0, true, |_| {});
    if late.hosted.texture(if by_drain { Maker::Drain } else { Maker::Thread }).is_none() {
        if settle(Bytes::Read(None, 0)) {
            add(REFUSED, 1);
            let gone = with_registry(|r| {
                let its = r.entries.get(&late.address).is_some_and(|e| Arc::ptr_eq(&e.hosted, &late.hosted));
                if its {
                    r.unplace(late.address);
                }
                its
            });
            if gone {
                told(late.address);
            }
        }
        return;
    }
    let footprints = late.shape.footprints(&late.hosted.desc);
    let memory = footprints.and_then(|f| {
        upload_then(
            f.total,
            |q| q.may_reserve(matches!(*late.state(), Bytes::Reading), by_drain, f.total),
            |q, cut| {
                if !by_drain {
                    q.bytes += f.total;
                }
                (cut, q.epoch)
            },
        )
    });
    let (Some(f), Some(((buffer, offset, at), epoch))) = (footprints, memory) else {
        settle(if by_drain { Bytes::Read(None, 0) } else { Bytes::Waiting });
        return;
    };
    let mut hash = None;
    let reader = if by_drain { Reader::Drain } else { Reader::Thread };
    let (detiled, _missing) = with_runs(late.address, late.shape.size, &late.shape.runs, reader, |tiled| {
        if check_on() {
            hash = Some(hash_runs(tiled, &late.shape.runs));
        }
        crate::texture::detile_into(&late.shape.layout, tiled, at, &f.parts)
    });
    let counted = if by_drain { 0 } else { f.total };
    if !settle_reading(
        &late.state,
        &late.settled,
        Bytes::Read(detiled.then_some((buffer, offset)), counted),
        f.total,
        by_drain,
        |n| with_queue(|q| q.unreserve(epoch, n)),
    ) {
        add(READ_RELEASED, 1);
        return;
    }
    #[cfg(feature = "diagnostics")]
    add(if by_drain { DRAIN_READ_US } else { LATE_US }, began.elapsed().as_micros() as u64);
    if !detiled {
        add(NOT_DETILED, 1);
        return;
    }
    add(if by_drain { BYTES_AT_DRAIN } else { BYTES_AT_EVENT }, f.total);
    if by_drain {
        add(DEFERRED, 1);
    }
    #[cfg(feature = "diagnostics")]
    late.hosted.read_for_copy(late.address, &late.shape, _missing);
    if hash.is_some() || _missing > 0 {
        with_registry(|r| {
            if let Some(e) = r.entries.get_mut(&late.address)
                && Arc::ptr_eq(&e.hosted, &late.hosted)
            {
                if hash.is_some() {
                    e.hash = hash;
                }
                #[cfg(feature = "diagnostics")]
                {
                    let serial = e.serial;
                    not_there(r, (late.address, serial), &late.shape, _missing, by_drain, crate::frame::current());
                }
            }
        });
    }
}

fn send_late(late: &Arc<Late>) {
    static THREAD: OnceLock<Option<Mutex<std::sync::mpsc::Sender<Arc<Late>>>>> = OnceLock::new();
    let thread = THREAD.get_or_init(|| {
        let (send, receive) = std::sync::mpsc::channel::<Arc<Late>>();
        let work = move || {
            crate::host::frame_thread();
            for late in receive {
                read_late(&late, false);
            }
        };
        match std::thread::Builder::new().name("leila-textures".into()).spawn(work) {
            Ok(_) => Some(Mutex::new(send)),
            Err(e) => {
                tracing::warn!("texture events: no texture thread, the drains read the textures' bytes: {e}");
                None
            }
        }
    });
    if let Some(send) = thread {
        let _ = send.lock().unwrap_or_else(|e| e.into_inner()).send(late.clone());
    }
}

struct Arena {
    buffer: ID3D12Resource,
    data: *mut u8,
    used: u64,
}
unsafe impl Send for Arena {}

#[derive(Default)]
struct Queue {
    uploads: Vec<Pending>,
    mirrors: Vec<u64>,
    unbind: Vec<(u64, Arc<Hosted>)>,
    bytes: u64,
    epoch: u64,
    arena: Option<Arena>,
    objects: Vec<ObjectUpload>,
    spares: Vec<Arena>,
    making: bool,
}
unsafe impl Send for Queue {}

enum Want {
    Own(u64),
    Arena,
}

enum Made {
    Own(ID3D12Resource, *mut u8),
    Arena(Arena),
}

type Cut = (ID3D12Resource, u64, *mut u8);

fn make_upload(want: Want) -> Option<Made> {
    let host = crate::host::host()?;
    Some(match want {
        Want::Own(len) => {
            let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, len)?;
            Made::Own(buffer, data)
        }
        Want::Arena => {
            let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, arena_bytes())?;
            crate::host::name(&buffer, || "texture events' upload memory".into());
            ARENAS_MADE.fetch_add(1, Relaxed);
            Made::Arena(Arena { buffer, data, used: 0 })
        }
    })
}

static ARENAS_MADE: AtomicU64 = AtomicU64::new(0);

impl Queue {
    fn may_reserve(&self, reading: bool, by_drain: bool, total: u64) -> bool {
        reading && (by_drain || self.bytes == 0 || self.bytes + total <= bound_bytes())
    }

    fn unreserve(&mut self, epoch: u64, n: u64) {
        if self.epoch == epoch {
            self.bytes = self.bytes.saturating_sub(n);
        }
    }

    fn taken(&mut self) {
        self.bytes = 0;
        self.epoch = self.epoch.wrapping_add(1);
    }

    fn cut(&mut self, len: u64, made: Option<Made>) -> Result<(Cut, Option<Made>), Want> {
        let made = match made {
            Some(Made::Own(buffer, data)) => {
                crate::traffic::add(crate::traffic::TEXTURES, len);
                return Ok(((buffer, 0, data), None));
            }
            made => made,
        };
        if len > OWN_UPLOAD {
            return Err(Want::Own(len));
        }
        let len = len.next_multiple_of(PLACEMENT);
        let arena = arena_bytes();
        let spare = if self.arena.as_ref().is_none_or(|a| a.used + len > arena) {
            match made {
                Some(Made::Arena(a)) => self.arena.replace(a).map(Made::Arena),
                _ => match take_next() {
                    Some(a) => self.arena.replace(a).map(Made::Arena),
                    None => return Err(Want::Arena),
                },
            }
        } else {
            made
        };
        let a = self.arena.as_mut().ok_or(Want::Arena)?;
        let at = a.used;
        a.used += len;
        crate::traffic::add(crate::traffic::TEXTURES, len);
        if a.used * 4 > arena * 3 {
            make_next();
        }
        Ok(((a.buffer.clone(), at, unsafe { a.data.add(at as usize) }), spare))
    }
}

fn make_lasting(want: Want, len: u64) -> Option<Made> {
    let mut want = Some(want);
    crate::uploadretry::persist(|exact| make_upload(want.take().filter(|_| !exact).unwrap_or(Want::Own(len))))
}

fn upload_then<R>(len: u64, may: impl Fn(&Queue) -> bool, then: impl FnOnce(&mut Queue, Cut) -> R) -> Option<R> {
    if crate::perf_flags::upload_arena_shared() {
        return upload_then_shared(len, may, then);
    }
    let want = {
        let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let q = g.get_or_insert_with(Queue::default);
        if !may(q) {
            return None;
        }
        match q.cut(len, None) {
            Ok((cut, _)) => return Some(then(q, cut)),
            Err(want) => want,
        }
    };
    let mut want = want;
    let mut create = None;
    if crate::perf_flags::upload_singleflight() && matches!(want, Want::Arena) {
        let guard = match CREATE.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => CREATE.lock().unwrap_or_else(|e| e.into_inner()),
        };
        let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let q = g.get_or_insert_with(Queue::default);
        if !may(q) {
            return None;
        }
        match q.cut(len, None) {
            Ok((cut, _)) => return Some(then(q, cut)),
            Err(w) => want = w,
        }
        drop(g);
        create = Some(guard);
    }
    let made = make_lasting(want, len)?;
    let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let q = g.get_or_insert_with(Queue::default);
    if !may(q) {
        let keep = crate::perf_flags::upload_singleflight() || crate::perf_flags::upload_ahead();
        let spare = match made {
            Made::Arena(a) if keep && q.arena.as_ref().is_none_or(|c| c.used + PLACEMENT > arena_bytes()) => q.arena.replace(a).map(Made::Arena),
            other => Some(other),
        };
        drop(g);
        drop(create);
        drop(spare);
        return None;
    }
    let (cut, spare) = q.cut(len, Some(made)).ok()?;
    drop(create);
    let r = then(q, cut);
    drop(g);
    drop(spare);
    Some(r)
}

static QUEUE: Mutex<Option<Queue>> = Mutex::new(None);

static NEXT: Mutex<Option<Arena>> = Mutex::new(None);

fn take_next() -> Option<Arena> {
    NEXT.lock().unwrap_or_else(|e| e.into_inner()).take()
}

fn make_next() {
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !crate::perf_flags::upload_ahead()
        || NEXT.lock().unwrap_or_else(|e| e.into_inner()).is_some()
        || BUSY.swap(true, std::sync::atomic::Ordering::AcqRel)
    {
        return;
    }
    let spawned = std::thread::Builder::new().name("leila-upload-arena".into()).spawn(|| {
        let _busy = crate::heaps::ResetOnDrop(&BUSY);
        if let Some(Made::Arena(a)) = make_upload(Want::Arena) {
            *NEXT.lock().unwrap_or_else(|e| e.into_inner()) = Some(a);
        }
    });
    if spawned.is_err() {
        BUSY.store(false, std::sync::atomic::Ordering::Release);
    }
}

static CREATE: Mutex<()> = Mutex::new(());

const SPARES: usize = 2;
const ARENA_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Short {
    Spare,
    Wait,
    Make,
}

fn short(spares: usize, making: bool, waited_out: bool) -> Short {
    if spares > 0 {
        Short::Spare
    } else if making && !waited_out {
        Short::Wait
    } else {
        Short::Make
    }
}

fn ahead(used: Option<u64>, spares: usize, making: bool) -> bool {
    if making || spares >= SPARES {
        return false;
    }
    used.is_some_and(|used| spares > 0 || used > arena_bytes() / 4)
}

impl Queue {
    fn make_ahead(&mut self) -> bool {
        let go = crate::perf_flags::upload_arena_ahead()
            && ahead(self.arena.as_ref().map(|a| a.used), self.spares.len(), self.making);
        if go {
            self.making = true;
        }
        go
    }

    fn keep_spare(&mut self, arena: Arena) -> Option<Arena> {
        if self.spares.len() < SPARES {
            self.spares.push(arena);
            None
        } else {
            Some(arena)
        }
    }
}

static ARENA_MADE: std::sync::Condvar = std::sync::Condvar::new();

fn upload_then_shared<R>(len: u64, may: impl Fn(&Queue) -> bool, then: impl FnOnce(&mut Queue, Cut) -> R) -> Option<R> {
    let mut waiting = None;
    let mut gone: Vec<Arena> = Vec::new();
    let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let want = loop {
        let q = g.get_or_insert_with(Queue::default);
        if !may(q) {
            drop(g);
            drop(gone);
            return None;
        }
        match q.cut(len, None) {
            Ok((cut, _)) => {
                let ahead = q.make_ahead();
                let r = then(q, cut);
                drop(g);
                drop(gone);
                if ahead {
                    make_ahead();
                }
                return Some(r);
            }
            Err(want @ Want::Own(_)) => break want,
            Err(Want::Arena) => match short(
                q.spares.len(),
                q.making,
                waiting.get_or_insert_with(std::time::Instant::now).elapsed() >= ARENA_WAIT,
            ) {
                Short::Spare => {
                    let spare = q.spares.pop().expect("a spare arena");
                    gone.extend(q.arena.replace(spare));
                }
                Short::Wait => {
                    g = ARENA_MADE.wait_timeout(g, std::time::Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
                }
                Short::Make => {
                    let mine = !q.making;
                    q.making = true;
                    drop(g);
                    let made = make_upload(Want::Arena);
                    g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                    let q = g.get_or_insert_with(Queue::default);
                    if mine {
                        q.making = false;
                    }
                    let Some(Made::Arena(arena)) = made else {
                        ARENA_MADE.notify_all();
                        if crate::uploadretry::on() {
                            break Want::Own(len);
                        }
                        drop(g);
                        drop(gone);
                        return None;
                    };
                    gone.extend(q.keep_spare(arena));
                    ARENA_MADE.notify_all();
                }
            },
        }
    };
    drop(g);
    drop(gone);
    let made = make_lasting(want, len)?;
    let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let q = g.get_or_insert_with(Queue::default);
    if !may(q) {
        drop(g);
        drop(made);
        return None;
    }
    let (cut, spare) = q.cut(len, Some(made)).ok()?;
    let r = then(q, cut);
    drop(g);
    drop(spare);
    Some(r)
}

fn make_ahead() {
    static THREAD: OnceLock<Option<std::sync::mpsc::SyncSender<()>>> = OnceLock::new();
    let thread = THREAD.get_or_init(|| {
        let (send, receive) = std::sync::mpsc::sync_channel::<()>(1);
        let work = move || {
            crate::host::frame_thread();
            for () in receive {
                let made = make_upload(Want::Arena);
                let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                let q = g.get_or_insert_with(Queue::default);
                q.making = false;
                let extra = match made {
                    Some(Made::Arena(arena)) => q.keep_spare(arena),
                    _ => None,
                };
                drop(g);
                ARENA_MADE.notify_all();
                drop(extra);
            }
        };
        match std::thread::Builder::new().name("leila-upload-arenas".into()).spawn(work) {
            Ok(_) => Some(send),
            Err(e) => {
                tracing::warn!("texture events: no arena thread, arenas are made when one runs out: {e}");
                None
            }
        }
    });
    let sent = thread.as_ref().is_some_and(|send| send.try_send(()).is_ok());
    if !sent {
        with_queue(|q| q.making = false);
        ARENA_MADE.notify_all();
    }
}

fn with_queue<R>(f: impl FnOnce(&mut Queue) -> R) -> R {
    let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Queue::default))
}

static EVENT: Mutex<()> = Mutex::new(());

thread_local! {
    static READ: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[derive(Clone, Copy)]
enum Reader {
    Thread,
    Drain,
    Object,
    #[cfg(feature = "diagnostics")]
    Check,
}

fn with_runs<R>(address: u64, size: usize, runs: &[(u64, u64)], reader: Reader, f: impl FnOnce(&[u8]) -> R) -> (R, u64) {
    READ.with(|read| {
        let mut read = read.borrow_mut();
        if read.len() < size {
            read.resize(size, 0);
        }
        let bytes = &mut read[..size];
        #[cfg_attr(not(feature = "diagnostics"), allow(unused_mut))]
        let mut missing = 0;
        for &(at, len) in runs {
            let (at, len) = (at as usize, len as usize);
            let Some(piece) = bytes.get_mut(at..at + len) else { continue };
            let from = address + at as u64;
            if !crate::host::read_title(from as *const u8, piece) {
                add(UNREADABLE + reader as usize, 1);
                #[cfg(feature = "diagnostics")]
                {
                    missing += (len as u64).saturating_sub(crate::texture::mapped_bytes(from as *const u8, len));
                }
                piece.fill(0);
                crate::host::copy_mapped(piece.as_mut_ptr(), from as *const u8, len, false);
            }
        }
        (f(bytes), missing)
    })
}

#[cfg(feature = "diagnostics")]
fn not_there(r: &Registry, entry: (u64, u64), shape: &Shape, missing: u64, at_drain: bool, frame: u64) {
    if missing == 0 {
        return;
    }
    add(MISSING_READS, 1);
    add(MISSING_BYTES, missing);
    let shown: u64 = shape.runs.iter().map(|r| r.1).sum();
    let seen = format!(
        "{missing:#x} of the {shown:#x} bytes of its shown levels not there at its {} read",
        if at_drain { "drain's" } else { "event's" },
    );
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 16 {
        tracing::warn!(
            entry = %described(r, entry.0, frame),
            seen = %seen,
            "texture events: the levels an entry shows were not all there at its read (zeros shown until a later \
             event at its address or its release; followed)"
        );
    }
    follow(NOT_THERE, entry, None, frame, seen);
}

#[cfg(feature = "diagnostics")]
fn complete_from(address: u64, shape: &Shape) -> u32 {
    let there = |pieces: &[(u64, u64)]| {
        pieces.iter().all(|&(at, len)| crate::texture::mapped_bytes((address + at) as *const u8, len as usize) >= len)
    };
    (shape.held..shape.layout.desc.mips.max(shape.held + 1))
        .find(|&level| match runs(&shape.layout, level) {
            Some(pieces) => there(&pieces),
            None => level == shape.held && there(&shape.runs),
        })
        .unwrap_or(crate::texlevels::NONE_THERE)
}

#[cfg(feature = "diagnostics")]
fn drawn(view: &View, e: &Entry) {
    let View::Placed(_, _, desc) = view else { return };
    let mips = e.shape.layout.desc.mips;
    let first = crate::resource::first_mip(desc);
    let end = if desc[5] == u32::MAX { mips } else { first.saturating_add(desc[5]).min(mips) };
    let held = e.shape.held;
    let shown = first.max(held);
    let present = e.hosted.present.load(Relaxed);
    let kind = if present == crate::texlevels::NEVER_READ {
        if e.hosted.ready() { crate::texlevels::NEVER } else { crate::texlevels::NOT_DRAINED }
    } else if present > shown {
        crate::texlevels::MISSING
    } else if e.hosted.ready() {
        crate::texlevels::FULL
    } else {
        crate::texlevels::NOT_DRAINED
    };
    let tex = || {
        let (width, height, slices, levels, format) = crate::resource::ResourceDesc::brief_of(&e.key);
        crate::texlevels::Tex {
            address: address(desc),
            bytes: e.shape.len,
            width,
            height,
            slices,
            mips: levels,
            format,
            registry: true,
        }
    };
    crate::texlevels::bound(kind, first < held, tex, (first, end), held, present);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn drawn_object(resource: crate::object::This) {
    if resource.is_null() || !crate::resource::evented(resource) {
        return;
    }
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else { return };
    let missing = with_objects(|o| o.seen.get(&(resource as usize)).map_or(0, |s| s.missing));
    let kind = match crate::resource::host_copy_fed(resource) {
        Some(true) if missing > 0 => crate::texlevels::OBJ_MISSING,
        Some(true) => crate::texlevels::OBJ_FED,
        _ => return,
    };
    let (width, height, slices, mips, format) = desc.brief();
    let tex = || crate::texlevels::Tex {
        address: memory as u64,
        bytes: crate::resource::texture_layout(&desc).and_then(|t| t.planes.first().map(|p| p.layout.size)).unwrap_or(0),
        width,
        height,
        slices,
        mips,
        format,
        registry: false,
    };
    crate::texlevels::bound(kind, false, tex, (0, mips), 0, 0);
}

pub(crate) fn placed(view: &View) {
    let View::Placed(false, resource, desc) = view else { return };
    let _zone = leila_tracy::zone!("texture events: a view placed");
    let _one = EVENT.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    let address = address(desc);
    if address == 0 {
        add(NO_MEMORY, 1);
        return;
    }
    if crate::mips::is_handle(address) {
        return;
    }
    if crate::pager::in_arena(address as usize, 1) {
        crate::mips::arena_texture(address, true, resource);
    }
    let key = crate::resource::placed_desc_key(resource);
    let first = crate::resource::first_mip(desc);
    let serial = SERIAL.fetch_add(1, Relaxed);
    let Some(shape) = shape(&key, first, false) else {
        add(NO_LAYOUT, 1);
        with_registry(|r| r.unplace(address));
        told(address);
        return;
    };
    let (kind, refill, others) = with_registry(|r| {
        let found = match r.entries.get(&address) {
            Some(e) if e.key == key && e.first == first => (AGAIN, Some(e.hosted.clone())),
            Some(e) if e.key == key => (LEVELS, None),
            Some(_) => (OTHER, None),
            None => (NEW, None),
        };
        let others: Vec<(u64, u64)> = r
            .meeting(address, address + shape.len.max(1))
            .into_iter()
            .filter(|&a| a != address)
            .filter_map(|a| r.entries.get(&a).map(|e| (a, e.serial)))
            .collect();
        if !others.is_empty() {
            add(OVERLAPS, 1);
        }
        (found.0, found.1, others)
    });
    add(EVENTS + kind, 1);
    let refilled = refill.is_some();
    let hosted = match refill {
        Some(h) => h,
        None => match Hosted::make(&shape, kind) {
            Some(h) => Arc::new(h),
            None => {
                add(REFUSED, 1);
                with_registry(|r| r.unplace(address));
                told(address);
                return;
            }
        },
    };
    if shape.footprints(&hosted.desc).is_none() {
        add(REFUSED, 1);
        with_registry(|r| r.unplace(address));
        told(address);
        return;
    }
    let hash = None;
    let frame = crate::frame::current();
    #[cfg(feature = "diagnostics")]
    let chain = if check_on() { crate::writers::title_chain() } else { Default::default() };
    with_registry(|r| {
        if !refilled {
            hosted.enter();
            let replaced = r.insert_entry(
                address,
                Entry {
                    key,
                    first,
                    serial,
                    kind,
                    shape: shape.clone(),
                    hosted: hosted.clone(),
                    hash,
                    frame,
                    #[cfg(feature = "diagnostics")]
                    chain,
                },
            );
            if let Some(old) = replaced {
                old.hosted.leave();
            }
            told(address);
        } else if let Some(e) = r.entries.get_mut(&address)
            && Arc::ptr_eq(&e.hosted, &hosted)
        {
            (e.hash, e.frame, e.serial, e.kind) = (hash, frame, serial, kind);
            #[cfg(feature = "diagnostics")]
            {
                e.chain = chain;
            }
        }
        #[cfg(feature = "diagnostics")]
        {
            for &other in &others {
                follow(OVERLAP, other, Some((address, serial)), frame, String::new());
            }
        }
        hosted.queued.fetch_add(1, Relaxed);
        let late = Late::new(hosted, shape, address);
        with_queue(|q| q.uploads.push(Pending { late: late.clone(), frame }));
        let _zone = leila_tracy::zone!("texture events: the placement handed to the reader");
        send_late(&late);
    });
    #[cfg(not(feature = "diagnostics"))]
    let _ = others;
    #[cfg(feature = "diagnostics")]
    add(EVENT_US, began.elapsed().as_micros() as u64);
}

pub(crate) fn slot_writing(handle: u64, key: u64) {
    with_registry(|r| r.written.insert(handle, key));
}

pub(crate) fn slot_written(handle: u64) {
    with_queue(|q| q.mirrors.push(handle));
}

pub(crate) fn left(view: &View) {
    if let View::Placed(false, resource, desc) = view
        && resource[0] != BUFFER
    {
        match crate::resource::object_at(address(desc)) {
            Some(crate::resource::ObjectAt::HostWritten) => add(LEFT_HOST_WRITTEN, 1),
            Some(crate::resource::ObjectAt::Created) => add(LEFT_CREATED, 1),
            None => {}
        }
    }
}

fn told(address: u64) {
    crate::descriptor::stage::changed(address, address + 1);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    NoEntry,
    Other,
    NoMemory,
    Creation,
}

#[cfg(feature = "diagnostics")]
static WAITS: [[AtomicU64; 6]; 2] = [const { [const { AtomicU64::new(0) }; 6] }; 2];
#[cfg(feature = "diagnostics")]
static WAIT_MOST: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static PICKS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
fn waited(frames: u64, later: bool) {
    let bucket = match frames {
        0..=2 => frames as usize,
        3..=4 => 3,
        5..=8 => 4,
        _ => 5,
    };
    WAITS[usize::from(later)][bucket].fetch_add(1, Relaxed);
    WAIT_MOST.fetch_max(frames, Relaxed);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn picked(view: &View) {
    let View::Placed(false, resource, desc) = view else { return };
    if resource[0] == BUFFER {
        return;
    }
    let key = crate::resource::placed_desc_key(resource);
    let Some((ready, queued)) = with_registry(|r| {
        r.entries.get(&address(desc)).filter(|e| e.key == key).map(|e| {
            drawn(view, e);
            (e.hosted.ready(), e.hosted.queued.load(Relaxed))
        })
    }) else {
        return;
    };
    PICKS[2].fetch_add(1, Relaxed);
    if queued > 0 {
        PICKS[usize::from(ready)].fetch_add(1, Relaxed);
    }
}

#[cfg(feature = "diagnostics")]
fn waits_report(frames: f64) {
    let w = WAITS.each_ref().map(|k| k.each_ref().map(|n| n.swap(0, Relaxed) as f64 / frames));
    let most = WAIT_MOST.swap(0, Relaxed);
    let picks = PICKS.each_ref().map(|n| n.swap(0, Relaxed) as f64 / frames);
    let row = |k: &[f64; 6]| format!("{:.1}/{:.1}/{:.1}/{:.1}/{:.1}/{:.1}", k[0], k[1], k[2], k[3], k[4], k[5]);
    tracing::debug!(
        "  texture events' copies per frame by frames from the event to the drain (0/1/2/3-4/5-8/more): an entry's \
         first {}, a later one {}; the most {most} frames; stage binds' picks of a registry texture {:.1}, of them \
         with a copy queued and not drained: its first {:.1}, a later one {:.1}",
        row(&w[0]),
        row(&w[1]),
        picks[2],
        picks[0],
        picks[1],
    );
}

#[cfg(feature = "diagnostics")]
pub(crate) fn peek_ready(view: &View) -> Option<bool> {
    let View::Placed(false, resource, desc) = view else { return None };
    let key = crate::resource::placed_desc_key(resource);
    with_registry(|r| r.entries.get(&address(desc)).filter(|e| e.key == key).map(|e| e.hosted.ready()))
}

pub(crate) fn lookup(view: &View) -> Result<(Arc<Hosted>, [u32; 10]), Miss> {
    with_registry(|r| find(r, view)).take()
}

pub(crate) struct Found {
    texture: Result<(Arc<Hosted>, [u32; 10]), Miss>,
    miss: Option<usize>,
    clamped: bool,
}

impl Found {
    fn none(miss: Miss, count: Option<usize>) -> Found {
        Found { texture: Err(miss), miss: count, clamped: false }
    }

    pub(crate) fn take(self) -> Result<(Arc<Hosted>, [u32; 10]), Miss> {
        if self.clamped {
            add(CLAMPED, 1);
        }
        if let Some(count) = self.miss {
            add(count, 1);
        }
        self.texture
    }
}

fn find(r: &Registry, view: &View) -> Found {
    let View::Placed(false, resource, desc) = view else { return Found::none(Miss::Other, None) };
    let address = address(desc);
    if address == 0 {
        return Found::none(Miss::NoMemory, None);
    }
    let key = crate::resource::placed_desc_key(resource);
    let e = match r.entries.get(&address) {
        Some(e) if e.key == key => e,
        Some(_) => return Found::none(Miss::Other, Some(NO_TEXTURE_OTHER)),
        None if crate::mips::is_handle(address) => return Found::none(Miss::Creation, Some(CREATION_NULL)),
        None => return Found::none(Miss::NoEntry, Some(NO_TEXTURE_NONE)),
    };
    let clamped = e.first != crate::resource::first_mip(desc);
    let Ok(mut words) = <[u32; 10]>::try_from(&desc[..10]) else {
        return Found { texture: Err(Miss::Other), miss: None, clamped };
    };
    if e.shape.held > 0 && !from_level(&mut words, e.shape.base, e.shape.held, e.shape.levels) {
        return Found { texture: Err(Miss::Other), miss: Some(NO_TEXTURE_OTHER), clamped };
    }
    Found { texture: Ok((e.hosted.clone(), words)), miss: None, clamped }
}

fn from_level(w: &mut [u32; 10], base: u32, held: u32, levels: u32) -> bool {
    let clamp_at = match w[1] {
        2 | 8 | 9 => 6,
        3 | 10 => 8,
        4 => 7,
        5 => 9,
        _ => return false,
    };
    let levels = levels.max(1);
    let (first, count) = (w[4], w[5]);
    let host_first = first.max(held).saturating_sub(base).min(levels - 1);
    w[5] = if count == u32::MAX {
        u32::MAX
    } else {
        first.saturating_add(count).saturating_sub(base).saturating_sub(host_first).clamp(1, levels - host_first)
    };
    w[4] = host_first;
    let clamp = f32::from_bits(w[clamp_at]);
    w[clamp_at] = (clamp - base as f32).max(0.0).to_bits();
    true
}

pub(crate) fn unshown(handle: u64) {
    with_registry(|r| r.forget_slot(handle));
}

pub(crate) fn not_shown(handle: u64) {
    with_registry(|r| r.forget_slot(handle));
    not_held(handle);
}

pub(crate) fn not_held(handle: u64) {
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().remove(&handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_OTHER_VIEW);
    }
}

struct Shown {
    address: u64,
    key: [u32; 14],
    view: [u32; 10],
}

const SHOWED_SAME: usize = 0;
const SHOWED_NOTHING: usize = 1;
const SHOWED_COPIED: usize = 2;
const SHOWED_OTHER: usize = 3;
const SHOWED_IN_PLACE: usize = 4;
const SHOWED_MOVED: usize = 5;
#[cfg(feature = "diagnostics")]
const SHOWED: usize = 6;

const GAVE_UP_NOTHING: usize = 0;
const GAVE_UP_OTHER: usize = 1;
const GAVE_UP_OTHER_VIEW: usize = 2;
const GAVE_UP_NO_TEXTURE: usize = 3;
const GAVE_UP_REVERTED: usize = 4;
const GAVE_UP_NOT_MADE: usize = 5;

struct Held {
    key: u64,
    hosted: Arc<Hosted>,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    started: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
    due: bool,
    nothing: bool,
}

impl Held {
    fn flipped(&self) {
        add(FLIPS, 1);
        #[cfg(feature = "diagnostics")]
        {
            let subs = crate::host::started().saturating_sub(self.started);
            let frames = crate::frame::current().saturating_sub(self.frame);
            add(HELD_SUBMISSIONS, subs);
            add(HELD_FRAMES, frames);
            HELD_MOST[0].fetch_max(subs, Relaxed);
            HELD_MOST[1].fetch_max(frames, Relaxed);
        }
    }

    fn given_up(&self, why: usize) {
        add(GIVEN_UP + why, 1);
    }
}

static HELD: Mutex<BTreeMap<u64, Held>> = Mutex::new(BTreeMap::new());
static HOLDING: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static HELD_MOST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn held() -> std::sync::MutexGuard<'static, BTreeMap<u64, Held>> {
    HELD.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) enum Hold {
    Keep,
    Make(Option<Making>, Found),
}

#[derive(Clone, Copy)]
pub(crate) struct Making {
    class: usize,
    early: Option<bool>,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    diag: MakingSeen,
}

#[cfg(not(feature = "diagnostics"))]
type MakingSeen = ();
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct MakingSeen {
    handle: u64,
    before_sub: u64,
    moved: Option<bool>,
    before: u8,
    address: u64,
    first: u32,
    key: [u32; 14],
    old_address: Option<u64>,
}

fn exposure(new: &Hosted) -> Option<bool> {
    (!new.copied_before_any_reader()).then(|| crate::host::finished() >= crate::host::started())
}

fn exposed(class: usize, early: Option<bool>) {
    match early {
        Some(false) => add(EXPOSED + class, 1),
        Some(true) => add(IDLE + class, 1),
        None => {}
    }
}

pub(crate) fn slot_made(m: Making) {
    add(SLOT_MADE + m.class, 1);
    exposed(m.class, m.early);
    #[cfg(feature = "diagnostics")]
    if m.early == Some(false) && m.class != SHOWED_SAME {
        let d = m.diag;
        let in_flight = crate::texlevels::in_flight(d.handle, d.before_sub);
        let name = || {
            let (width, height, slices, mips, format) = crate::resource::ResourceDesc::brief_of(&d.key);
            format!(
                "{:#x} first level {} of {width}x{height}x{slices} format {format} levels {mips}; the slot showed {}",
                d.address,
                d.first,
                d.old_address.map_or("nothing of the registry".to_owned(), |a| format!("a texture at {a:#x}")),
            )
        };
        crate::texlevels::exposed(m.class, false, d.moved, d.before, in_flight, name);
    }
}

#[cfg(feature = "diagnostics")]
fn copy_before(new: &Hosted) -> u64 {
    match new.sent.load(Relaxed) {
        0 => crate::host::started() + 1,
        sent => sent,
    }
}

fn same_but_place(old_key: &[u32; 14], old: &[u32; 10], new_key: &[u32; 14], new: &[u32; 16]) -> bool {
    old_key == new_key
        && old[0] == new[0]
        && old[1] == new[1]
        && matches!(new[1], 4 | 5 | 8 | 9 | 10)
        && (!matches!(new[1], 5 | 10) || (old[6], old[7]) == (new[6], new[7]))
        && crate::resource::first_mip(old) == crate::resource::first_mip(new)
}

pub(crate) fn hold(handle: u64, key: u64, view: &View, for_draw: bool) -> Hold {
    let View::Placed(false, resource, desc) = view else { return Hold::Make(None, Found::none(Miss::Other, None)) };
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().get(&handle)
        && h.key == key
        && !h.due
    {
        if for_draw {
            add(HELD_BINDS, 1);
        }
        return Hold::Keep;
    }
    let address = address(desc);
    let new_key = crate::resource::placed_desc_key(resource);
    let (texture, found) = with_registry(|r| {
        let texture = find(r, view);
        let (showing, released) = match r.by_handle.get(&handle) {
            Some(s) => (r.by_address.get(&s.address).and_then(|v| v.iter().find(|(h, _)| *h == handle)).map(|(_, old)| (s, old)), false),
            None => (r.lingering.get(&handle).map(|(s, old)| (s, old)), true),
        };
        let Some(new) = r.entries.get(&address).filter(|e| e.key == new_key).map(|e| e.hosted.clone()) else {
            let released = released && showing.is_some();
            if !released {
                r.show(handle, view, &texture);
            }
            return (texture, Err(released));
        };
        let own = r.written.get(&handle) == Some(&key);
        let same_mip_handle = |s: &Shown| s.address == address && crate::mips::is_handle(address);
        let class = match showing {
            None => SHOWED_NOTHING,
            Some((_, old)) if Arc::ptr_eq(old, &new) => SHOWED_SAME,
            Some((s, _)) if !own && !same_mip_handle(s) => SHOWED_COPIED,
            Some((s, _)) if same_texture(&s.key, &s.view, &new_key, desc) => {
                if s.address == address { SHOWED_IN_PLACE } else { SHOWED_MOVED }
            }
            Some((s, _)) if same_but_place(&s.key, &s.view, &new_key, desc) => {
                if s.address == address { SHOWED_IN_PLACE } else { SHOWED_MOVED }
            }
            Some(_) => SHOWED_OTHER,
        };
        if released && showing.is_some() {
            add(LINGER_MADE + usize::from(matches!(class, SHOWED_IN_PLACE | SHOWED_MOVED)), 1);
        }
        #[cfg(feature = "diagnostics")]
        if !r.waiting.is_empty() && r.waiting.contains_key(&address) {
            add(HANDLE_MADE_WAITING, 1);
        }
        if desc[1] == 8 && matches!(class, SHOWED_IN_PLACE | SHOWED_MOVED) {
            add(VOLUME_SAME, 1);
        }
        #[cfg(feature = "diagnostics")]
        let diag = {
            let shown = showing.map(|(s, _)| s);
            let moved = matches!(class, SHOWED_OTHER | SHOWED_MOVED).then_some(shown).flatten().and_then(|s| {
                (s.address != address && same_but_place(&s.key, &s.view, &new_key, desc)).then(|| {
                    r.entries.get(&s.address).is_some_and(|e| showing.is_some_and(|(_, o)| Arc::ptr_eq(o, &e.hosted)))
                })
            });
            MakingSeen {
                handle,
                before_sub: copy_before(&new),
                moved,
                before: if own { crate::texlevels::BEFORE_OWN } else { crate::texlevels::BEFORE_COPIED },
                address,
                first: crate::resource::first_mip(desc),
                key: new_key,
                old_address: shown.map(|s| s.address),
            }
        };
        #[cfg(not(feature = "diagnostics"))]
        let diag = ();
        let early = if class == SHOWED_SAME { None } else { exposure(&new) };
        let keep = early.is_some() && matches!(class, SHOWED_IN_PLACE | SHOWED_MOVED | SHOWED_NOTHING);
        if !keep {
            r.show(handle, view, &texture);
        }
        (texture, Ok((new, class, early, keep, diag)))
    });
    let mut held = if HOLDING.load(Relaxed) > 0 { Some(held()) } else { None };
    let (new, class, early, keep, diag) = match found {
        Ok(found) => found,
        Err(released) => {
            if let Some(h) = held.as_mut().and_then(|h| h.remove(&handle)) {
                HOLDING.fetch_sub(1, Relaxed);
                h.given_up(GAVE_UP_NO_TEXTURE);
            }
            if released {
                add(LINGER_KEPT, 1);
                return Hold::Keep;
            }
            return Hold::Make(None, texture);
        }
    };
    if keep {
        let held = held.get_or_insert_with(self::held);
        match held.get_mut(&handle) {
            Some(h) => {
                if !Arc::ptr_eq(&h.hosted, &new) {
                    add(HELD_NEWER, 1);
                }
                (h.key, h.hosted, h.due) = (key, new, false);
                h.nothing &= class == SHOWED_NOTHING;
            }
            None => {
                held.insert(
                    handle,
                    Held {
                        key,
                        hosted: new,
                        started: crate::host::started(),
                        frame: crate::frame::current(),
                        due: false,
                        nothing: class == SHOWED_NOTHING,
                    },
                );
                HOLDING.fetch_add(1, Relaxed);
                exposed(class, early);
                #[cfg(feature = "diagnostics")]
                if early == Some(false) {
                    let in_flight = crate::texlevels::in_flight(handle, diag.before_sub);
                    crate::texlevels::exposed(class, true, diag.moved, 0, in_flight, String::new);
                }
            }
        }
        if for_draw {
            add(HELD_BINDS, 1);
        }
        return Hold::Keep;
    }
    if let Some(h) = held.as_mut().and_then(|h| h.remove(&handle)) {
        HOLDING.fetch_sub(1, Relaxed);
        match class {
            SHOWED_IN_PLACE | SHOWED_MOVED => h.flipped(),
            SHOWED_NOTHING if h.nothing => h.flipped(),
            SHOWED_NOTHING => h.given_up(GAVE_UP_NOTHING),
            SHOWED_SAME => h.flipped(),
            _ => h.given_up(GAVE_UP_OTHER),
        }
    }
    Hold::Make(Some(Making { class, early, diag }), texture)
}

fn same_texture(old_key: &[u32; 14], old: &[u32; 10], new_key: &[u32; 14], new: &[u32; 16]) -> bool {
    let dimension = new[1];
    if old[0] != new[0] || old[1] != dimension || !matches!(dimension, 4 | 5 | 8 | 9 | 10) {
        return false;
    }
    if matches!(dimension, 5 | 10) && (old[6], old[7]) != (new[6], new[7]) {
        return false;
    }
    if [0, 2, 3, 8, 9, 10, 11, 12].iter().any(|&i| old_key[i] != new_key[i]) || old_key[7] & 0xFFFF != new_key[7] & 0xFFFF {
        return false;
    }
    if old_key == new_key {
        return crate::resource::first_mip(old) != crate::resource::first_mip(new);
    }
    let (old_levels, new_levels) = (old_key[7] >> 16, new_key[7] >> 16);
    let (big, small, shift) = if old_levels > new_levels {
        (old_key, new_key, old_levels - new_levels)
    } else {
        (new_key, old_key, new_levels.saturating_sub(old_levels))
    };
    (1..16).contains(&shift)
        && big[5] == 0
        && small[5] == 0
        && (big[4] >> shift).max(1) == small[4]
        && (big[6] >> shift).max(1) == small[6]
}

pub(crate) fn due() -> Vec<u64> {
    let mut due = Vec::new();
    if HOLDING.load(Relaxed) > 0 {
        let mut held = held();
        due.extend(held.iter_mut().filter(|(_, h)| h.hosted.left.load(Relaxed) || h.hosted.copied_before_any_reader()).map(
            |(&handle, h)| {
                h.due = true;
                handle
            },
        ));
    }
    due
}

static LINGER: Mutex<Vec<(u64, u64, u64, Arc<Hosted>)>> = Mutex::new(Vec::new());
static LINGERING: AtomicU64 = AtomicU64::new(0);

pub(crate) const LINGER_FRAMES: u64 = 2;

pub(crate) fn linger(handle: u64, hosted: Arc<Hosted>, number: u64) {
    add(LINGER_BEGUN, 1);
    LINGER.lock().unwrap_or_else(|e| e.into_inner()).push((number, crate::frame::current(), handle, hosted));
    LINGERING.fetch_add(1, Relaxed);
}

pub(crate) fn lingered(finished: u64) -> Vec<(u64, Arc<Hosted>)> {
    if LINGERING.load(Relaxed) == 0 {
        return Vec::new();
    }
    let frame = crate::frame::current();
    let holding = (HOLDING.load(Relaxed) > 0).then(held);
    let mut over = Vec::new();
    {
        let mut all = LINGER.lock().unwrap_or_else(|e| e.into_inner());
        let freed_holding = (FREED_COUNT.load(Relaxed) > 0).then(freed);
        let freed_held = |handle: &u64| freed_holding.as_ref().is_some_and(|f| f.contains_key(handle));
        let mut i = 0;
        while i < all.len() {
            let (number, since, handle, _) = &all[i];
            if *number <= finished
                && since + LINGER_FRAMES <= frame
                && !holding.as_ref().is_some_and(|h| h.contains_key(handle))
                && !freed_held(handle)
            {
                let (_, _, handle, hosted) = all.swap_remove(i);
                over.push((handle, hosted));
            } else {
                i += 1;
            }
        }
    }
    drop(holding);
    if over.is_empty() {
        return over;
    }
    LINGERING.fetch_sub(over.len() as u64, Relaxed);
    with_registry(|r| {
        over.retain(|(handle, hosted)| {
            if r.lingering.get(handle).is_some_and(|(_, h)| Arc::ptr_eq(h, hosted)) {
                r.lingering.remove(handle);
            }
            !r.by_handle.contains_key(handle)
        });
    });
    over
}

pub(crate) fn linger_over(handle: u64) -> bool {
    with_registry(|r| {
        !r.by_handle.contains_key(&handle)
            && !(HOLDING.load(Relaxed) > 0 && held().contains_key(&handle))
            && !(FREED_COUNT.load(Relaxed) > 0 && freed().contains_key(&handle))
    })
}

pub(crate) fn record_as_made(handle: u64) {
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().remove(&handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_REVERTED);
    }
}

pub(crate) fn tried(handle: u64) {
    let mut held = held();
    if held.get(&handle).is_some_and(|h| h.due)
        && let Some(h) = held.remove(&handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_NOT_MADE);
    }
}

pub(crate) fn flips_took(_us: u64) {
    add(FLIP_US, _us);
}

pub(crate) fn released(start: usize, len: usize) {
    let _ = release(start as u64, len as u64, RELEASES);
}

pub fn unmapped(at: usize, len: usize) {
    let _ = release(at as u64, len as u64, UNMAPS);
}

pub(crate) fn slot_freed(handle: u64) {
    let began = crate::host::started();
    let frame = crate::frame::current();
    let showed = with_registry(|r| {
        r.written.remove(&handle);
        let lingering = r.lingering.get(&handle).map(|(_, hosted)| hosted.clone());
        let shows = r.by_handle.get(&handle).and_then(|s| {
            let slots = r.by_address.get(&s.address)?;
            slots.iter().find(|(h, _)| *h == handle).map(|(_, hosted)| hosted.clone())
        });
        r.forget_slot(handle);
        if let Some(hosted) = &shows {
            with_queue(|q| q.unbind.push((handle, hosted.clone())));
        }
        let showed = shows.or(lingering);
        let mut freed = freed();
        if freed.contains_key(&handle) {
            add(FREED_RENEWED, 1);
        } else if let Some(hosted) = &showed {
            freed.insert(handle, Freed { began, frame, showed: hosted.clone() });
            FREED_COUNT.fetch_add(1, Relaxed);
            add(FREED_BEGUN, 1);
        }
        showed.is_some()
    });
    if showed {
        add(FREED_SHOWING, 1);
    }
    if HOLDING.load(Relaxed) > 0
        && let Some(h) = held().remove(&handle)
    {
        HOLDING.fetch_sub(1, Relaxed);
        h.given_up(GAVE_UP_OTHER_VIEW);
        add(FREED_HELD, 1);
    }
}

pub(crate) fn slot_returning(handle: u64) {
    if FREED_COUNT.load(Relaxed) == 0 {
        return;
    }
    let Some(f) = freed().remove(&handle) else { return };
    FREED_COUNT.fetch_sub(1, Relaxed);
    add(FREED_ENDED, 1);
    #[cfg(feature = "diagnostics")]
    {
        let subs = crate::host::started().saturating_sub(f.began);
        let frames = crate::frame::current().saturating_sub(f.frame);
        add(FREED_SUBMISSIONS, subs);
        add(FREED_FRAMES, frames);
        FREED_MOST[0].fetch_max(subs, Relaxed);
        FREED_MOST[1].fetch_max(frames, Relaxed);
    }
    crate::descriptor::mirror_now(handle);
    drop(f);
}

struct Freed {
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    began: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    frame: u64,
    #[allow(dead_code)]
    showed: Arc<Hosted>,
}

static FREED: Mutex<BTreeMap<u64, Freed>> = Mutex::new(BTreeMap::new());
static FREED_COUNT: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static FREED_MOST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn freed() -> std::sync::MutexGuard<'static, BTreeMap<u64, Freed>> {
    FREED.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn freed_held(handle: u64, view: Option<&View>, for_draw: bool) -> bool {
    if FREED_COUNT.load(Relaxed) == 0 {
        return false;
    }
    let mut all = freed();
    if !all.contains_key(&handle) {
        return false;
    }
    if view.is_some() {
        all.remove(&handle);
        FREED_COUNT.fetch_sub(1, Relaxed);
        add(FREED_WRITTEN, 1);
        return false;
    }
    if for_draw {
        add(FREED_BINDS, 1);
    }
    true
}

pub(crate) fn handle_released(handle: u64) {
    let _ = release(handle, 1, HANDLE_RELEASES);
}

pub(crate) fn handle_shows(handle: u64, key: [u32; 14], first: u32, shape: Arc<Shape>, hosted: Arc<Hosted>) {
    let serial = SERIAL.fetch_add(1, Relaxed);
    let frame = crate::frame::current();
    let replaced = with_registry(|r| {
        let waits = hosted.sent.load(Relaxed) == 0 && r.entries.contains_key(&handle);
        hosted.enter();
        let entry = Entry {
            key,
            first,
            serial,
            kind: LEVELS,
            shape,
            hosted,
            hash: None,
            frame,
            #[cfg(feature = "diagnostics")]
            chain: Default::default(),
        };
        if waits {
            r.waiting.entry(handle).or_default().push(entry);
            add(HANDLE_WAITED, 1);
            return false;
        }
        if let Some(old) = r.insert_entry(handle, entry) {
            old.hosted.leave();
        }
        if let Some(passed) = r.waiting.remove(&handle) {
            add(HANDLE_PASSED, passed.len() as u64);
            for e in passed {
                e.hosted.leave();
            }
        }
        true
    });
    if replaced {
        told(handle);
    }
}

pub(crate) fn handle_sent(handle: u64, hosted: &Arc<Hosted>) {
    let made = with_registry(|r| {
        let Some(waiting) = r.waiting.get_mut(&handle) else { return false };
        let Some(at) = waiting.iter().position(|e| Arc::ptr_eq(&e.hosted, hosted)) else { return false };
        let mut ahead: Vec<Entry> = waiting.drain(..=at).collect();
        if waiting.is_empty() {
            r.waiting.remove(&handle);
        }
        let Some(entry) = ahead.pop() else { return false };
        add(HANDLE_PASSED, ahead.len() as u64);
        for e in ahead {
            e.hosted.leave();
        }
        let Some(old) = r.replace_existing_entry(handle, entry) else {
            return false;
        };
        old.hosted.leave();
        add(HANDLE_SENT, 1);
        true
    });
    if made {
        told(handle);
    }
}

fn collect_slots_showing<T>(
    addresses: &[u64],
    by_address: &BTreeMap<u64, Vec<(u64, T)>>,
) -> Vec<u64> {
    let mut seen_addrs = crate::host::FastSet::default();
    let mut seen_slots = crate::host::FastSet::default();
    let mut out = Vec::new();
    for &address in addresses {
        if !seen_addrs.insert(address) {
            continue;
        }
        if let Some(entries) = by_address.get(&address) {
            for &(slot, _) in entries {
                if seen_slots.insert(slot) {
                    out.push(slot);
                }
            }
        }
    }
    out
}

pub(crate) fn slots_showing_batch(addresses: &[u64]) -> Vec<u64> {
    if addresses.is_empty() {
        return Vec::new();
    }
    with_registry(|r| collect_slots_showing(addresses, &r.by_address))
}

pub(crate) fn upload_memory(len: u64) -> Option<(ID3D12Resource, u64, *mut u8)> {
    upload_then(len, |_| true, |_, cut| cut)
}

fn release(start: u64, len: u64, why: usize) -> u64 {
    if len == 0 {
        return 0;
    }
    add(why, 1);
    let end = start.saturating_add(len);
    crate::descriptor::stage::left(start, end);
    with_registry(|r| {
        let gone: Vec<u64> = r.entries.range(start..end).map(|(a, _)| *a).collect();
        for a in &gone {
            r.remove_entry(*a);
            told(*a);
        }
        add(REMOVED, gone.len() as u64);
        if r.entries.range(..start).next_back().is_some_and(|(a, e)| e.shape.meets(*a, start, end)) {
            add(OVERLAP_LEFT, 1);
        }
        let addresses: Vec<u64> = r.by_address.range(start..end).map(|(a, _)| *a).collect();
        let mut unbind = Vec::new();
        for a in addresses {
            for (handle, hosted) in r.by_address.remove(&a).unwrap_or_default() {
                if let Some(shown) = r.by_handle.remove(&handle) {
                    r.lingering.insert(handle, (shown, hosted.clone()));
                }
                unbind.push((handle, hosted));
            }
        }
        with_queue(|q| {
            let mut freed = 0;
            for p in q.uploads.iter().filter(|p| (start..end).contains(&p.late.address)) {
                let Some(bytes) = drop_for_release(&p.late.state, &p.late.settled) else { continue };
                freed += bytes;
                add(DROPPED, 1);
            }
            q.bytes = q.bytes.saturating_sub(freed);
            q.unbind.extend(unbind);
        });
        gone.len() as u64
    })
}

pub(crate) fn ours(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    for from in [Some(at), crate::streamed::alias(at)].into_iter().flatten() {
        let (start, end) = (from as u64, (from as u64).saturating_add(len as u64));
        with_registry(|r| {
            let hit = r.meeting(start, end);
            if hit.is_empty() {
                return;
            }
            with_queue(|q| {
                for a in hit {
                    let Some(e) = r.entries.get(&a) else { continue };
                    add(OWN_WRITES, 1);
                    #[cfg(feature = "diagnostics")]
                    follow(
                        OWN_WRITE,
                        (a, e.serial),
                        None,
                        crate::frame::current(),
                        format!("write {start:#x}+{:#x}", end - start),
                    );
                    e.hosted.queued.fetch_add(1, Relaxed);
                    q.uploads.push(Pending {
                        late: Late::new(e.hosted.clone(), e.shape.clone(), a),
                        frame: crate::frame::current(),
                    });
                }
            });
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoSkip {
    NoTextures,
    NotPlaying,
    SetIndex,
}

pub fn video_skipped(why: VideoSkip) {
    add(
        match why {
            VideoSkip::NoTextures => VIDEO_SKIP_NO_TEXTURES,
            VideoSkip::NotPlaying => VIDEO_SKIP_NOT_PLAYING,
            VideoSkip::SetIndex => VIDEO_SKIP_SET,
        },
        1,
    );
}

pub(crate) struct ObjectUpload {
    pub(crate) host: Arc<crate::resource::HostTexture>,
    pub(crate) buffer: ID3D12Resource,
    pub(crate) copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    pub(crate) at: u64,
    pub(crate) len: u64,
    pub(crate) lease: Option<crate::carduploads::Lease>,
}
unsafe impl Send for ObjectUpload {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
enum Fill {
    #[default]
    Made,
    Unmap,
    Video { plane: u32, set: u32 },
}

#[derive(Default)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
struct Filled {
    fill: Fill,
    told: bool,
    from: u32,
    runs: Vec<(u64, u64)>,
    events: u64,
    size: usize,
    hash: Option<blake3::Hash>,
    frame: u64,
    checked: u64,
}

struct Fed {
    host: std::sync::Weak<crate::resource::HostTexture>,
    layout: leila_formats::texture::Layout,
    footprints: Vec<(u32, Arc<Footprints>)>,
}

#[derive(Default)]
struct Open {
    maps: Vec<u64>,
    written: bool,
    stated: bool,
}

impl Open {
    fn recent(&self, frame: u64) -> bool {
        self.maps.last().is_some_and(|&f| f + KEPT_OPEN >= frame)
    }
}

const KEPT_OPEN: u64 = 2;

#[derive(Default)]
struct Objects {
    filled: BTreeMap<u64, Filled>,
    fed: crate::host::FastMap<usize, Fed>,
    open: crate::host::FastMap<usize, Open>,
    last_set: crate::host::FastMap<usize, u32>,
    #[cfg(feature = "diagnostics")]
    seen: crate::host::FastMap<usize, Seen>,
}

static OBJECTS: Mutex<Option<Objects>> = Mutex::new(None);

fn with_objects<R>(f: impl FnOnce(&mut Objects) -> R) -> R {
    let mut g = OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Objects::default))
}

static ANY_FED: AtomicBool = AtomicBool::new(false);

const READ_LOCK: u8 = 1;

thread_local! {
    static UNLOCKING: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

pub fn unlocking(mode: Option<u8>) {
    UNLOCKING.set(mode.unwrap_or(0));
}

#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Seen {
    creation: Option<crate::resource::Creation>,
    chain: [u64; crate::writers::DEPTH],
    maps: u64,
    unmaps: [u64; 3],
    fills: u64,
    filled: u64,
    missing: u64,
}

#[cfg(feature = "diagnostics")]
pub(crate) fn seen(resource: crate::object::This) -> String {
    let frame = crate::frame::current();
    with_objects(|o| match o.seen.get(&(resource as usize)) {
        None => "nothing seen of it".into(),
        Some(s) => format!(
            "created {} (the title's return chain {}), maps {} ({} open), unmaps of a read lock {}, of a lock that \
             may write {}, with no lock mode {}, uploads at its events {} (the last {} frames ago)",
            s.creation.map_or("before the texture events", |c| c.name()),
            crate::writers::chain_text(&s.chain),
            s.maps,
            o.open.get(&(resource as usize)).map_or(0, |e| e.maps.len()),
            s.unmaps[0],
            s.unmaps[1],
            s.unmaps[2],
            s.fills,
            if s.fills > 0 { frame.saturating_sub(s.filled) } else { 0 },
        ),
    })
}

pub(crate) fn object_created(resource: crate::object::This, kind: crate::resource::Creation) {
    if crate::resource::title_fills(resource) {
        add(OBJECT_CREATED + kind.index(), 1);
    }
    if kind != crate::resource::Creation::PlacedView {
        if let Some((memory, _)) = crate::resource::texture_memory(resource) {
            with_objects(|o| {
                o.filled.remove(&(memory as u64));
            });
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let chain = crate::writers::title_chain();
        with_objects(|o| {
            o.seen.insert(resource as usize, Seen { creation: Some(kind), chain, ..Seen::default() });
        });
    }
}

pub(crate) fn object_released(resource: crate::object::This) {
    with_objects(|o| {
        let key = resource as usize;
        o.fed.remove(&key);
        o.open.remove(&key);
        #[cfg(feature = "diagnostics")]
        o.seen.remove(&key);
    });
}

pub(crate) fn object_mapped(resource: crate::object::This) {
    let frame = crate::frame::current();
    with_objects(|o| {
        o.open.entry(resource as usize).or_default().maps.push(frame);
        #[cfg(feature = "diagnostics")]
        if let Some(s) = o.seen.get_mut(&(resource as usize)) {
            s.maps += 1;
        }
    });
}

pub(crate) fn object_unmapped(resource: crate::object::This) {
    let mode = UNLOCKING.get();
    let flagged = !crate::resource::title_fills(resource);
    let wrote = crate::texture::host_wrote(resource as usize);
    let host_side = flagged || wrote;
    add(UNMAPS_SEEN, 1);
    match mode {
        0 => add(UNMAP_NO_MODE + usize::from(host_side), 1),
        READ_LOCK => add(UNMAP_READ, 1),
        _ => {}
    }
    let written = mode != READ_LOCK;
    let stated = mode != 0 && mode != READ_LOCK;
    let frame = crate::frame::current();
    let last = with_objects(|o| {
        #[cfg(feature = "diagnostics")]
        if let Some(s) = o.seen.get_mut(&(resource as usize)) {
            s.unmaps[match mode {
                READ_LOCK => 0,
                0 => 2,
                _ => 1,
            }] += 1;
        }
        let key = resource as usize;
        match o.open.get_mut(&key) {
            None => Some((written, stated)),
            Some(e) => {
                e.maps.pop();
                e.written |= written;
                e.stated |= stated;
                let w = (e.written, e.stated);
                if e.maps.is_empty() {
                    o.open.remove(&key);
                    Some(w)
                } else if w.0 && !e.recent(frame) {
                    add(UNMAP_KEPT_OPEN, 1);
                    e.written = false;
                    e.stated = false;
                    Some(w)
                } else {
                    None
                }
            }
        }
    });
    let Some((written, stated)) = last else {
        add(UNMAP_NOT_LAST, 1);
        return;
    };
    if !written {
        return;
    }
    if host_side {
        add(UNMAP_HOST, 1);
        if stated {
            lock_written(resource, mode, flagged, wrote);
        }
        return;
    }
    if !crate::resource::evented(resource) {
        add(UNMAP_NOT_EVENTED, 1);
        return;
    }
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else { return };
    add(UNMAPS_WRITTEN, 1);
    let address = memory as u64;
    let found = if crate::resource::addressed(resource) {
        crate::resource::textures_at(address)
    } else {
        vec![crate::resource::AtAddress {
            resource,
            placed: false,
            desc,
            host: crate::resource::host_copy_made(resource),
        }]
    };
    if feed(address, found, Fill::Unmap, &UNMAP_COUNTS, 0) == 0 {
        add(UNMAP_NO_HOST, 1);
    }
}

fn lock_written(resource: crate::object::This, mode: u8, flagged: bool, wrote: bool) {
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else { return };
    if let Some(why) = crate::resource::lock_excluded(resource) {
        add(LOCK_EXCLUDED, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            tracing::debug!(
                resource = ?resource,
                shape = %crate::resource::shape(resource),
                mode,
                "texture events: a lock wrote a {why} texture the host writes; not uploaded (left out by design)"
            );
        }
        return;
    }
    let first = crate::resource::follow_locks(resource);
    let address = memory as u64;
    with_objects(|o| {
        let p = o.filled.entry(address).or_default();
        p.fill = Fill::Unmap;
        p.told = true;
    });
    let host = crate::resource::host_copy_made(resource);
    if wrote {
        add(LOCK_OF_HOST_WROTE, 1);
    }
    #[cfg(feature = "diagnostics")]
    let list_wrote = host.as_ref().is_some_and(|h| h.take_list_write());
    #[cfg(not(feature = "diagnostics"))]
    let list_wrote = false;
    if first {
        static NAMED: AtomicU64 = AtomicU64::new(0);
        if NAMED.fetch_add(1, Relaxed) < 64 {
            #[cfg(feature = "diagnostics")]
            let seen = seen(resource);
            #[cfg(not(feature = "diagnostics"))]
            let seen = "(its creation chain: diagnostics builds)";
            tracing::debug!(
                resource = ?resource,
                at = format_args!("{address:#x}"),
                shape = %crate::resource::shape(resource),
                condition = match (flagged, wrote) {
                    (true, true) => "its flags (target or unordered access) and a host copy or resolve into it",
                    (true, false) => "its flags (target or unordered access)",
                    _ => "a host copy or resolve into it (host_wrote)",
                },
                mode,
                host_copy = %host.as_ref().map_or_else(
                    || "none yet (its making fills it)".to_string(),
                    |h| format!("made, in host layouts {:?}", h.layouts())
                ),
                seen = %seen,
                "texture events: the first lock that writes a texture the host writes or wrote: its lock writes go into \
                 its host copy from now on"
            );
        }
    }
    if list_wrote {
        add(LOCK_GPU_WROTE, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            tracing::warn!(
                resource = ?resource,
                shape = %crate::resource::shape(resource),
                host_wrote = wrote,
                mode,
                "texture events: a lock wrote a texture a list recorded in a write state since its last upload at a \
                 lock (or since its host copy was made): what a GPU writer left where the lock did not write is \
                 replaced by title memory's bytes"
            );
        }
    }
    let Some(host) = host else {
        add(LOCK_NO_HOST, 1);
        return;
    };
    let t = crate::resource::AtAddress { resource, placed: false, desc, host: Some(host) };
    feed(address, vec![t], Fill::Unmap, &LOCK_COUNTS, 0);
}

pub fn zeroed(resource: usize) -> Result<u64, &'static str> {
    const WRITE_LOCK: u8 = 2;
    let this = resource as crate::object::This;
    if !crate::resource::is_resource(this) {
        return Err("the texture's resource object is not one of the layer's");
    }
    if crate::resource::lock_excluded(this).is_some() {
        return Err("a depth or multisampled texture");
    }
    let Some((memory, desc)) = crate::resource::texture_memory(this) else {
        return Err("the resource object is no texture, or one at a handle");
    };
    let size = crate::resource::texture_layout(&desc).map_or(0, |t| t.size);
    if memory.is_null() || size == 0 {
        return Err("no console memory or layout");
    }
    unsafe { std::ptr::write_bytes(memory.cast_mut(), 0, size as usize) };
    let flagged = !crate::resource::title_fills(this);
    let wrote = crate::resource::host_wrote(this);
    lock_written(this, WRITE_LOCK, flagged, wrote);
    Ok(size)
}

pub(crate) fn object_made(resource: crate::object::This, host: &Arc<crate::resource::HostTexture>) {
    if crate::texture::host_wrote(resource as usize) {
        add(MADE_HOST_WROTE, 1);
        return;
    }
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else { return };
    let Some(from) = with_objects(|o| o.filled.get(&(memory as u64)).filter(|p| p.told).map(|p| p.from)) else {
        return;
    };
    let kind = crate::resource::creation(resource);
    add(OBJECT_MADE + kind.index(), 1);
    let t = crate::resource::AtAddress {
        resource,
        placed: kind == crate::resource::Creation::PlacedView,
        desc,
        host: Some(host.clone()),
    };
    feed(memory as u64, vec![t], Fill::Made, &MADE_COUNTS, from);
}

struct Counts {
    textures: usize,
    bytes: usize,
    left: usize,
    host_wrote: bool,
}

const VIDEO_COUNTS: Counts =
    Counts { textures: VIDEO_TEXTURES, bytes: VIDEO_BYTES, left: VIDEO_LEFT, host_wrote: false };
const UNMAP_COUNTS: Counts =
    Counts { textures: UNMAP_TEXTURES, bytes: UNMAP_BYTES, left: UNMAP_LEFT, host_wrote: false };
const MADE_COUNTS: Counts = Counts { textures: MADE_TEXTURES, bytes: MADE_BYTES, left: MADE_LEFT, host_wrote: false };
const LOCK_COUNTS: Counts = Counts { textures: LOCK_TEXTURES, bytes: LOCK_BYTES, left: LOCK_LEFT, host_wrote: true };

fn feed(address: u64, found: Vec<crate::resource::AtAddress>, fill: Fill, counts: &Counts, from: u32) -> usize {
    let mut unmade = Vec::new();
    let uploaded = feed_made(address, found, fill, counts, from, &mut unmade);
    for resource in unmade {
        if crate::resource::host_copy_stated(resource) {
            #[cfg(feature = "diagnostics")]
            crate::descriptor::MAKINGS[crate::descriptor::COPY_AT_STATEMENT].fetch_add(1, Relaxed);
        }
    }
    uploaded
}

fn feed_made(
    address: u64,
    found: Vec<crate::resource::AtAddress>,
    fill: Fill,
    counts: &Counts,
    from: u32,
    unmade: &mut Vec<crate::object::This>,
) -> usize {
    let mut jobs = Vec::with_capacity(found.len());
    for t in found {
        let kind = usize::from(!t.placed);
        let Some(host) = t.host else {
            add(counts.left + kind, 1);
            unmade.push(t.resource);
            continue;
        };
        if !counts.host_wrote && crate::texture::host_wrote(t.resource as usize)
            || t.placed && !crate::resource::evented(t.resource)
        {
            add(counts.left + kind, 1);
            continue;
        }
        let key = t.resource as usize;
        let known = with_objects(|o| {
            o.fed.get(&key).filter(|f| std::ptr::eq(f.host.as_ptr(), Arc::as_ptr(&host))).map(|f| f.layout.clone())
        });
        let layout = known.or_else(|| {
            let layout = crate::resource::texture_layout(&t.desc)?.planes.first()?.layout.clone();
            if layout.desc.swizzle.xor() {
                return None;
            }
            with_objects(|o| {
                o.fed.insert(key, Fed { host: Arc::downgrade(&host), layout: layout.clone(), footprints: Vec::new() })
            });
            Some(layout)
        });
        let Some(layout) = layout else {
            add(counts.left + kind, 1);
            continue;
        };
        if from >= layout.desc.mips {
            add(counts.left + kind, 1);
            continue;
        }
        let (first, runs) = match runs(&layout, from) {
            Some(r) => (from, r),
            None => (0, vec![(0, layout.size)]),
        };
        let cached = with_objects(|o| {
            o.fed.get(&key).and_then(|f| f.footprints.iter().find(|(at, _)| *at == first).map(|(_, f)| f.clone()))
        });
        let footprints = cached.or_else(|| {
            let f = Arc::new(footprints(&unsafe { host.texture.GetDesc() }, first, 0)?);
            with_objects(|o| {
                if let Some(fed) = o.fed.get_mut(&key) {
                    fed.footprints.push((first, f.clone()));
                }
            });
            Some(f)
        });
        let Some(footprints) = footprints else {
            add(counts.left + kind, 1);
            continue;
        };
        jobs.push((t.resource, kind, host, layout, footprints, runs));
    }
    if jobs.is_empty() {
        stated(address, fill, from);
        return 0;
    }
    let size = jobs.iter().map(|(_, _, _, layout, _, _)| layout.size as usize).max().unwrap_or(0);
    let runs = union(jobs.iter().flat_map(|(.., runs)| runs.iter().copied()).collect());
    let mut hash = None;
    let mut fed = Vec::with_capacity(jobs.len());
    let video = matches!(fill, Fill::Video { .. });
    let take = |tiled: &[u8]| {
        if check_on() {
            hash = Some(hash_runs(tiled, &runs));
        }
        for (resource, kind, host, layout, f, _) in jobs {
            let (cut, lease) = match crate::carduploads::cut(f.total) {
                Some(p) => (Some((p.buffer, p.offset, p.data)), Some(p.lease)),
                None => (upload_then(f.total, |_| true, |_, cut| cut), None),
            };
            let Some((buffer, offset, data)) = cut else {
                add(if host.fed() { EVENT_LOST } else { counts.left + kind }, 1);
                continue;
            };
            if !crate::texture::detile_into(&layout, &tiled[..layout.size as usize], data, &f.parts) {
                add(NOT_DETILED, 1);
                if host.fed() {
                    add(EVENT_LOST, 1);
                }
                continue;
            }
            let copies = f
                .parts
                .iter()
                .zip(&f.subresources)
                .map(|(p, &sub)| {
                    let mut footprint = p.footprint;
                    footprint.Offset += offset;
                    (sub, footprint)
                })
                .collect();
            add(counts.textures + kind, 1);
            add(counts.bytes + kind, f.total);
            if video {
                crate::traffic::add(crate::traffic::VIDEO_UP, f.total);
            }
            with_queue(|q| q.objects.push(ObjectUpload { host: host.clone(), buffer, copies, at: offset, len: f.total, lease }));
            fed.push((resource, host));
        }
    };
    if video {
        crate::traffic::add(crate::traffic::VIDEO_READ, runs.iter().map(|r| r.1).sum());
        if crate::traffic::same_on() {
            crate::traffic::seen(crate::traffic::PLANES, address as usize, size);
        }
    }
    let _missing = if video && video_direct() && plane_there(address, size) {
        VIDEO_MET[1].store(true, Relaxed);
        crate::traffic::add(crate::traffic::VIDEO_DIRECT, runs.iter().map(|r| r.1).sum());
        take(unsafe { std::slice::from_raw_parts(address as *const u8, size) });
        0
    } else {
        with_runs(address, size, &runs, Reader::Object, take).1
    };
    let uploaded = fed.len();
    if uploaded == 0 {
        stated(address, fill, from);
        return 0;
    }
    for (_resource, host) in fed {
        if !host.feed() {
            ANY_FED.store(true, Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        {
            let frame = crate::frame::current();
            with_objects(|o| {
                if let Some(s) = o.seen.get_mut(&(_resource as usize)) {
                    s.fills += 1;
                    s.filled = frame;
                    s.missing = _missing;
                }
            });
        }
    }
    let frame = crate::frame::current();
    with_objects(|o| {
        let p = o.filled.entry(address).or_default();
        p.fill = fill;
        p.told |= !matches!(fill, Fill::Made);
        p.from = from;
        p.runs = runs;
        p.events += 1;
        p.size = size;
        p.hash = hash;
        p.frame = frame;
        p.checked = 0;
    });
    uploaded
}

pub(crate) fn object_told(resource: crate::object::This) -> bool {
    crate::resource::texture_memory(resource)
        .is_some_and(|(memory, _)| with_objects(|o| o.filled.get(&(memory as u64)).is_some_and(|p| p.told)))
}

fn stated(address: u64, fill: Fill, from: u32) {
    if matches!(fill, Fill::Made) {
        return;
    }
    let frame = crate::frame::current();
    with_objects(|o| {
        let p = o.filled.entry(address).or_default();
        p.fill = fill;
        p.told = true;
        p.from = from;
        p.runs.clear();
        p.events += 1;
        p.size = 0;
        p.hash = None;
        p.frame = frame;
        p.checked = 0;
    });
}

pub fn video_written(windows: crate::streamed::Windows, player: usize, set: u32, planes: &[(u32, usize)]) {
    let _zone = leila_tracy::zone!("texture events: video planes written back");
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    add(VIDEO_WRITEBACKS, 1);
    if with_objects(|o| o.last_set.insert(player, set)) == Some(set) {
        add(VIDEO_SAME_SET, 1);
        crate::traffic::add(crate::traffic::VIDEO_AGAIN, 1);
    }
    crate::traffic::add(crate::traffic::VIDEO_BACKS, 1);
    for &(plane, at) in planes {
        let address = windows.bound(at) as u64;
        if crate::feed::clock_log() {
            say_plane(player, set, plane, address);
        }
        video_plane(address, at, plane, set);
    }
    #[cfg(feature = "diagnostics")]
    add(VIDEO_US, began.elapsed().as_micros() as u64);
}

fn video_direct() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_VIDEO_DIRECT");
        tracing::info!(on, "texture events: video planes detiled where they lie (LEILA_VIDEO_DIRECT)");
        on
    });
    configured != crate::flip::on(crate::flip::VIDEO_DIRECT)
}

fn plane_there(address: u64, size: usize) -> bool {
    size != 0 && crate::pager::in_arena(address as usize, size) && crate::texture::committed(address as *const u8, size)
}

static VIDEO_MET: [std::sync::atomic::AtomicBool; 3] = [const { std::sync::atomic::AtomicBool::new(false) }; 3];

pub(crate) fn flip_idle(arm: u64) -> Option<&'static str> {
    let [met, direct, left] = VIDEO_MET.each_ref().map(|m| m.load(Relaxed));
    video_idle(arm, met, direct, left)
}

fn video_idle(arm: u64, met: bool, direct: bool, left: bool) -> Option<&'static str> {
    use crate::flip::{NO_VIDEO, VIDEO_DIRECT};
    if arm & (VIDEO_DIRECT | NO_VIDEO) != 0 && !met {
        return Some("no video plane was written back");
    }
    if arm & VIDEO_DIRECT != 0 && !direct {
        return Some("no video plane with a host copy lay whole in the streaming arena");
    }
    if arm & NO_VIDEO != 0 && !left {
        return Some("no video plane had a picture on the card to keep");
    }
    None
}

fn say_plane(player: usize, set: u32, plane: u32, address: u64) {
    static SAID: Mutex<std::collections::BTreeSet<u64>> = Mutex::new(std::collections::BTreeSet::new());
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.len() >= 64 || !said.insert(address) {
            return;
        }
    }
    let found = crate::resource::textures_at(address);
    let layout = found
        .first()
        .and_then(|t| crate::resource::texture_layout(&t.desc)?.planes.first().map(|p| p.layout.clone()));
    let [width, height, element_bytes] =
        layout.as_ref().map_or([0; 3], |l| [l.desc.width, l.desc.height, l.desc.element_bytes]);
    tracing::info!(
        player = format_args!("{player:#x}"),
        set,
        plane,
        address = format_args!("{address:#x}"),
        width,
        height,
        element_bytes,
        bytes = layout.as_ref().map_or(0, |l| l.size),
        textures = found.len(),
        with_host_copy = found.iter().filter(|t| t.host.is_some()).count(),
        in_arena = crate::pager::in_arena(address as usize, 1),
        "texture events: a video's plane"
    );
}

fn video_plane(address: u64, at: usize, plane: u32, set: u32) {
    let found = crate::resource::textures_at(address);
    if found.is_empty() {
        add(VIDEO_NO_TEXTURE, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            tracing::warn!(
                window_b = format_args!("{address:#x}"),
                window_a = format_args!("{at:#x}"),
                plane,
                set,
                object_at_window_a = !crate::resource::textures_at(at as u64).is_empty(),
                "texture events: a video plane written back with no texture the title fills at its address"
            );
        }
        return;
    }
    if !VIDEO_MET[0].load(Relaxed) {
        VIDEO_MET[0].store(true, Relaxed);
    }
    if crate::flip::on(crate::flip::NO_VIDEO) && found.iter().all(|t| t.host.as_ref().is_some_and(|h| h.fed())) {
        VIDEO_MET[2].store(true, Relaxed);
        return;
    }
    if feed(address, found, Fill::Video { plane, set }, &VIDEO_COUNTS, 0) > 0 {
        add(VIDEO_PLANES, 1);
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn serves(resource: crate::object::This) -> bool {
    if !ANY_FED.load(Relaxed) || !crate::resource::host_copy_made(resource).is_some_and(|h| h.fed()) {
        return false;
    }
    add(SERVED, 1);
    if check_on() {
        fed_check(resource);
    }
    true
}

#[cfg(feature = "diagnostics")]
static CHANGED_ALL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

#[cfg(feature = "diagnostics")]
fn fed_check(resource: crate::object::This) {
    const OBJECT_BYTES: u64 = 64 << 20;
    static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
    static SPENT: AtomicU64 = AtomicU64::new(0);
    let Some((memory, _)) = crate::resource::texture_memory(resource) else { return };
    let address = memory as u64;
    let frame = crate::frame::current();
    if FRAME.swap(frame, Relaxed) != frame {
        SPENT.store(0, Relaxed);
    }
    let Some((size, runs, hash, events, fill)) = with_objects(|o| {
        if o.open.get(&(resource as usize)).is_some_and(|e| e.recent(frame)) {
            add(CHECK_MAPPED, 1);
            return None;
        }
        let p = o.filled.get_mut(&address)?;
        if p.checked == frame {
            return None;
        }
        let video = matches!(p.fill, Fill::Video { .. });
        if !video && SPENT.load(Relaxed) + p.size as u64 > OBJECT_BYTES {
            add(CHECK_OVER, 1);
            return None;
        }
        p.checked = frame;
        let runs = if p.runs.is_empty() { vec![(0, p.size as u64)] } else { p.runs.clone() };
        Some((p.size, runs, p.hash?, p.events, p.fill))
    }) else {
        return;
    };
    let video = matches!(fill, Fill::Video { .. });
    if !video {
        SPENT.fetch_add(size as u64, Relaxed);
    }
    let began = std::time::Instant::now();
    let (now, _) = with_runs(address, size, &runs, Reader::Check, |b| hash_runs(b, &runs));
    add(CHECK_BYTES, runs.iter().map(|r| r.1).sum());
    add(if video { VIDEO_CHECKED } else { OBJECT_CHECKED }, 1);
    if now != hash {
        let since = with_objects(|o| {
            let p = o.filled.get_mut(&address)?;
            (p.events == events).then(|| {
                p.hash = Some(now);
                frame.saturating_sub(p.frame)
            })
        });
        if let Some(since) = since {
            add(if video { VIDEO_CHANGED } else { OBJECT_CHANGED }, 1);
            CHANGED_ALL[usize::from(!video)].fetch_add(1, Relaxed);
            static SAID: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
            if SAID[usize::from(!video)].fetch_add(1, Relaxed) < 16 {
                match fill {
                    Fill::Video { plane, set } => tracing::warn!(
                        address = format_args!("{address:#x}"),
                        size,
                        plane,
                        set,
                        frames_since_event = since,
                        "texture events: a video plane changed after its event (its bytes at a use differ from those \
                         its last write-back uploaded, and no write-back came since)"
                    ),
                    _ => tracing::warn!(
                        address = format_args!("{address:#x}"),
                        size,
                        event = ?fill,
                        frames_since_event = since,
                        texture = %crate::resource::describe_at(address, Some(resource)),
                        "texture events: a texture object changed after its event (its bytes at a use differ from \
                         those its last event uploaded, and no event came since: a writer with no event)"
                    ),
                }
            }
        }
    }
    add(CHECK_US, began.elapsed().as_micros() as u64);
}

pub(crate) fn take_objects() -> Vec<ObjectUpload> {
    with_queue(|q| std::mem::take(&mut q.objects))
}

pub(crate) struct Upload {
    pub(crate) hosted: Arc<Hosted>,
    from: Option<(ID3D12Resource, u64, Arc<Shape>)>,
}
unsafe impl Send for Upload {}

impl Upload {
    pub(crate) fn buffer(&self) -> Option<ID3D12Resource> {
        self.from.as_ref().map(|(buffer, _, _)| buffer.clone())
    }

    pub(crate) fn copies(&self) -> Option<(&ID3D12Resource, Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>)> {
        let (buffer, offset, shape) = self.from.as_ref()?;
        let f = shape.footprints.get()?.as_ref()?;
        let copies = f
            .parts
            .iter()
            .zip(&f.subresources)
            .map(|(p, &sub)| {
                let mut footprint = p.footprint;
                footprint.Offset += offset;
                (sub, footprint)
            })
            .collect();
        Some((buffer, copies))
    }
}

pub(crate) struct Drained {
    pub(crate) unbind: Vec<(u64, Arc<Hosted>)>,
    pub(crate) uploads: Vec<Upload>,
    pub(crate) mirrors: Vec<u64>,
}

pub(crate) fn take() -> Option<Drained> {
    let _zone = leila_tracy::zone!("texture events: take for a submission");
    #[cfg(feature = "diagnostics")]
    {
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        let frame = crate::frame::current();
        if FRAME.swap(frame, Relaxed) != frame {
            settle(frame);
            check(frame);
            mips::frame();
        }
    }
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    let (pending, mirrors, unbind) = loop {
        let unread: Vec<Arc<Late>> = with_queue(|q| {
            let unread = |p: &&Pending| matches!(*p.late.state(), Bytes::Waiting | Bytes::Reading);
            q.uploads.iter().filter(unread).map(|p| p.late.clone()).collect()
        });
        for late in &unread {
            read_late(late, true);
        }
        let taken = with_queue(|q| {
            if q.uploads.iter().any(|p| matches!(*p.late.state(), Bytes::Waiting | Bytes::Reading)) {
                return None;
            }
            if q.uploads.is_empty() && q.mirrors.is_empty() && q.unbind.is_empty() {
                return Some(None);
            }
            q.taken();
            Some(Some((std::mem::take(&mut q.uploads), std::mem::take(&mut q.mirrors), std::mem::take(&mut q.unbind))))
        });
        match taken {
            Some(taken) => break taken?,
            None => continue,
        }
    };
    add(DRAINS, 1);
    let mut uploads = Vec::with_capacity(pending.len());
    #[cfg(feature = "diagnostics")]
    let now = crate::frame::current();
    for p in pending {
        let late = p.late;
        late.hosted.queued.fetch_sub(1, Relaxed);
        #[cfg(feature = "diagnostics")]
        waited(now.saturating_sub(p.frame), late.hosted.ready());
        let from = match std::mem::replace(&mut *late.state(), Bytes::Dropped) {
            Bytes::Read(Some((buffer, offset)), _) => Some((buffer, offset, late.shape.clone())),
            _ => None,
        };
        if let Some((_, _, shape)) = &from
            && let Some(Some(f)) = shape.footprints.get()
        {
            add(COPIES, f.parts.len() as u64);
        }
        uploads.push(Upload { hosted: late.hosted.clone(), from });
    }
    #[cfg(feature = "diagnostics")]
    add(DRAIN_US, began.elapsed().as_micros() as u64);
    Some(Drained { unbind, uploads, mirrors })
}

pub(crate) fn shader_read() -> D3D12_RESOURCE_STATES {
    rest_read()
}

fn rest_read() -> D3D12_RESOURCE_STATES {
    if crate::queues::async_compute() { D3D12_RESOURCE_STATE_COMMON } else { SHADER_READ }
}

const fn check_on() -> bool {
    cfg!(feature = "diagnostics")
}

#[cfg(feature = "diagnostics")]
fn check(frame: u64) {
    let _zone = leila_tracy::zone!("texture events: check");
    const CHECK_BYTES_A_FRAME: usize = 64 << 20;
    if !check_on() {
        return;
    }
    let batch: Vec<(u64, Arc<Shape>, blake3::Hash, u64)> = with_registry(|r| {
        let mut batch = Vec::new();
        let mut sum = 0;
        let cursor = r.cursor;
        let mut last = None;
        for (&a, e) in r.entries.range(cursor..).chain(r.entries.range(..cursor)) {
            if sum >= CHECK_BYTES_A_FRAME {
                break;
            }
            last = Some(a);
            if let Some(hash) = e.hash {
                sum += e.shape.size;
                batch.push((a, e.shape.clone(), hash, e.serial));
            }
        }
        r.cursor = last.map_or(0, |a| a + 1);
        batch
    });
    let began = std::time::Instant::now();
    for (address, shape, hash, serial) in batch {
        let (now, _) = with_runs(address, shape.size, &shape.runs, Reader::Check, |b| hash_runs(b, &shape.runs));
        add(CHECK_BYTES, shape.runs.iter().map(|r| r.1).sum());
        if now == hash {
            continue;
        }
        with_registry(|r| {
            if let Some(e) = r.entries.get_mut(&address)
                && e.serial == serial
            {
                e.hash = Some(now);
                let seen = format!("changed {} frames after its event", frame.saturating_sub(e.frame));
                follow(CHANGED, (address, serial), None, frame, seen);
            }
        });
    }
    add(CHECK_US, began.elapsed().as_micros() as u64);
}

#[cfg(feature = "diagnostics")]
const CHANGED: usize = 0;
#[cfg(feature = "diagnostics")]
const OVERLAP: usize = 1;
#[cfg(feature = "diagnostics")]
const OWN_WRITE: usize = 2;
#[cfg(feature = "diagnostics")]
const NOT_THERE: usize = 3;
#[cfg(feature = "diagnostics")]
const DOUBTS: usize = 4;

#[cfg(feature = "diagnostics")]
const WAIT: u64 = 120;

#[cfg(feature = "diagnostics")]
struct Doubt {
    kind: usize,
    entry: (u64, u64),
    other: Option<(u64, u64)>,
    found: u64,
    seen: String,
}

#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Doubts {
    open: Vec<Doubt>,
    known: std::collections::HashSet<(usize, (u64, u64), Option<(u64, u64)>)>,
}

#[cfg(feature = "diagnostics")]
static DOUBTED: Mutex<Option<Doubts>> = Mutex::new(None);

#[cfg(feature = "diagnostics")]
static FOLLOWED: [[AtomicU64; 7]; DOUBTS] = [const { [const { AtomicU64::new(0) }; 7] }; DOUBTS];
#[cfg(feature = "diagnostics")]
const FOUND: usize = 0;
#[cfg(feature = "diagnostics")]
const SUPERSEDED: usize = 1;
#[cfg(feature = "diagnostics")]
const LEFT: usize = 2;
#[cfg(feature = "diagnostics")]
const STANDING: usize = 3;
#[cfg(feature = "diagnostics")]
const UNFOLLOWED: usize = 4;
#[cfg(feature = "diagnostics")]
const LONGEST: usize = 5;
#[cfg(feature = "diagnostics")]
const TOOK: usize = 6;

#[cfg(feature = "diagnostics")]
const OPEN_BOUND: usize = 1 << 16;

#[cfg(feature = "diagnostics")]
fn follow(kind: usize, entry: (u64, u64), other: Option<(u64, u64)>, found: u64, seen: String) {
    let mut d = DOUBTED.lock().unwrap_or_else(|e| e.into_inner());
    let d = d.get_or_insert_with(Doubts::default);
    if !d.known.insert((kind, entry, other)) {
        return;
    }
    FOLLOWED[kind][FOUND].fetch_add(1, Relaxed);
    if d.open.len() >= OPEN_BOUND {
        d.known.remove(&(kind, entry, other));
        FOLLOWED[kind][UNFOLLOWED].fetch_add(1, Relaxed);
        return;
    }
    d.open.push(Doubt { kind, entry, other, found, seen });
}

#[cfg(feature = "diagnostics")]
fn settled(r: &Registry, (address, serial): (u64, u64)) -> Option<bool> {
    match r.entries.get(&address) {
        Some(e) if e.serial == serial => None,
        Some(_) => Some(true),
        None => Some(false),
    }
}

#[cfg(feature = "diagnostics")]
fn described(r: &Registry, address: u64, frame: u64) -> String {
    const KINDS: [&str; 4] = ["new address", "same address other levels", "same address another texture", "same texture again"];
    match r.entries.get(&address) {
        Some(e) => format!(
            "{address:#x}+{:#x} (read {:#x}) first level {} of {}, by a {} event {} frames ago (the title's return \
             chain {}), description {:x?}",
            e.shape.len,
            e.shape.size,
            e.first,
            e.shape.layout.desc.mips,
            KINDS[e.kind],
            frame.saturating_sub(e.frame),
            crate::writers::chain_text(&e.chain),
            e.key,
        ),
        None => format!("{address:#x} (no entry)"),
    }
}

#[cfg(feature = "diagnostics")]
fn settle(frame: u64) {
    let _zone = leila_tracy::zone!("texture events: settle");
    const SAID_BOUND: u64 = 32;
    static SAID: [AtomicU64; DOUBTS] = [const { AtomicU64::new(0) }; DOUBTS];
    let open = {
        let mut d = DOUBTED.lock().unwrap_or_else(|e| e.into_inner());
        match d.as_mut() {
            Some(d) if !d.open.is_empty() => std::mem::take(&mut d.open),
            _ => return,
        }
    };
    with_registry(|r| {
        let mut kept = Vec::with_capacity(open.len());
        let mut done = Vec::new();
        for doubt in open {
            let answer = match doubt.other {
                Some(other) if doubt.kind == OVERLAP => {
                    let range = |a: u64| r.entries.get(&a).map(|e| (a, a + e.shape.len.max(1)));
                    match (range(doubt.entry.0), range(other.0)) {
                        (Some(a), Some(b)) => (a.1 <= b.0 || b.1 <= a.0).then_some(true),
                        _ => Some(false),
                    }
                }
                _ => settled(r, doubt.entry),
            };
            let took = frame.saturating_sub(doubt.found);
            let count = &FOLLOWED[doubt.kind];
            match answer {
                Some(superseded) => {
                    count[if superseded { SUPERSEDED } else { LEFT }].fetch_add(1, Relaxed);
                    count[LONGEST].fetch_max(took, Relaxed);
                    count[TOOK].fetch_add(took, Relaxed);
                    done.push((doubt.kind, doubt.entry, doubt.other));
                }
                None if took >= WAIT => {
                    count[STANDING].fetch_add(1, Relaxed);
                    if SAID[doubt.kind].fetch_add(1, Relaxed) < SAID_BOUND {
                        let what = [
                            "an entry's bytes changed after its event and no later event came at its address (a class \
                             with no event)",
                            "an event named memory an entry of another start holds and neither has had a later event \
                             or left (a release with no event, or shown ranges that overlap)",
                            "a write of ours landed in an entry's range and it has had no later event (a level shown \
                             before its bytes, or a release with no event)",
                            "the levels an entry shows were not all there at its read and it has had no later event \
                             or release (zeros shown where the bytes were missing)",
                        ][doubt.kind];
                        tracing::warn!(
                            entry = %described(r, doubt.entry.0, frame),
                            other = %doubt.other.map_or(String::new(), |(a, _)| described(r, a, frame)),
                            seen = %doubt.seen,
                            frames_since_found = took,
                            "texture events: {what}, {WAIT} frames on"
                        );
                    }
                }
                None => kept.push(doubt),
            }
        }
        let mut d = DOUBTED.lock().unwrap_or_else(|e| e.into_inner());
        let d = d.get_or_insert_with(Doubts::default);
        for key in done {
            d.known.remove(&key);
        }
        kept.append(&mut d.open);
        d.open = kept;
    });
}

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
mod at {
    pub(super) const EVENTS: usize = 0;
    pub(super) const LEFT_HOST_WRITTEN: usize = 4;
    pub(super) const LEFT_CREATED: usize = 5;
    pub(super) const NO_LAYOUT: usize = 6;
    pub(super) const REFUSED: usize = 7;
    pub(super) const BYTES_AT_EVENT: usize = 8;
    pub(super) const BYTES_AT_DRAIN: usize = 9;
    pub(super) const DEFERRED: usize = 10;
    pub(super) const MISSING_READS: usize = 11;
    pub(super) const NOT_DETILED: usize = 12;
    pub(super) const DRAINS: usize = 13;
    pub(super) const COPIES: usize = 14;
    pub(super) const NO_TEXTURE_OTHER: usize = 15;
    pub(super) const NO_TEXTURE_NONE: usize = 16;
    pub(super) const CLAMPED: usize = 17;
    pub(super) const OVERLAPS: usize = 18;
    pub(super) const OWN_WRITES: usize = 19;
    pub(super) const RELEASES: usize = 20;
    pub(super) const UNMAPS: usize = 21;
    pub(super) const REMOVED: usize = 22;
    pub(super) const OVERLAP_LEFT: usize = 23;
    pub(super) const DROPPED: usize = 24;
    pub(super) const NULLED: usize = 25;
    pub(super) const CHECK_BYTES: usize = 26;
    pub(super) const EVENT_US: usize = 27;
    pub(super) const DRAIN_US: usize = 28;
    pub(super) const CHECK_US: usize = 29;
    pub(super) const NO_MEMORY: usize = 30;
    pub(super) const CREATION_NULL: usize = 34;
    pub(super) const HANDLE_RELEASES: usize = 35;
    pub(super) const VIDEO_WRITEBACKS: usize = 39;
    pub(super) const VIDEO_SAME_SET: usize = 40;
    pub(super) const VIDEO_PLANES: usize = 41;
    pub(super) const VIDEO_TEXTURES: usize = 42;
    pub(super) const VIDEO_BYTES: usize = 44;
    pub(super) const VIDEO_LEFT: usize = 46;
    pub(super) const VIDEO_NO_TEXTURE: usize = 48;
    pub(super) const VIDEO_SKIP_NO_TEXTURES: usize = 49;
    pub(super) const VIDEO_SKIP_NOT_PLAYING: usize = 50;
    pub(super) const VIDEO_SKIP_SET: usize = 51;
    pub(super) const SERVED: usize = 52;
    pub(super) const VIDEO_US: usize = 53;
    pub(super) const VIDEO_CHECKED: usize = 54;
    pub(super) const VIDEO_CHANGED: usize = 55;
    pub(super) const OBJECT_CREATED: usize = 56;
    pub(super) const OBJECT_MADE: usize = 60;
    pub(super) const MADE_TEXTURES: usize = 64;
    pub(super) const MADE_BYTES: usize = 66;
    pub(super) const MADE_LEFT: usize = 68;
    pub(super) const MADE_HOST_WROTE: usize = 70;
    pub(super) const UNMAPS_SEEN: usize = 71;
    pub(super) const UNMAP_READ: usize = 72;
    pub(super) const UNMAP_NO_MODE: usize = 73;
    pub(super) const UNMAP_NOT_LAST: usize = 75;
    pub(super) const UNMAP_HOST: usize = 76;
    pub(super) const UNMAP_NOT_EVENTED: usize = 77;
    pub(super) const UNMAPS_WRITTEN: usize = 78;
    pub(super) const UNMAP_NO_HOST: usize = 79;
    pub(super) const UNMAP_TEXTURES: usize = 80;
    pub(super) const UNMAP_BYTES: usize = 82;
    pub(super) const UNMAP_LEFT: usize = 84;
    pub(super) const OBJECT_CHECKED: usize = 86;
    pub(super) const OBJECT_CHANGED: usize = 87;
    pub(super) const CHECK_MAPPED: usize = 88;
    pub(super) const CHECK_OVER: usize = 89;
    pub(super) const UNMAP_KEPT_OPEN: usize = 90;
    pub(super) const EVENT_LOST: usize = 91;
    pub(super) const HANDLE_WAITED: usize = 92;
    pub(super) const HANDLE_SENT: usize = 93;
    pub(super) const HANDLE_PASSED: usize = 94;
    pub(super) const HANDLE_MADE_WAITING: usize = 95;
    pub(super) const VOLUME_SAME: usize = 96;
    pub(super) const LOCK_TEXTURES: usize = 107;
    pub(super) const LOCK_BYTES: usize = 109;
    pub(super) const LOCK_LEFT: usize = 111;
    pub(super) const LOCK_NO_HOST: usize = 113;
    pub(super) const LOCK_EXCLUDED: usize = 114;
    pub(super) const LOCK_OF_HOST_WROTE: usize = 115;
    pub(super) const LOCK_GPU_WROTE: usize = 116;
    pub(super) const SLOT_MADE: usize = 117;
    pub(super) const EXPOSED: usize = 123;
    pub(super) const IDLE: usize = 129;
    pub(super) const HELD_NEWER: usize = 135;
    pub(super) const FLIPS: usize = 136;
    pub(super) const HELD_SUBMISSIONS: usize = 137;
    pub(super) const HELD_FRAMES: usize = 138;
    pub(super) const GIVEN_UP: usize = 139;
    pub(super) const HELD_BINDS: usize = 145;
    pub(super) const FLIP_US: usize = 146;
    pub(super) const LINGER_BEGUN: usize = 155;
    pub(super) const LINGER_MADE: usize = 156;
    pub(super) const LINGER_KEPT: usize = 158;
    pub(super) const UNREADABLE: usize = 147;
    pub(super) const MISSING_BYTES: usize = 151;
    pub(super) const READ_RELEASED: usize = 152;
    pub(super) const LATE_US: usize = 153;
    pub(super) const DRAIN_READ_US: usize = 154;
    pub(super) const FREED_SHOWING: usize = 159;
    pub(super) const FREED_HELD: usize = 160;
    pub(super) const FREED_BEGUN: usize = 161;
    pub(super) const FREED_RENEWED: usize = 162;
    pub(super) const FREED_ENDED: usize = 163;
    pub(super) const FREED_SUBMISSIONS: usize = 164;
    pub(super) const FREED_FRAMES: usize = 165;
    pub(super) const FREED_WRITTEN: usize = 166;
    pub(super) const FREED_BINDS: usize = 168;
    pub(super) const NULLED_NAMING: usize = 169;
    pub(super) const COUNTS: usize = 170;
}
use at::*;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

pub(crate) fn nulled() {
    add(NULLED, 1);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn nulled_naming(view: Option<&View>) {
    if let Some(view) = view
        && let View::Placed(false, _, desc) = view
        && crate::mips::is_handle(address(desc))
        && peek_ready(view).is_some()
    {
        add(NULLED_NAMING, 1);
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    mips::report(frames);
    waits_report(frames);
    crate::texlevels::report(frames);
    let c: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let per = |i: usize| c[i] as f64 / frames;
    let mb = |i: usize| c[i] as f64 / 1e6 / frames;
    let (entries, slots) = with_registry(|r| (r.entries.len(), r.by_handle.len()));
    let (waiting, mb_waiting) = with_queue(|q| (q.uploads.len(), q.bytes as f64 / 1e6));
    tracing::debug!(
        "  texture events per frame, placed views: new address {:.1}, same address other \
         levels {:.1}, same address another texture {:.1}, same texture again {:.1}; read and detiled {:.2} MB by the \
         texture thread in {:.2} ms, {:.2} MB by a drain in {:.2} ms ({:.1} uploads a drain reached first or over \
         the upload bound), {:.2} reads thrown away (their memory released meanwhile); {:.2} ms in events; left to \
         the texture object at their address: {:.1} of a texture the host writes, {:.1} of a resource object's memory; no \
         console layout {:.2}, host texture refused {:.2}, not detiled {:.2}; reads of pieces not all there: an entry's \
         by the texture thread {:.2}, by a drain {:.2}, a texture object's host copy's {:.2}, the check's {:.2}; entries read \
         with bytes of their shown levels not there {:.2}, {:.3} MB of them (zeros shown until a later event: \
         followed, the line \"texture events followed\"); views of no \
         memory (address 0: a mip slot's texture before its first levels), no entry, their slots null {:.2}",
        per(EVENTS + NEW),
        per(EVENTS + LEVELS),
        per(EVENTS + OTHER),
        per(EVENTS + AGAIN),
        mb(BYTES_AT_EVENT),
        c[LATE_US] as f64 / 1e3 / frames,
        mb(BYTES_AT_DRAIN),
        c[DRAIN_READ_US] as f64 / 1e3 / frames,
        per(DEFERRED),
        per(READ_RELEASED),
        c[EVENT_US] as f64 / 1e3 / frames,
        per(LEFT_HOST_WRITTEN),
        per(LEFT_CREATED),
        per(NO_LAYOUT),
        per(REFUSED),
        per(NOT_DETILED),
        per(UNREADABLE),
        per(UNREADABLE + 1),
        per(UNREADABLE + 2),
        per(UNREADABLE + 3),
        per(MISSING_READS),
        mb(MISSING_BYTES),
        per(NO_MEMORY),
    );
    tracing::debug!(
        "  texture events per frame: drains {:.2} ({:.1} subresource copies, {:.2} ms); records made with no host \
         texture: another description {:.1}, no entry {:.1} (expected 0 in a settled frame), a mip handle with no \
         texture yet (its creation view) {:.1} (null by design, not counted with them); views of another first level, clamped to the levels held \
         {:.1}; events naming memory an entry of another start holds {:.2}, writes of ours into an entry's range \
         {:.2} (each followed: the line \"texture events followed\")",
        per(DRAINS),
        per(COPIES),
        c[DRAIN_US] as f64 / 1e3 / frames,
        per(NO_TEXTURE_OTHER),
        per(NO_TEXTURE_NONE),
        per(CREATION_NULL),
        per(CLAMPED),
        per(OVERLAPS),
        per(OWN_WRITES),
    );
    let by = |at: usize, n: usize| (0..n).map(|i| format!("{:.1}", per(at + i))).collect::<Vec<_>>().join("/");
    let flips = c[FLIPS].max(1) as f64;
    let most = HELD_MOST.each_ref().map(|n| n.swap(0, Relaxed));
    tracing::debug!(
        "  texture events per frame, host slots made from a record of the registry (by what the slot showed: the \
         same texture/nothing/a texture, the record copied into the slot/another texture/the same texture in place, \
         at other levels or the same (dropped and loaded again)/at another address, at other levels or the same (a \
         fresh range's swap-in)): {}; of them and of the holds begun, written while a list that may run \
         before the new texture's copy was unfinished (the copy not sent, or sent behind a submission not finished: \
         a list could read the texture unfilled; the exposure without holds; the last two are held): {}; written \
         with the copy not sent and nothing running on the card (no list could read it early; the last two held all \
         the same): {}; holds begun again for a later texture {:.2}; \
         flips {:.1}, held for {:.1} submissions (the most {}) and {:.2} frames (the most {}) on average; binds that \
         found their slot held (the old texture shown, the record naming the new) {:.1}; given up: the slot made \
         null (its old texture released; made from its record then) {:.2}, its record copied or of another texture \
         now {:.2}, of a view not the registry's {:.2}, the texture left the registry {:.2}, its record written back \
         to the view shown {:.2}, nothing made at the drain {:.2} (expected 0); held now {}; {:.3} ms of the drain's \
         makings of due slots",
        by(SLOT_MADE, SHOWED),
        by(EXPOSED, SHOWED),
        by(IDLE, SHOWED),
        per(HELD_NEWER),
        per(FLIPS),
        c[HELD_SUBMISSIONS] as f64 / flips,
        most[0],
        c[HELD_FRAMES] as f64 / flips,
        most[1],
        per(HELD_BINDS),
        per(GIVEN_UP + GAVE_UP_NOTHING),
        per(GIVEN_UP + GAVE_UP_OTHER),
        per(GIVEN_UP + GAVE_UP_OTHER_VIEW),
        per(GIVEN_UP + GAVE_UP_NO_TEXTURE),
        per(GIVEN_UP + GAVE_UP_REVERTED),
        per(GIVEN_UP + GAVE_UP_NOT_MADE),
        HOLDING.load(Relaxed),
        c[FLIP_US] as f64 / 1e3 / frames,
    );
    let handles_waiting = with_registry(|r| r.waiting.values().map(Vec::len).sum::<usize>());
    tracing::debug!(
        "  texture events per frame, mip handles' textures exchanged before any drain sent them (waiting behind the \
         handle's entry, which makings show until the drain that sends them) {:.2}: made the entry by that drain \
         {:.2}, passed over for a later one {:.2}; makings judged on the entry while one waited {:.2}; waiting now \
         {handles_waiting}; makings of a volume's view judged the same texture at another residency {:.2}",
        per(HANDLE_WAITED),
        per(HANDLE_SENT),
        per(HANDLE_PASSED),
        per(HANDLE_MADE_WAITING),
        per(VOLUME_SAME),
    );
    tracing::debug!(
        "  texture events per frame, slots showing a texture whose memory the title released (the console's slot \
         names it until the title writes the slot): kept on it at the drain {:.2}; made from a record with a texture \
         while they showed it: at once (another texture) {:.2}, held on it until the new copy runs first (the same \
         texture) {:.2}; left on it by a record with no texture yet {:.2}; made null once the lists sent by then \
         had finished and two frames gone by {:.2}, of them with a record naming a mip handle the registry has a \
         texture for {:.2} (expected 0); showing one now {}",
        per(LINGER_BEGUN),
        per(LINGER_MADE),
        per(LINGER_MADE + 1),
        per(LINGER_KEPT),
        per(NULLED),
        per(NULLED_NAMING),
        LINGERING.load(Relaxed),
    );
    let ended = c[FREED_ENDED].max(1) as f64;
    let freed_most = FREED_MOST.each_ref().map(|n| n.swap(0, Relaxed));
    let freed_held_now = freed().len();
    tracing::debug!(
        "  texture events per frame, view slots the title freed while they showed a texture of the registry or a \
         released one (shown nothing of it from there on: the next record there is another view's) {:.2}; slots \
         freed while held on their old texture for a record (among the holds given up for a view not the \
         registry's) {:.2}; freed slots kept on what they showed until the title's pool has them back: begun \
         {:.2}, freed again while held {:.2} (expected 0), ended made null as the slot went back to the pool {:.2}, \
         held for {:.1} submissions (the most {}) and {:.2} frames (the most {}) on average; ended by a view \
         written there while held {:.2} (expected 0); binds that found their slot so held (the old texture shown) \
         {:.2}; held now {freed_held_now}",
        per(FREED_SHOWING),
        per(FREED_HELD),
        per(FREED_BEGUN),
        per(FREED_RENEWED),
        per(FREED_ENDED),
        c[FREED_SUBMISSIONS] as f64 / ended,
        freed_most[0],
        c[FREED_FRAMES] as f64 / ended,
        freed_most[1],
        per(FREED_WRITTEN),
        per(FREED_BINDS),
    );
    let three = |a: &[AtomicU64; 3]| format!("{}/{}/{}", a[0].load(Relaxed), a[1].load(Relaxed), a[2].load(Relaxed));
    let kinds = |a: &[AtomicU64; 4]| a.iter().map(|n| n.load(Relaxed).to_string()).collect::<Vec<_>>().join("/");
    let by_size = ALIVE_BY
        .iter()
        .map(|by| format!("{} ({:.0} MB)", by[0].load(Relaxed), by[1].load(Relaxed) as f64 / 1e6))
        .collect::<Vec<_>>()
        .join(", ");
    tracing::debug!(
        "  texture events per frame, releases: chunk releases {:.1}, pager unmaps {:.1}, mip handles released {:.1}; \
         entries removed by all {:.2}, entries meeting a released range from before it left {:.2}, queued uploads \
         dropped {:.2}, slots made null {:.2}; now {entries} entries (mip handles' among them), {slots} slots \
         showing entries, {} host textures alive ({:.1} MB; by what each takes of its heap, up to 16/32/64/128/256 \
         KiB/1/4 MiB/more: {by_size}), {waiting} uploads waiting ({mb_waiting:.1} MB); since \
         the start host textures made by new address/other levels/another texture/a mip handle {}, retired {}; made \
         by who needed them \
         first, the texture thread/a drain/a bind or copy making a slot {}, the host had no memory for {}, made with \
         another description than their footprints' {} (expected 0)",
        per(RELEASES),
        per(UNMAPS),
        per(HANDLE_RELEASES),
        per(REMOVED),
        per(OVERLAP_LEFT),
        per(DROPPED),
        per(NULLED),
        ALIVE[0].load(Relaxed),
        ALIVE[1].load(Relaxed) as f64 / 1e6,
        kinds(&MADE),
        kinds(&RETIRED),
        three(&MADE_BY),
        NOT_MADE.load(Relaxed),
        MADE_UNLIKE.load(Relaxed),
    );
    tracing::debug!(
        "  texture events per frame, video planes (tex_bink_writeback_frame_planes): write-backs {:.2}, of them of the \
         same set as the player's last {:.2}; planes uploaded {:.2}, into the textures placed views show {:.2} \
         ({:.2} MB) and into the title's own objects {:.2} ({:.2} MB), {:.2} ms in the write-backs; planes with no \
         texture at their address {:.2} (expected 0); textures at a plane not uploaded (no host copy yet, \
         no console layout, or written by the host): placed views' {:.2}, the title's objects' {:.2}; write-backs \
         that did nothing: no plane textures of its own (player+408) {:.2}, not playing (player+452) {:.2}, set \
         index past the sets {:.2}",
        per(VIDEO_WRITEBACKS),
        per(VIDEO_SAME_SET),
        per(VIDEO_PLANES),
        per(VIDEO_TEXTURES),
        mb(VIDEO_BYTES),
        per(VIDEO_TEXTURES + 1),
        mb(VIDEO_BYTES + 1),
        c[VIDEO_US] as f64 / 1e3 / frames,
        per(VIDEO_NO_TEXTURE),
        per(VIDEO_LEFT),
        per(VIDEO_LEFT + 1),
        per(VIDEO_SKIP_NO_TEXTURES),
        per(VIDEO_SKIP_NOT_PLAYING),
        per(VIDEO_SKIP_SET),
    );
    let four = |i: usize| format!("{:.2}/{:.2}/{:.2}/{:.2}", per(i), per(i + 1), per(i + 2), per(i + 3));
    tracing::debug!(
        "  texture events per frame, texture objects the title fills (created at an address/committed/in a \
         heap/for placed views at an object's memory): created {}; host copies made, filled from memory {} \
         ({:.2} into the title's objects, {:.2} MB; {:.2} for placed views, {:.2} MB; not filled: \
         the title's {:.2}, placed views' {:.2}; written by the host {:.2}); unmaps of textures {:.2}: of read \
         locks {:.2}, with no lock mode (not through tex_unlock) of title-filled textures {:.2} (taken as writes) \
         and of textures the host writes or wrote {:.2} (expected 0), not the last open map {:.2}; the last after \
         a lock that may write {:.2} (of them with older maps kept open {:.2}): of a texture the host writes or \
         wrote {:.2} (uploaded into its own host copy at the lock {:.2}, {:.2} MB; no host copy yet, its making \
         fills it {:.2}; not uploaded: no console layout or upload memory {:.2}, depth or multisampled {:.2}, no \
         lock mode stated: the count above; of them of a texture the host wrote by a copy {:.2}, of a texture a \
         list recorded in a write state since its last such upload {:.2}: a GPU writer's bytes the lock did not \
         write again are replaced), of one not \
         following events {:.2}, uploaded {:.2} into the title's objects ({:.2} MB) and {:.2} into the \
         textures placed views show ({:.2} MB), with no host copy (its making fills it) {:.2}; textures at its \
         memory not uploaded (no host copy yet: its making fills it; no console layout, written by the host, or \
         a texture for placed views that does not follow the object's events): the title's {:.2}, placed views' \
         {:.2}; uses of a texture served by its \
         events, video planes included {:.1}; events a fed texture missed \
         (no upload memory, not detiled) {:.2} (expected 0)",
        four(OBJECT_CREATED),
        four(OBJECT_MADE),
        per(MADE_TEXTURES + 1),
        mb(MADE_BYTES + 1),
        per(MADE_TEXTURES),
        mb(MADE_BYTES),
        per(MADE_LEFT + 1),
        per(MADE_LEFT),
        per(MADE_HOST_WROTE),
        per(UNMAPS_SEEN),
        per(UNMAP_READ),
        per(UNMAP_NO_MODE),
        per(UNMAP_NO_MODE + 1),
        per(UNMAP_NOT_LAST),
        per(UNMAPS_WRITTEN) + per(UNMAP_HOST) + per(UNMAP_NOT_EVENTED),
        per(UNMAP_KEPT_OPEN),
        per(UNMAP_HOST),
        per(LOCK_TEXTURES + 1),
        mb(LOCK_BYTES + 1),
        per(LOCK_NO_HOST),
        per(LOCK_LEFT + 1),
        per(LOCK_EXCLUDED),
        per(LOCK_OF_HOST_WROTE),
        per(LOCK_GPU_WROTE),
        per(UNMAP_NOT_EVENTED),
        per(UNMAP_TEXTURES + 1),
        mb(UNMAP_BYTES + 1),
        per(UNMAP_TEXTURES),
        mb(UNMAP_BYTES),
        per(UNMAP_NO_HOST),
        per(UNMAP_LEFT + 1),
        per(UNMAP_LEFT),
        per(SERVED),
        per(EVENT_LOST),
    );
    if check_on() {
        tracing::debug!(
            "  texture events checked per frame: {:.1} MB hashed again in {:.2} ms on the \
             submitting thread and at uses of fed textures (the check's own cost); video planes checked at a use \
             {:.2}, changed after their event {:.2} (expected 0; {} since the start, the first 16 named); other \
             texture objects checked at a use {:.2}, changed after their event {:.2} (expected 0: a writer with no \
             event; {} since the start, the first 16 named), not looked at with a map open {:.2}, over the bytes a \
             frame {:.2}",
            mb(CHECK_BYTES),
            c[CHECK_US] as f64 / 1e3 / frames,
            per(VIDEO_CHECKED),
            per(VIDEO_CHANGED),
            CHANGED_ALL[0].load(Relaxed),
            per(OBJECT_CHECKED),
            per(OBJECT_CHANGED),
            CHANGED_ALL[1].load(Relaxed),
            per(CHECK_MAPPED),
            per(CHECK_OVER),
        );
    }
    let f = |k: usize| {
        let n = |i: usize| FOLLOWED[k][i].load(Relaxed);
        let settled = n(SUPERSEDED) + n(LEFT);
        format!(
            "found {}, settled by a later event at the address {} or by a release {} (the longest after {} frames, \
             {:.1} on average), standing {} (expected 0), not followed {}",
            n(FOUND),
            n(SUPERSEDED),
            n(LEFT),
            n(LONGEST),
            if settled > 0 { n(TOOK) as f64 / settled as f64 } else { 0.0 },
            n(STANDING),
            n(UNFOLLOWED)
        )
    };
    let open = DOUBTED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |d| d.open.len());
    tracing::debug!(
        "  texture events followed since the start (an entry doubted is settled by a later event at its address or \
         by its release, or stands after {WAIT} frames; the first 32 standing of each kind are logged): bytes changed \
         after the event (the check) {}; events naming memory another entry holds (settled when the two ranges no \
         longer meet, or one entry left) {}; writes of ours into an entry \
         {}; shown levels not there at the entry's read (zeros shown until it is settled) {}; {open} followed now",
        f(CHANGED),
        f(OVERLAP),
        f(OWN_WRITE),
        f(NOT_THERE),
    );
}

#[cfg(feature = "diagnostics")]
pub mod mips {
    use std::collections::{HashMap, VecDeque};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    const REVERSAL: u64 = 120;
    const HISTORY: usize = 12;

    #[derive(Clone, Copy, Debug)]
    pub struct Globals {
        pub slots: usize,
        pub classes: usize,
        pub limits: usize,
        pub starved: usize,
        pub pressure: usize,
        pub reserve: usize,
        pub used: usize,
        pub budget: usize,
        pub step: usize,
        pub view: usize,
        pub scales: usize,
        pub mip_bias: usize,
        pub motion: usize,
    }

    static AT: std::sync::OnceLock<Globals> = std::sync::OnceLock::new();

    pub fn hooked(at: Globals) {
        let _ = AT.set(at);
    }

    unsafe fn read<T: Copy>(at: usize) -> T {
        unsafe { std::ptr::read_volatile(at as *const T) }
    }

    fn slot(at: &Globals, index: u16) -> Option<(usize, u8, u8, u8)> {
        unsafe {
            let base = read::<usize>(at.slots);
            if base == 0 {
                return None;
            }
            let s = base + 16 * usize::from(index);
            Some((read::<usize>(s), read::<u8>(s + 12), read::<u8>(s + 13), read::<u8>(s + 14)))
        }
    }

    #[derive(Default)]
    struct Slot {
        history: VecDeque<(u64, char, u8)>,
        level: Option<u8>,
        direction: i8,
        changed: u64,
        swaps: u32,
        reversals: u32,
        reversals_all: u64,
        shape: (u16, u16, u8, u8),
    }

    impl Slot {
        fn note(&mut self, frame: u64, what: char, level: u8) {
            if self.history.len() == HISTORY {
                self.history.pop_front();
            }
            self.history.push_back((frame, what, level));
        }
    }

    static SLOTS: Mutex<Option<HashMap<u16, Slot>>> = Mutex::new(None);

    fn with_slot<R>(index: u16, f: impl FnOnce(&mut Slot) -> R) -> R {
        let mut g = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        f(g.get_or_insert_with(HashMap::new).entry(index).or_default())
    }

    #[derive(Clone, Copy)]
    #[repr(usize)]
    enum N {
        Asked,
        Added,
        AskPages,
        AskRing,
        AskMore,
        AskFewer,
        Eligible,
        RefusedFresh,
        RefusedEntries,
        RefusedPages,
        RefusedOneJob,
        RefusedForced,
        Loads,
        Drops,
        Same,
        Reversals,
        LowerCalls,
        LowerShortfall,
        LowerSaved,
        Expired,
        ReleasedElsewhere,
        RecordsMade,
        BandFiner,
        BandCoarser,
        Frames,
        StarvedFrames,
        PressureFrames,
        Count,
    }

    static C: [AtomicU64; N::Count as usize] = [const { AtomicU64::new(0) }; N::Count as usize];
    static STEP: [AtomicU64; 2] = [AtomicU64::new(u64::MAX), AtomicU64::new(0)];
    static AT_SPEED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

    fn add(n: N, v: u64) {
        C[n as usize].fetch_add(v, Relaxed);
    }

    pub fn asked(texinfo: usize, target: u8, queued: u8, outcome: u32) {
        add(N::Asked, 1);
        add(
            match outcome {
                0 => N::Added,
                1 => N::AskPages,
                _ => N::AskRing,
            },
            1,
        );
        if target > queued {
            add(N::AskMore, 1);
        } else if target < queued {
            add(N::AskFewer, 1);
        }
        let index = unsafe { read::<u16>(texinfo + 6) };
        let frame = crate::frame::current();
        with_slot(index, |s| s.note(frame, '?', target));
    }

    pub fn queued(texinfo: usize) -> u8 {
        let Some(at) = AT.get() else { return 0 };
        let index = unsafe { read::<u16>(texinfo + 6) };
        slot(at, index).map_or(0, |s| s.2)
    }

    pub fn eligible(class: u32, index: u16, job: usize, target: u8, force: bool, passed: bool) {
        add(N::Eligible, 1);
        if passed {
            return;
        }
        if force {
            add(N::RefusedForced, 1);
            return;
        }
        let Some(at) = AT.get() else { return };
        let (fresh_n, entries, pages, limits, n) = unsafe {
            let job = |o: usize| read::<u32>(job + o);
            let limits = [read::<u32>(at.limits), read::<u32>(at.limits + 4), read::<u32>(at.limits + 8)];
            let n = (read::<u32>(at.classes + 56 * (class as usize & 0xFFF) + 4) >> 24) & 7;
            (job(0x90), job(0x70), job(0x74), limits, n)
        };
        let requested = slot(at, index).map_or(0, |s| s.1);
        let why = if (requested == 0 || n >= u32::from(target)) && fresh_n >= limits[0] {
            N::RefusedFresh
        } else if entries >= limits[1] {
            N::RefusedEntries
        } else if pages > limits[2] {
            N::RefusedPages
        } else {
            N::RefusedOneJob
        };
        add(why, 1);
    }

    pub fn swapped(texinfo: usize, wanted: u8) {
        let Some(at) = AT.get() else { return };
        let index = unsafe { read::<u16>(texinfo + 6) };
        let Some((texture, _, _, _)) = slot(at, index) else { return };
        let shape = (texture != 0).then(|| unsafe {
            let d = texture + 0x38;
            (read::<u16>(d), read::<u16>(d + 2), read::<u8>(d + 7), read::<u8>(d + 10))
        });
        let frame = crate::frame::current();
        let reversed = with_slot(index, |s| {
            if let Some(shape) = shape {
                s.shape = shape;
            }
            s.swaps += 1;
            let direction: i8 = match s.level {
                Some(was) if wanted > was => 1,
                Some(was) if wanted < was => -1,
                _ => 0,
            };
            s.note(frame, ['-', '=', '+'][(direction + 1) as usize], wanted);
            s.level = Some(wanted);
            if direction == 0 {
                add(N::Same, 1);
                return false;
            }
            add(if direction > 0 { N::Loads } else { N::Drops }, 1);
            let reversed = s.direction == -direction && frame.saturating_sub(s.changed) <= REVERSAL;
            if reversed {
                s.reversals += 1;
                s.reversals_all += 1;
            }
            (s.direction, s.changed) = (direction, frame);
            reversed
        });
        if reversed {
            add(N::Reversals, 1);
        }
    }

    pub fn lowered(shortfall: i64, delta: i64) {
        if shortfall == 0 {
            return;
        }
        add(N::LowerCalls, 1);
        add(N::LowerShortfall, shortfall.unsigned_abs());
        add(N::LowerSaved, delta.unsigned_abs());
    }

    thread_local! {
        static EXPIRING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    pub fn expiring(entering: bool) {
        EXPIRING.set(if entering { EXPIRING.get() + 1 } else { EXPIRING.get().saturating_sub(1) });
    }

    pub fn released() {
        add(if EXPIRING.get() > 0 { N::Expired } else { N::ReleasedElsewhere }, 1);
    }

    pub fn record_made() {
        add(N::RecordsMade, 1);
    }

    pub fn band_set(old: u8, new: u8) {
        let rank = |b: u8| if b >= 4 { -1 } else { i32::from(b) };
        match rank(new).cmp(&rank(old)) {
            std::cmp::Ordering::Greater => add(N::BandFiner, 1),
            std::cmp::Ordering::Less => add(N::BandCoarser, 1),
            std::cmp::Ordering::Equal => {}
        }
    }

    pub(crate) fn frame() {
        let Some(at) = AT.get() else { return };
        let (starved, pressure, step) = unsafe { (read::<u8>(at.starved), read::<u8>(at.pressure), read::<u32>(at.step)) };
        add(N::Frames, 1);
        add(N::StarvedFrames, u64::from(starved != 0));
        add(N::PressureFrames, u64::from(pressure != 0));
        STEP[0].fetch_min(u64::from(step), Relaxed);
        STEP[1].fetch_max(u64::from(step), Relaxed);
        let (speed, lets, from) =
            unsafe { (read::<f32>(at.motion + 0x10), read::<u8>(at.motion + 0x1D), read::<f32>(at.motion + 0x30)) };
        AT_SPEED[0].fetch_add(u64::from(lets == 1 && speed >= from), Relaxed);
        AT_SPEED[1].fetch_max((speed.max(0.0) * 1000.0) as u64, Relaxed);
    }

    pub(crate) fn report(frames: f64) {
        let Some(at) = AT.get() else { return };
        let c: [u64; N::Count as usize] = std::array::from_fn(|i| C[i].swap(0, Relaxed));
        let per = |n: N| c[n as usize] as f64 / frames;
        let step = [STEP[0].swap(u64::MAX, Relaxed), STEP[1].swap(0, Relaxed)];
        let (starved, pressure, reserve, used, budget, step_now) = unsafe {
            (
                read::<u8>(at.starved),
                read::<u8>(at.pressure),
                read::<u64>(at.reserve),
                read::<u64>(at.used),
                read::<u64>(at.budget),
                read::<u32>(at.step),
            )
        };
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        let (changed, reversing, reversals, mut top) = {
            let mut g = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
            let slots = g.get_or_insert_with(HashMap::new);
            let changed = slots.values().filter(|s| s.swaps > 0).count();
            let reversing = slots.values().filter(|s| s.reversals > 0).count();
            let reversals: u64 = slots.values().map(|s| u64::from(s.reversals)).sum();
            let mut top: Vec<(u16, u32, u64, (u16, u16, u8, u8), String)> = slots
                .iter()
                .filter(|(_, s)| s.reversals > 0)
                .map(|(&i, s)| {
                    let history: Vec<String> = s.history.iter().map(|&(f, w, l)| format!("{w}{l}@{f}")).collect();
                    (i, s.reversals, s.reversals_all, s.shape, history.join(" "))
                })
                .collect();
            for s in slots.values_mut() {
                s.swaps = 0;
                s.reversals = 0;
            }
            (changed, reversing, reversals, std::mem::take(&mut top))
        };
        top.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(b.2.cmp(&a.2)).then(a.0.cmp(&b.0)));
        tracing::debug!(
            "  mip slots: changed {changed} (swap-ins per frame: loads {:.1}, drops {:.1}, no change {:.1}); reversed \
             within {REVERSAL} frames {reversing} slots, {reversals} times; asks per frame {:.1} (added {:.1}, refused \
             for the job's pages {:.2}, its ring {:.2}; for more levels than last queued {:.1}, fewer {:.1}); \
             eligibility per frame {:.1}, refused unforced by the fresh-load limit {:.2}, the entry limit {:.2}, the \
             page limit {:.2}, one job per texture {:.2}, forced {:.2}",
            per(N::Loads),
            per(N::Drops),
            per(N::Same),
            per(N::Asked),
            per(N::Added),
            per(N::AskPages),
            per(N::AskRing),
            per(N::AskMore),
            per(N::AskFewer),
            per(N::Eligible),
            per(N::RefusedFresh),
            per(N::RefusedEntries),
            per(N::RefusedPages),
            per(N::RefusedOneJob),
            per(N::RefusedForced),
        );
        let (view, scales, bias) = unsafe {
            (read::<[f32; 2]>(at.view), read::<[f32; 4]>(at.scales), read::<f32>(at.mip_bias))
        };
        let width = unsafe { read::<u32>(at.view + 8) };
        tracing::debug!(
            "  mip stream scales, as the title holds them now: viewport {width} wide, aspect {:.3}, field of view \
             {:.2}; projected scale {:.4} against {:.4} at 3840x2160 (the scan's distance scale {:.3}); the \
             samplers' global mip bias {bias:.3}, so the bands' scale {:.3}; the title's speed at or over the \
             one it lowers rising bands from ({:.2}) in {} of {} frames, the greatest {:.2}",
            view[1],
            view[0],
            scales[1],
            scales[0],
            if scales[0] != 0.0 { scales[1] / scales[0] } else { 0.0 },
            scales[3],
            unsafe { read::<f32>(at.motion + 0x30) },
            AT_SPEED[0].swap(0, Relaxed),
            c[N::Frames as usize],
            AT_SPEED[1].swap(0, Relaxed) as f64 / 1000.0,
        );
        tracing::debug!(
            "  mip stream memory: starved now {starved}, in {} of {} frames; pressure now {pressure}, in {} frames; \
             reserve {:.1} MB; pool used {:.1} MB of a budget of {:.1} MB; frame step {step_now} ms (least {}, most \
             {}); budget lowering per frame {:.2} calls, shortfall {:.2} MB, saved {:.2} MB; records timed out per \
             frame {:.1}, other handle releases {:.1}, records made {:.1}; owner band changes per frame finer {:.1}, \
             coarser {:.1}",
            c[N::StarvedFrames as usize],
            c[N::Frames as usize],
            c[N::PressureFrames as usize],
            mb(reserve),
            mb(used),
            mb(budget),
            if step[0] == u64::MAX { 0 } else { step[0] },
            step[1],
            per(N::LowerCalls),
            mb(c[N::LowerShortfall as usize]) / frames,
            mb(c[N::LowerSaved as usize]) / frames,
            per(N::Expired),
            per(N::ReleasedElsewhere),
            per(N::RecordsMade),
            per(N::BandFiner),
            per(N::BandCoarser),
        );
        for (index, reversals, all, (w, h, format, levels), history) in top.iter().take(16) {
            tracing::debug!(
                "  mip slot {index} reversed {reversals} times ({all} since the start): {w}x{h} format {format} {levels} \
                 levels; last events (+n load to n levels, -n drop, =n no change, ?n asked, @frame) {history}"
            );
        }
    }
}

#[cfg(test)]
mod slots_showing_batch_tests {
    use std::collections::BTreeMap;

    use super::collect_slots_showing;

    #[test]
    fn collects_distinct_slots_across_addresses_and_skips_duplicates() {
        let mut by_address: BTreeMap<u64, Vec<(u64, ())>> = BTreeMap::new();
        by_address.insert(0x1000, vec![(11, ()), (12, ())]);
        by_address.insert(0x2000, vec![(12, ()), (13, ())]);
        by_address.insert(0x3000, vec![(14, ())]);

        let slots = collect_slots_showing(&[0x1000, 0x9999, 0x2000, 0x1000], &by_address);
        assert_eq!(slots, vec![11, 12, 13]);
        assert!(collect_slots_showing(&[], &by_address).is_empty());
    }
}

#[cfg(test)]
mod early_tests {
    use super::{Early, EarlyTrack, MadeEarly, Undrained, make_early_counted};

    fn counts(u: &Undrained) -> (u64, u64) {
        let now = u.get();
        (now.count, now.count_most)
    }
    use std::sync::{Arc, OnceLock, mpsc};
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    #[test]
    fn a_failed_making_early_is_not_kept_and_the_drain_makes_it() {
        let early = Early::new();
        let made: OnceLock<Option<u32>> = OnceLock::new();
        assert_eq!(early.make(|| None), MadeEarly::NotMade);
        assert!(made.get().is_none(), "the failure is not kept");
        let drained = made.get_or_init(|| early.close().or(Some(7)));
        assert_eq!(*drained, Some(7));
        assert_eq!(early.make(|| Some(1)), MadeEarly::Already, "none made early once the drain took it");
    }

    #[test]
    fn one_made_early_after_a_failure_is_what_the_drain_takes() {
        let early = Early::new();
        assert_eq!(early.make(|| None), MadeEarly::NotMade);
        assert_eq!(early.make(|| Some(3)), MadeEarly::Made);
        assert_eq!(early.make(|| Some(4)), MadeEarly::Already);
        assert_eq!(early.close(), Some(3));
        assert_eq!(early.close(), None);
    }

    #[test]
    fn a_drain_done_before_the_maker_says_so_leaves_none_counted() {
        let early = Arc::new(Early::new());
        let track = Arc::new(EarlyTrack::default());
        let undrained = Arc::new(Undrained::new());
        assert!(track.give());
        let (returned, has_returned) = mpsc::channel();
        let (go, wait) = mpsc::channel::<()>();
        let maker = {
            let (early, track, undrained) = (early.clone(), track.clone(), undrained.clone());
            std::thread::spawn(move || {
                let made = make_early_counted(&early, &track, &undrained, || Some(5u32), |_| 10);
                returned.send(made).unwrap();
                wait.recv().unwrap();
                track.dealt_with();
            })
        };
        assert_eq!(has_returned.recv().unwrap(), MadeEarly::Made);
        assert_eq!(counts(&undrained), (1, 1), "counted at its making");
        assert_eq!(undrained.get().bytes, 10);
        assert_eq!(early.close(), Some(5));
        track.drained(&undrained);
        assert_eq!(counts(&undrained).0, 0);
        assert_eq!(undrained.get().bytes, 0);
        go.send(()).unwrap();
        maker.join().unwrap();
        assert_eq!(counts(&undrained), (0, 1), "not counted again after its drain");
        assert_eq!(undrained.get().bytes, 0);
        assert!(!track.give(), "not given again");
        let (early, track) = (Early::new(), EarlyTrack::default());
        assert!(track.give());
        assert_eq!(make_early_counted(&early, &track, &undrained, || Some(6u32), |_| 20), MadeEarly::Made);
        track.dealt_with();
        assert_eq!(counts(&undrained).0, 1);
        assert_eq!(undrained.get().bytes, 20);
        assert_eq!(early.close(), Some(6));
        track.drained(&undrained);
        assert_eq!(counts(&undrained), (0, 1));
        assert_eq!((undrained.get().bytes, undrained.get().bytes_most), (0, 20));
    }

    #[test]
    fn only_one_made_early_is_counted() {
        let undrained = Undrained::new();
        let (early, track) = (Early::<u32>::new(), EarlyTrack::default());
        assert!(track.give());
        assert_eq!(make_early_counted(&early, &track, &undrained, || None, |_| 1), MadeEarly::NotMade);
        track.dealt_with();
        assert_eq!(early.close(), None);
        assert_eq!(make_early_counted(&early, &track, &undrained, || Some(1), |_| 1), MadeEarly::Already);
        track.drained(&undrained);
        assert_eq!(counts(&undrained), (0, 0));
        assert_eq!(undrained.get().bytes_most, 0);
    }

    #[test]
    fn the_bytes_made_early_stay_within_the_budget_whatever_their_sizes() {
        const MOST: u64 = 256;
        const BUDGET: u64 = 64 << 20;
        let undrained = Undrained::new();
        let sizes = [64 << 10, 1 << 20, 22 << 20, 256 << 10, 9 << 20];
        let mut waiting: std::collections::VecDeque<(Early<u64>, EarlyTrack)> = Default::default();
        let (mut let_in, mut held) = (0, 0);
        for n in 0..600usize {
            let bytes = sizes[n % sizes.len()];
            let (early, track) = (Early::new(), EarlyTrack::default());
            assert!(track.give());
            if undrained.has_room(bytes, MOST, BUDGET) {
                let made = make_early_counted(&early, &track, &undrained, || Some(bytes), |&b| b);
                assert_eq!(made, MadeEarly::Made);
                track.dealt_with();
                waiting.push_back((early, track));
                let_in += 1;
            } else {
                track.not_given();
                held += 1;
            }
            let now = undrained.get();
            assert!(now.bytes <= BUDGET, "{now:?} after {n}");
            assert!(now.count <= MOST);
            if n % 3 == 0
                && let Some((early, track)) = waiting.pop_front()
            {
                assert!(early.close().is_some());
                track.drained(&undrained);
            }
        }
        assert!(let_in > 0 && held > 0, "{let_in} let in, {held} held");
        let most = undrained.get().bytes_most;
        assert!(most <= BUDGET && most > BUDGET / 2, "{most}");
        assert!(!Undrained::new().has_room(BUDGET + 1, MOST, BUDGET));
        for (early, track) in waiting.drain(..) {
            assert!(early.close().is_some());
            track.drained(&undrained);
        }
        assert_eq!((undrained.get().count, undrained.get().bytes), (0, 0));
    }

    #[test]
    fn a_drain_asking_while_one_is_made_early_waits_for_it() {
        let early = Arc::new(Early::new());
        let makings = Arc::new(AtomicU32::new(0));
        let (started, has_started) = mpsc::channel();
        let (go, wait) = mpsc::channel::<()>();
        let maker = {
            let (early, makings) = (early.clone(), makings.clone());
            std::thread::spawn(move || {
                early.make(|| {
                    started.send(()).unwrap();
                    wait.recv().unwrap();
                    makings.fetch_add(1, Relaxed);
                    Some(5)
                })
            })
        };
        has_started.recv().unwrap();
        let made: Arc<OnceLock<Option<u32>>> = Arc::default();
        let drain = {
            let (early, made, makings) = (early.clone(), made.clone(), makings.clone());
            std::thread::spawn(move || {
                let mut waited = None;
                let made = *made.get_or_init(|| {
                    let (early, w) = early.close_timed();
                    waited = w;
                    early.or_else(|| {
                        makings.fetch_add(1, Relaxed);
                        Some(9)
                    })
                });
                (made, waited)
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!drain.is_finished(), "the drain waits for the making early");
        go.send(()).unwrap();
        assert_eq!(maker.join().unwrap(), MadeEarly::Made);
        let (made, waited) = drain.join().unwrap();
        assert_eq!(made, Some(5), "the drain took the one made early");
        assert!(waited.is_some_and(|w| w >= std::time::Duration::from_millis(40)), "its wait is timed: {waited:?}");
        assert_eq!(makings.load(Relaxed), 1, "made once");
    }
}

#[cfg(test)]
mod arena_tests {
    use super::{ARENA, OWN_UPLOAD, Queue, SPARES, Short, Want, ahead, short};

    #[test]
    fn dedicated_uploads_bypass_an_in_progress_arena() {
        let mut q = Queue { making: true, ..Queue::default() };
        assert!(matches!(q.cut(OWN_UPLOAD, None), Err(Want::Arena)));
        let len = OWN_UPLOAD + 1;
        assert!(matches!(q.cut(len, None), Err(Want::Own(n)) if n == len));
        assert!(q.making);
    }

    #[test]
    fn a_cut_short_of_room_takes_a_spare_then_waits_then_makes() {
        assert_eq!(short(1, false, false), Short::Spare);
        assert_eq!(short(2, true, true), Short::Spare);
        assert_eq!(short(0, true, false), Short::Wait);
        assert_eq!(short(0, false, false), Short::Make);
        assert_eq!(short(0, true, true), Short::Make);
    }

    #[test]
    fn early_ahead_asks_at_a_quarter_and_tops_the_spares_up() {
        assert!(!ahead(None, 0, false), "the first arena is the first cut's");
        assert!(!ahead(Some(0), 0, false));
        assert!(!ahead(Some(ARENA / 4), 0, false));
        assert!(ahead(Some(ARENA / 4 + 512), 0, false), "past a quarter");
        assert!(ahead(Some(0), SPARES - 1, false));
        assert!(!ahead(Some(ARENA), SPARES, false), "spares full");
        assert!(!ahead(Some(ARENA), 0, true), "one is being made");
        assert!(!ahead(Some(0), SPARES - 1, true), "one is being made");
    }

    #[test]
    #[ignore = "needs a D3D12 device; runs this binary again with LEILA_UPLOAD_ARENA_SHARED=1"]
    fn shared_arenas_cut_disjoint_memory_from_few_arenas() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "shared_arenas_cut_disjoint_memory_from_few_arenas",
            &[("LEILA_UPLOAD_ARENA_SHARED", "1"), ("LEILA_UPLOAD_ARENA_AHEAD", "1"), ("LEILA_UPLOAD_AHEAD", "0")],
            || {
                use windows::core::Interface;
                crate::host::host().expect("a D3D12 device");
                assert!(crate::perf_flags::upload_arena_shared() && crate::perf_flags::upload_arena_ahead());
                const CUT: u64 = 1 << 20;
                let cuts: Vec<(windows::Win32::Graphics::Direct3D12::ID3D12Resource, u64)> = std::thread::scope(|s| {
                    let threads: Vec<_> = (0..8)
                        .map(|_| {
                            s.spawn(|| {
                                (0..64)
                                    .map(|_| {
                                        let (buffer, at, _) = super::upload_memory(CUT).expect("upload memory");
                                        (buffer, at)
                                    })
                                    .collect::<Vec<_>>()
                            })
                        })
                        .collect();
                    threads.into_iter().flat_map(|t| t.join().expect("a cutting thread")).collect()
                });
                let mut by_buffer = std::collections::BTreeMap::<usize, Vec<u64>>::new();
                for (buffer, at) in &cuts {
                    by_buffer.entry(buffer.as_raw() as usize).or_default().push(*at);
                }
                for ats in by_buffer.values_mut() {
                    ats.sort_unstable();
                    assert!(ats.windows(2).all(|w| w[1] >= w[0] + CUT), "two cuts overlap: {ats:?}");
                    assert!(ats.last().is_some_and(|&a| a + CUT <= ARENA));
                }
                let needed = (cuts.len() as u64 * CUT).div_ceil(ARENA) as usize;
                let made = super::ARENAS_MADE.load(std::sync::atomic::Ordering::Relaxed) as usize;
                println!(
                    "shared arenas: {} cuts of 1 MiB from {} arenas, {made} made ({needed} needed)",
                    cuts.len(),
                    by_buffer.len()
                );
                assert!(by_buffer.len() <= needed + 1, "{} arenas cut from for {needed} arenas' bytes", by_buffer.len());
                assert!(made <= needed + SPARES + 2, "{made} arenas made for {needed} arenas' bytes");
            },
        );
    }

    #[test]
    fn shared_arenas_are_off_unless_asked_for() {
        if std::env::var_os("LEILA_UPLOAD_ARENA_SHARED").is_none() {
            assert!(!crate::perf_flags::upload_arena_shared());
        }
        if std::env::var_os("LEILA_UPLOAD_ARENA_AHEAD").is_none() {
            assert!(!crate::perf_flags::upload_arena_ahead());
        }
    }
}

#[cfg(test)]
mod release_accounting_tests {
    use std::sync::{Condvar, Mutex};

    use super::{Bytes, Queue, bound_bytes, drop_for_release, settle_reading};

    #[test]
    fn a_release_across_a_drain_does_not_take_a_newer_reservation() {
        let (f_total, newer) = (16384u64, 4096u64);
        let mut q = Queue::default();
        q.bytes += f_total;
        let reserved_in = q.epoch;
        let state = Mutex::new(Bytes::Reading);
        let settled = Condvar::new();
        assert_eq!(drop_for_release(&state, &settled), Some(0));
        q.taken();
        assert_eq!(q.bytes, 0);
        q.bytes += newer;
        let kept = settle_reading(&state, &settled, Bytes::Read(None, f_total), f_total, false, |n| {
            q.unreserve(reserved_in, n)
        });
        assert!(!kept);
        assert_eq!(q.bytes, newer);

        q.bytes += f_total;
        let now = q.epoch;
        q.unreserve(now, f_total);
        assert_eq!(q.bytes, newer);
    }

    #[test]
    fn a_dropped_read_reserves_nothing() {
        let q = Queue { bytes: 0, ..Queue::default() };
        for by_drain in [false, true] {
            assert!(!q.may_reserve(false, by_drain, 16384));
            assert!(q.may_reserve(true, by_drain, 16384));
        }
        let full = Queue { bytes: bound_bytes(), ..Queue::default() };
        assert!(!full.may_reserve(true, false, 1));
        assert!(full.may_reserve(true, true, 1));
    }

    #[test]
    fn read_late_release_during_read_restores_queue_bytes_without_affecting_unrelated_uploads() {
        let unrelated = 4096u64;
        let f_total = 16384u64;

        let mut q_bytes = unrelated + f_total;
        let state = Mutex::new(Bytes::Reading);
        let settled = Condvar::new();

        assert_eq!(drop_for_release(&state, &settled), Some(0));
        assert!(matches!(*state.lock().unwrap(), Bytes::Dropped));
        assert_eq!(q_bytes, unrelated + f_total);

        let kept = settle_reading(&state, &settled, Bytes::Read(None, f_total), f_total, false, |n| {
            q_bytes = q_bytes.saturating_sub(n);
        });
        assert!(!kept);
        assert_eq!(q_bytes, unrelated);

        let drain_state = Mutex::new(Bytes::Reading);
        let drain_settled = Condvar::new();
        assert_eq!(drop_for_release(&drain_state, &drain_settled), Some(0));
        let mut drain_q_bytes = unrelated;
        let kept_drain = settle_reading(&drain_state, &drain_settled, Bytes::Read(None, 0), f_total, true, |n| {
            drain_q_bytes = drain_q_bytes.saturating_sub(n);
        });
        assert!(!kept_drain);
        assert_eq!(drain_q_bytes, unrelated);

        let mut normal_q_bytes = unrelated + f_total;
        let normal_state = Mutex::new(Bytes::Reading);
        let normal_settled = Condvar::new();
        let kept_normal =
            settle_reading(&normal_state, &normal_settled, Bytes::Read(None, f_total), f_total, false, |n| {
                normal_q_bytes = normal_q_bytes.saturating_sub(n);
            });
        assert!(kept_normal);
        assert_eq!(normal_q_bytes, unrelated + f_total);
        let freed = drop_for_release(&normal_state, &normal_settled).expect("Read transitions to Dropped");
        normal_q_bytes = normal_q_bytes.saturating_sub(freed);
        assert_eq!(normal_q_bytes, unrelated);
    }

    #[test]
    fn drop_for_release_handles_waiting_and_is_idempotent_when_already_dropped() {
        let state = Mutex::new(Bytes::Waiting);
        let settled = Condvar::new();
        assert_eq!(drop_for_release(&state, &settled), Some(0));
        assert!(matches!(*state.lock().unwrap(), Bytes::Dropped));
        assert_eq!(drop_for_release(&state, &settled), None);
    }
}

#[cfg(test)]
mod rest_tests {
    use super::*;

    #[test]
    fn registry_textures_rest_in_the_common_state_with_async_compute() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "registry_textures_rest_in_the_common_state_with_async_compute",
            &[("LEILA_ASYNC_COMPUTE", "1"), ("LEILA_GPU_TIMING", "0"), ("LEILA_ONE_QUEUE", "0")],
            || {
                assert_eq!(rest_read(), D3D12_RESOURCE_STATE_COMMON);
                assert_eq!(shader_read(), D3D12_RESOURCE_STATE_COMMON);
            },
        );
    }

    #[test]
    fn registry_textures_rest_in_shader_read_without_it() {
        if !crate::queues::async_compute() {
            assert_eq!(rest_read(), SHADER_READ);
            assert_eq!(shader_read(), SHADER_READ);
        }
    }
}

#[cfg(test)]
mod base_mip_tests {
    use super::*;

    fn desc_key_2d(width: u32, height: u32, mips: u16, format: u32) -> [u32; 14] {
        let mut key = [0u32; 14];
        key[0] = 3;
        key[4] = width;
        key[6] = height;
        key[7] = 1 | (u32::from(mips) << 16);
        key[8] = format;
        key[9] = 1;
        key
    }

    fn pre_fix_base_mip(held: u32, block: u32, unaligned_ok: bool, w: u32, h: u32) -> u32 {
        let top = |n: u32| n.checked_shr(held).unwrap_or(0).max(1);
        let unaligned =
            block > 1 && (!top(w).is_multiple_of(block) || !top(h).is_multiple_of(block));
        if held > 0 && unaligned && !unaligned_ok { 0 } else { held }
    }

    #[test]
    fn choose_base_mip_pins_legacy_zero_vs_coarsest_aligned_for_256x256_bc() {
        assert_eq!(pre_fix_base_mip(7, 4, false, 256, 256), 0);
        assert_eq!(choose_base_mip(7, 4, false, 256, 256), 6);
        assert_eq!(choose_base_mip(8, 4, false, 256, 256), 6);
        assert_eq!(choose_base_mip(6, 4, false, 256, 256), 6);
        assert_eq!(choose_base_mip(4, 4, false, 256, 256), 4);
    }

    #[test]
    fn choose_base_mip_stops_when_smaller_axis_loses_alignment() {
        assert_eq!(choose_base_mip(4, 4, false, 256, 16), 2);
        assert_eq!(choose_base_mip(2, 4, false, 12, 4), 0);
    }

    #[test]
    fn choose_base_mip_handles_edge_cases() {
        assert_eq!(choose_base_mip(7, 4, true, 256, 256), 7);
        assert_eq!(choose_base_mip(7, 1, false, 256, 256), 7);
        assert_eq!(choose_base_mip(7, 0, false, 256, 256), 7);
        assert_eq!(choose_base_mip(0, 4, false, 256, 256), 0);
        assert_eq!(choose_base_mip(2, 4, false, 12, 12), 0);
        assert_eq!(choose_base_mip(1, 4, false, 12, 12), 0);
        assert_eq!(choose_base_mip(2, 4, false, 6, 6), 0);
        assert_eq!(choose_base_mip(2, 4, false, 12, 10), 0);
        assert_eq!(choose_base_mip(40, 4, false, 16, 16), 2);
        assert_eq!(choose_base_mip(40, 4, false, 6, 6), 0);
    }

    #[test]
    fn make_shape_rebases_mip_range_and_byte_size() {
        const BC7_UNORM: u32 = 98;
        const RGBA8_UNORM: u32 = 28;
        let bc_key = desc_key_2d(256, 256, 9, BC7_UNORM);

        let aligned = make_shape(&bc_key, 7, false, false, true).expect("256x256 BC7 shape");
        assert_eq!(aligned.levels(), (6, 7));
        assert_eq!(aligned.levels, 3);
        assert_eq!(aligned.size, 4096);
        assert_eq!(aligned.len, 4096);
        let aligned_host = crate::resource::placed_host_desc(&aligned.desc).unwrap();
        assert_eq!((aligned_host.Width, aligned_host.Height, aligned_host.MipLevels), (4, 4, 3));
        assert_eq!(crate::resource::placed_bytes(&aligned.desc), Some(4096));

        let off = make_shape(&bc_key, 7, false, false, false).expect("legacy shape");
        assert_eq!(off.levels(), (0, 7));
        assert_eq!(off.levels, 9);
        assert_eq!(off.size, 4096);
        let off_host = crate::resource::placed_host_desc(&off.desc).unwrap();
        assert_eq!((off_host.Width, off_host.Height, off_host.MipLevels), (256, 256, 9));
        assert_eq!(crate::resource::placed_bytes(&off.desc), Some(90_112));

        let legacy_desc = crate::resource::placed_desc_from(&bc_key, 0, 9);
        let legacy_host = crate::resource::placed_host_desc(&legacy_desc).unwrap();
        assert_eq!((legacy_host.Width, legacy_host.Height, legacy_host.MipLevels), (256, 256, 9));
        assert_eq!(crate::resource::placed_bytes(&legacy_desc), Some(90112));

        let mut view = [0u32; 10];
        view[1] = 4;
        view[4] = 7;
        view[5] = 2;
        view[7] = 7.0f32.to_bits();
        assert!(from_level(&mut view, aligned.base, aligned.held, aligned.levels));
        assert_eq!((view[4], view[5]), (1, 2));
        assert_eq!(f32::from_bits(view[7]), 1.0);

        let unaligned_ok = make_shape(&bc_key, 7, false, true, true).expect("unaligned_ok shape");
        assert_eq!(unaligned_ok.levels(), (7, 7));
        assert_eq!(unaligned_ok.levels, 2);
        let unaligned_host = crate::resource::placed_host_desc(&unaligned_ok.desc).unwrap();
        assert_eq!(
            (unaligned_host.Width, unaligned_host.Height, unaligned_host.MipLevels),
            (2, 2, 2)
        );
        assert_eq!(unaligned_ok.size, 4096);

        let full = make_shape(&bc_key, 0, false, false, true).expect("held=0 shape");
        assert_eq!(full.levels(), (0, 0));
        assert_eq!(full.levels, 9);
        assert_eq!(full.size, 90112);

        let rgba_key = desc_key_2d(256, 256, 9, RGBA8_UNORM);
        let rgba = make_shape(&rgba_key, 7, false, false, true).expect("block=1 shape");
        assert_eq!(rgba.levels(), (7, 7));
        assert_eq!(rgba.levels, 2);
        let rgba_host = crate::resource::placed_host_desc(&rgba.desc).unwrap();
        assert_eq!((rgba_host.Width, rgba_host.Height, rgba_host.MipLevels), (2, 2, 2));

        let root_12x12 = desc_key_2d(12, 12, 4, BC7_UNORM);
        let fallback_12 = make_shape(&root_12x12, 2, true, false, true).expect("12x12 handle shape");
        assert_eq!(fallback_12.levels(), (0, 2));
        assert_eq!(fallback_12.levels, 4);
        let host_12 = crate::resource::placed_host_desc(&fallback_12.desc).unwrap();
        assert_eq!((host_12.Width, host_12.Height, host_12.MipLevels), (12, 12, 4));
    }

    #[test]
    fn shape_with_pins_unaligned_ok_wiring_and_cache() {
        const BC7_UNORM: u32 = 98;
        let bc_key = desc_key_2d(256, 256, 9, BC7_UNORM);

        let aligned = shape_with(&bc_key, 7, false, false, true).expect("256x256 BC7 shape (false)");
        assert_eq!(aligned.levels(), (6, 7));
        assert_eq!(aligned.levels, 3);
        assert_eq!(aligned.size, 4096);
        assert_eq!(aligned.len, 4096);
        let aligned_host = crate::resource::placed_host_desc(&aligned.desc).unwrap();
        assert_eq!((aligned_host.Width, aligned_host.Height, aligned_host.MipLevels), (4, 4, 3));
        assert_eq!(crate::resource::placed_bytes(&aligned.desc), Some(4096));

        let aligned_cached =
            shape_with(&bc_key, 7, false, false, true).expect("cached shape_with (false)");
        assert!(Arc::ptr_eq(&aligned, &aligned_cached));

        let unaligned = shape_with(&bc_key, 7, false, true, true).expect("256x256 BC7 shape (true)");
        assert_eq!(unaligned.levels(), (7, 7));
        assert_eq!(unaligned.levels, 2);
        assert_eq!(unaligned.size, 4096);
        let unaligned_host = crate::resource::placed_host_desc(&unaligned.desc).unwrap();
        assert_eq!(
            (unaligned_host.Width, unaligned_host.Height, unaligned_host.MipLevels),
            (2, 2, 2)
        );
        assert!(!Arc::ptr_eq(&aligned, &unaligned));

        let legacy = shape_with(&bc_key, 7, false, false, false).expect("legacy shape (false)");
        assert_eq!(legacy.levels(), (0, 7));
        assert!(!Arc::ptr_eq(&aligned, &legacy));

        let handle_aligned =
            shape_with(&bc_key, 7, true, false, true).expect("handle shape_with (false)");
        let handle_unaligned =
            shape_with(&bc_key, 7, true, true, true).expect("handle shape_with (true)");
        assert_eq!(handle_aligned.levels(), (6, 7));
        assert_eq!(handle_unaligned.levels(), (7, 7));
        assert!(!Arc::ptr_eq(&aligned, &handle_aligned));
        assert!(!Arc::ptr_eq(&handle_aligned, &handle_unaligned));
    }
}

#[cfg(test)]
mod video_tests {
    use super::*;
    use crate::flip::{ARENA_WARM, NO_VIDEO, VIDEO_DIRECT};

    #[test]
    fn a_video_arm_says_what_it_missed() {
        assert_eq!(video_idle(ARENA_WARM, false, false, false), None);
        for arm in [VIDEO_DIRECT, NO_VIDEO] {
            assert_eq!(video_idle(arm, false, false, false), Some("no video plane was written back"));
            assert!(video_idle(arm, true, false, false).is_some_and(|why| !why.contains(';')));
            assert_eq!(video_idle(arm, true, true, true), None);
        }
        assert!(video_idle(VIDEO_DIRECT, true, false, true).is_some());
        assert!(video_idle(NO_VIDEO, true, true, false).is_some());
    }

    #[test]
    fn memory_outside_the_arena_is_not_read_in_place() {
        let bytes = [0u8; 64];
        assert!(!plane_there(bytes.as_ptr() as u64, bytes.len()));
        assert!(!plane_there(0, 0));
    }
}
