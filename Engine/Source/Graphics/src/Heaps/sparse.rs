use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
#[cfg(feature = "diagnostics")]
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

const TILE: u64 = D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES as u64;

const GEOMETRY_WHOLE_VRAM: u64 = 14 << 30;

#[inline]
fn geometry_whole_fits(dedicated_vram: u64) -> bool {
    dedicated_vram >= GEOMETRY_WHOLE_VRAM
}

pub fn geometry_whole_offered() -> bool {
    crate::host::host_if_initialized().is_some_and(|h| geometry_whole_fits(h.adapter_memory()))
}

fn geometry_whole_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LEILA_GEOMETRY_WHOLE").is_some_and(|v| {
            let v = v.to_string_lossy();
            let v = v.trim();
            v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
        });
        if on {
            tracing::info!(
                on,
                "streamed geometry: whole buffers in VRAM on cards of at least 14 GiB (LEILA_GEOMETRY_WHOLE)"
            );
        }
        on
    })
}

const IDLE_US: u64 = 2_000_000;
const IDLE_PRESSURE_US: u64 = 250_000;

#[inline]
const fn idle_timeout_us(pressure_on: bool, over_target: bool) -> u64 {
    if pressure_on && over_target { IDLE_PRESSURE_US } else { IDLE_US }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    Positions = 0,
    Structures = 1,
    Geometry = 2,
}

pub(crate) enum TileUpdate {
    Unmap,
    MapGeometry,
    Map,
}

#[cfg(feature = "diagnostics")]
const CLASSES: usize = 3;

impl Class {
    fn pool(self) -> crate::hostmem::Pool {
        match self {
            Class::Positions | Class::Structures => crate::hostmem::Pool::RayTracing,
            Class::Geometry => crate::hostmem::Pool::Geometry,
        }
    }

    fn tier(self) -> i32 {
        match self {
            Class::Positions | Class::Structures => D3D12_TILED_RESOURCES_TIER_1.0,
            Class::Geometry => D3D12_TILED_RESOURCES_TIER_2.0,
        }
    }

    fn rt(self) -> bool {
        matches!(self, Class::Positions | Class::Structures)
    }
}

const DEFER_FRAMES: u64 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Defer {
    Off,
    After { frames: u64 },
    Never,
}

const DEFER_DEFAULT: Defer = Defer::Off;

fn parse_defer(raw: Option<&str>) -> Defer {
    let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFER_DEFAULT;
    };
    if v == "0"
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
    {
        Defer::Off
    } else if v.eq_ignore_ascii_case("never") || v.eq_ignore_ascii_case("jamais") {
        Defer::Never
    } else if v == "1"
        || v.eq_ignore_ascii_case("on")
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("yes")
    {
        Defer::After { frames: DEFER_FRAMES }
    } else if let Ok(n) = v.parse::<u64>() {
        Defer::After { frames: n.clamp(1, 600) }
    } else {
        DEFER_DEFAULT
    }
}

fn rt_defer_unmap() -> Defer {
    static MODE: std::sync::OnceLock<Defer> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_defer(std::env::var("LEILA_RT_DEFER_UNMAP").ok().as_deref());
        if mode != Defer::Off {
            tracing::info!(?mode, "sparse: ray-tracing tile unmap policy (LEILA_RT_DEFER_UNMAP)");
        }
        mode
    })
}

impl Defer {
    fn ready(self, at: (u64, u64), finished: u64, frame: u64) -> bool {
        match self {
            Defer::Off => true,
            Defer::After { frames } => finished >= at.0 && frame >= at.1.saturating_add(frames),
            Defer::Never => finished >= at.0 && frame >= at.1.saturating_add(DEFER_FRAMES),
        }
    }
}

pub(crate) struct Sparse {
    id: u64,
    resource: ID3D12Resource,
    width: u64,
    chunk: u64,
    class: Class,
}

unsafe impl Send for Sparse {}
unsafe impl Sync for Sparse {}

pub(crate) struct Span {
    sparse: Arc<Sparse>,
    first: u32,
    last: u32,
}

struct Chunk {
    users: u32,
    tiles: crate::heaps::Tiles,
    mapped: bool,
    idle_at: Option<u64>,
    released: Option<(u64, u64)>,
}

struct Entry {
    resource: ID3D12Resource,
    chunk: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    width: u64,
    class: Class,
    chunks: BTreeMap<u32, Chunk>,
    dead: bool,
    dead_at: Option<(u64, u64)>,
}

struct Registry {
    buffers: BTreeMap<u64, Entry>,
    next: u64,
    to_map: BTreeSet<(u64, u32)>,
    idle: VecDeque<(u64, u64, u32)>,
    dead: Vec<u64>,
}

unsafe impl Send for Registry {}

static SPARSE: Mutex<Registry> =
    Mutex::new(Registry { buffers: BTreeMap::new(), next: 0, to_map: BTreeSet::new(), idle: VecDeque::new(), dead: Vec::new() });

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    SPARSE.lock().unwrap_or_else(|e| e.into_inner())
}

static PENDING: AtomicBool = AtomicBool::new(false);

static TIER: AtomicI32 = AtomicI32::new(-1);

#[cfg(feature = "diagnostics")]
static BUFFERS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
#[cfg(feature = "diagnostics")]
static RESERVED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
#[cfg(feature = "diagnostics")]
static HELD: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
#[cfg(feature = "diagnostics")]
static MAPPED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
#[cfg(feature = "diagnostics")]
static WHOLE: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
#[cfg(feature = "diagnostics")]
static REFUSED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
#[cfg(feature = "diagnostics")]
static MAPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
#[cfg(feature = "diagnostics")]
static UNMAPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];

fn no_sparse_setting(env: Option<&str>, wine: bool, amd: bool) -> bool {
    match env {
        Some(v) => v != "0",
        None => wine && !amd,
    }
}

fn tier(device: &ID3D12Device) -> i32 {
    let known = TIER.load(Ordering::Relaxed);
    if known >= 0 {
        return known;
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32)
    };
    let mut tier = if asked.is_ok() { options.TiledResourcesTier.0 } else { 0 };
    let no_sparse = no_sparse_setting(
        std::env::var("LEILA_WINE_NO_SPARSE").ok().as_deref(),
        crate::host::on_wine(),
        crate::host::host().is_some_and(|h| h.is_amd()),
    );
    if tier >= D3D12_TILED_RESOURCES_TIER_1.0 && no_sparse {
        tracing::warn!(
            tier,
            "LEILA_WINE_NO_SPARSE: no reserved buffers (NVIDIA GPU VA mapping crash under Wine); ray tracing's \
             structure memory, positions' pool and streamed geometry's buffers are made whole (LEILA_WINE_NO_SPARSE=0 to undo)"
        );
        tier = 0;
        TIER.store(tier, Ordering::Relaxed);
        return tier;
    }
    if tier >= D3D12_TILED_RESOURCES_TIER_1.0 && leila_core::switch::on("LEILA_RT_WHOLE") {
        tracing::info!(
            tier,
            "LEILA_RT_WHOLE: ray tracing's structure memory and positions' pool are made whole although the host \
             device has tiled resources"
        );
        tier = 0;
        TIER.store(tier, Ordering::Relaxed);
        return tier;
    }
    TIER.store(tier, Ordering::Relaxed);
    if tier < D3D12_TILED_RESOURCES_TIER_1.0 {
        tracing::warn!(
            tier,
            "no tiled resources on the host device: ray tracing's structure memory and positions' pool and the buffers of \
             streamed geometry are made whole"
        );
    } else {
        tracing::info!(
            tier,
            "tiled resources on the host device: ray tracing's structure memory and positions' pool are reserved buffers, \
             mapped where they are used; the buffers of streamed geometry too from tier 2"
        );
    }
    tier
}

#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
pub(crate) fn whole(class: Class) {
    #[cfg(feature = "diagnostics")]
    WHOLE[class as usize].fetch_add(1, Ordering::Relaxed);
}

fn round_up_to_chunk(size: u64, chunk: u64) -> Option<u64> {
    if chunk == 0 {
        return None;
    }
    let size = size.max(1);
    let remainder = size % chunk;
    if remainder == 0 {
        Some(size)
    } else {
        size.checked_add(chunk - remainder)
    }
}

fn span_chunks(width: u64, chunk: u64, at: u64, len: u64) -> Option<(u32, u32)> {
    if chunk == 0 || at >= width {
        return None;
    }
    let end = at.saturating_add(len.max(1)).min(width);
    Some(((at / chunk) as u32, ((end - 1) / chunk) as u32))
}

impl Sparse {
    pub(crate) fn new(size: u64, chunk: u64, state: D3D12_RESOURCE_STATES, class: Class) -> Option<Arc<Sparse>> {
        let host = crate::host::host()?;
        if class == Class::Geometry && geometry_whole_on() {
            let vram = host.adapter_memory();
            if geometry_whole_fits(vram) {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::info!(
                        vram_mb = vram >> 20,
                        "streamed geometry: buffers committed whole in VRAM, not tile-mapped (dedicated VRAM >= 14 GiB)"
                    );
                });
                return None;
            }
        }
        if tier(&host.device) < class.tier() || chunk == 0 || !chunk.is_multiple_of(TILE) {
            return None;
        }
        let width = round_up_to_chunk(size, chunk)?;
        if width / chunk > u64::from(u32::MAX) {
            return None;
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: width,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        let r = unsafe { host.device.CreateReservedResource(&desc, state, None, &mut made) };
        let Some(resource) = r.as_ref().ok().and(made) else {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(error = ?r.err(), size, "a reserved buffer could not be made: made whole instead (said once)");
            });
            return None;
        };
        let id = {
            let mut r = registry();
            let id = r.next;
            r.next += 1;
            r.buffers.insert(
                id,
                Entry {
                    resource: resource.clone(),
                    chunk,
                    width,
                    class,
                    chunks: BTreeMap::new(),
                    dead: false,
                    dead_at: None,
                },
            );
            id
        };
        #[cfg(feature = "diagnostics")]
        {
            BUFFERS[class as usize].fetch_add(1, Ordering::Relaxed);
            RESERVED[class as usize].fetch_add(width, Ordering::Relaxed);
        }
        Some(Arc::new(Sparse { id, resource, width, chunk, class }))
    }

    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.resource
    }

    pub(crate) fn span(self: &Arc<Self>, at: u64, len: u64) -> Option<Span> {
        let (first, last) = span_chunks(self.width, self.chunk, at, len)?;
        let host = crate::host::host()?;
        let mut r = registry();
        let Registry { buffers, to_map, .. } = &mut *r;
        let entry = buffers.get_mut(&self.id)?;
        for c in first..=last {
            if let Some(k) = entry.chunks.get_mut(&c) {
                k.users += 1;
                k.idle_at = None;
                k.released = None;
                continue;
            }
            match crate::heaps::tiles(&host.device, crate::heaps::Kind::Card, self.class.pool(), self.chunk) {
                Some(tiles) => {
                    entry.chunks.insert(
                        c,
                        Chunk { users: 1, tiles, mapped: false, idle_at: None, released: None },
                    );
                    to_map.insert((self.id, c));
                    #[cfg(feature = "diagnostics")]
                    HELD[self.class as usize].fetch_add(self.chunk, Ordering::Relaxed);
                }
                None => {
                    if c > first {
                        release(&mut r, self.id, first, c - 1);
                    }
                    #[cfg(feature = "diagnostics")]
                    REFUSED[self.class as usize].fetch_add(1, Ordering::Relaxed);
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| {
                        tracing::warn!(
                            bytes = self.chunk,
                            "no heap memory for a chunk of a reserved buffer: what would use it is refused (said once, \
                             counted)"
                        );
                    });
                    return None;
                }
            }
        }
        if !r.to_map.is_empty() {
            PENDING.store(true, Ordering::Release);
        }
        Some(Span { sparse: self.clone(), first, last })
    }
}

fn take_unmapped<T>(chunks: &mut BTreeMap<u32, T>, mapped: impl Fn(&T) -> bool) -> Vec<u32> {
    let gone: Vec<u32> = chunks.iter().filter(|(_, k)| !mapped(k)).map(|(&c, _)| c).collect();
    for c in &gone {
        chunks.remove(c);
    }
    gone
}

impl Drop for Sparse {
    fn drop(&mut self) {
        let ended = {
            let mut r = registry();
            let Registry { buffers, to_map, dead, .. } = &mut *r;
            let Some(entry) = buffers.get_mut(&self.id) else { return };
            let gone = take_unmapped(&mut entry.chunks, |k| k.mapped);
            for c in &gone {
                to_map.remove(&(self.id, *c));
            }
            #[cfg(feature = "diagnostics")]
            HELD[self.class as usize].fetch_sub(gone.len() as u64 * self.chunk, Ordering::Relaxed);
            if entry.chunks.is_empty() {
                #[cfg(feature = "diagnostics")]
                {
                    RESERVED[self.class as usize].fetch_sub(self.width, Ordering::Relaxed);
                    BUFFERS[self.class as usize].fetch_sub(1, Ordering::Relaxed);
                }
                buffers.remove(&self.id).map(|e| e.resource)
            } else {
                entry.dead = true;
                dead.push(self.id);
                entry.dead_at = Some((crate::host::started(), crate::frame::current()));
                PENDING.store(true, Ordering::Release);
                None
            }
        };
        if let Some(resource) = ended {
            crate::host::retire(resource);
        }
    }
}

impl Span {
    pub(crate) fn chunks(&self) -> (u64, u32, u32) {
        (self.sparse.id, self.first, self.last)
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        release(&mut registry(), self.sparse.id, self.first, self.last);
    }
}

fn release(r: &mut Registry, id: u64, first: u32, last: u32) {
    let Registry { buffers, to_map, idle, .. } = r;
    let Some(entry) = buffers.get_mut(&id) else { return };
    let mut now: Option<u64> = None;
    let defer = rt_defer_unmap();
    let rt_keep_live = entry.class.rt() && defer == Defer::Never;
    let release_stamp =
        (entry.class.rt() && defer != Defer::Off).then(|| (crate::host::started(), crate::frame::current()));
    for c in first..=last {
        let Some(k) = entry.chunks.get_mut(&c) else { continue };
        k.users = k.users.saturating_sub(1);
        if k.users > 0 {
            continue;
        }
        if k.mapped {
            if rt_keep_live {
                continue;
            }
            let at = *now.get_or_insert_with(crate::host::now_us);
            k.idle_at = Some(at);
            k.released = release_stamp;
            idle.push_back((at, id, c));
            PENDING.store(true, Ordering::Release);
        } else {
            entry.chunks.remove(&c);
            to_map.remove(&(id, c));
            #[cfg(feature = "diagnostics")]
            HELD[entry.class as usize].fetch_sub(entry.chunk, Ordering::Relaxed);
        }
    }
}

struct Op {
    resource: ID3D12Resource,
    tile: u32,
    tiles: u32,
    heap: Option<(ID3D12Heap, u32)>,
}

pub(crate) fn send(host: &crate::host::Host) {
    if !PENDING.load(Ordering::Acquire) {
        return;
    }
    let mut now: Option<u64> = None;
    let idle_us = idle_timeout_us(crate::perf_flags::sparse_pressure(), crate::cardmem::over_target());
    let defer = rt_defer_unmap();
    let finished = crate::host::finished();
    let frame = crate::frame::current();
    let (mut maps, mut unmaps) = (Vec::new(), Vec::new());
    let mut geometry_maps = false;
    let mut geometry_unmaps = false;
    let mut back: Vec<crate::heaps::Tiles> = Vec::new();
    let mut ended: Vec<ID3D12Resource> = Vec::new();
    {
        let mut r = registry();
        let Registry { buffers, to_map, idle, dead, .. } = &mut *r;
        let mut deferred_idle = Vec::new();
        for (id, c) in std::mem::take(to_map) {
            let Some(e) = buffers.get_mut(&id) else { continue };
            let Some(k) = e.chunks.get_mut(&c) else { continue };
            if k.mapped {
                continue;
            }
            k.mapped = true;
            geometry_maps |= e.class == Class::Geometry;
            let tiles = (e.chunk / TILE) as u32;
            maps.push(Op {
                resource: e.resource.clone(),
                tile: c * tiles,
                tiles,
                heap: Some((k.tiles.heap().clone(), (k.tiles.at() / TILE) as u32)),
            });
            #[cfg(feature = "diagnostics")]
            {
                MAPPED[e.class as usize].fetch_add(1, Ordering::Relaxed);
                MAPS[e.class as usize].fetch_add(1, Ordering::Relaxed);
            }
        }
        while let Some(&(at, id, c)) = idle.front() {
            let now = *now.get_or_insert_with(crate::host::now_us);
            if at + idle_us > now {
                break;
            }
            idle.pop_front();
            let Some(e) = buffers.get_mut(&id).filter(|e| !e.dead) else { continue };
            if !e.chunks.get(&c).is_some_and(|k| k.mapped && k.users == 0 && k.idle_at == Some(at)) {
                continue;
            }
            if e.class.rt() {
                if defer == Defer::Never {
                    continue;
                }
                let ready = e.chunks.get(&c).and_then(|k| k.released).is_none_or(|released| defer.ready(released, finished, frame));
                if !ready {
                    deferred_idle.push((at, id, c));
                    continue;
                }
            }
            let Some(k) = e.chunks.remove(&c) else { continue };
            geometry_unmaps |= e.class == Class::Geometry;
            let tiles = (e.chunk / TILE) as u32;
            unmaps.push(Op { resource: e.resource.clone(), tile: c * tiles, tiles, heap: None });
            back.push(k.tiles);
            #[cfg(feature = "diagnostics")]
            {
                let class = e.class as usize;
                MAPPED[class].fetch_sub(1, Ordering::Relaxed);
                UNMAPS[class].fetch_add(1, Ordering::Relaxed);
                HELD[class].fetch_sub(e.chunk, Ordering::Relaxed);
            }
        }
        for item in deferred_idle {
            idle.push_back(item);
        }
        let mut keep_dead = Vec::new();
        for id in std::mem::take(dead) {
            let ready = buffers.get(&id).is_none_or(|e| {
                !e.class.rt() || e.dead_at.is_none_or(|at| defer.ready(at, finished, frame))
            });
            if !ready {
                keep_dead.push(id);
                continue;
            }
            let Some(e) = buffers.remove(&id) else { continue };
            geometry_unmaps |= e.class == Class::Geometry && !e.chunks.is_empty();
            let tiles = (e.chunk / TILE) as u32;
            for (c, k) in e.chunks {
                unmaps.push(Op { resource: e.resource.clone(), tile: c * tiles, tiles, heap: None });
                back.push(k.tiles);
                #[cfg(feature = "diagnostics")]
                {
                    let class = e.class as usize;
                    MAPPED[class].fetch_sub(1, Ordering::Relaxed);
                    UNMAPS[class].fetch_add(1, Ordering::Relaxed);
                    HELD[class].fetch_sub(e.chunk, Ordering::Relaxed);
                }
            }
            #[cfg(feature = "diagnostics")]
            {
                let class = e.class as usize;
                RESERVED[class].fetch_sub(e.width, Ordering::Relaxed);
                BUFFERS[class].fetch_sub(1, Ordering::Relaxed);
            }
            ended.push(e.resource);
        }
        *dead = keep_dead;
        PENDING.store(!to_map.is_empty() || !idle.is_empty() || !dead.is_empty(), Ordering::Release);
    }
    if !unmaps.is_empty() {
        host.tiles_send(TileUpdate::Unmap, |queue| update(queue, &mut unmaps));
    }
    if !maps.is_empty() {
        let kind = if geometry_maps { TileUpdate::MapGeometry } else { TileUpdate::Map };
        host.tiles_send(kind, |queue| update(queue, &mut maps));
    }
    if geometry_maps || (crate::perf_flags::tile_order_sync() && geometry_unmaps) {
        host.geometry_tiles_sent();
    }
    if !back.is_empty() || !ended.is_empty() {
        crate::host::retire((ended, back));
    }
}

fn update(queue: &ID3D12CommandQueue, ops: &mut [Op]) {
    let key = |o: &Op| (o.resource.as_raw() as usize, o.heap.as_ref().map_or(0, |h| h.0.as_raw() as usize));
    ops.sort_by_key(key);
    for group in ops.chunk_by(|a, b| key(a) == key(b)) {
        let coords: Vec<D3D12_TILED_RESOURCE_COORDINATE> =
            group.iter().map(|o| D3D12_TILED_RESOURCE_COORDINATE { X: o.tile, Y: 0, Z: 0, Subresource: 0 }).collect();
        let sizes: Vec<D3D12_TILE_REGION_SIZE> =
            group.iter().map(|o| D3D12_TILE_REGION_SIZE { NumTiles: o.tiles, UseBox: false.into(), ..Default::default() }).collect();
        let flags: Vec<D3D12_TILE_RANGE_FLAGS> = group
            .iter()
            .map(|o| if o.heap.is_some() { D3D12_TILE_RANGE_FLAG_NONE } else { D3D12_TILE_RANGE_FLAG_NULL })
            .collect();
        let offsets: Vec<u32> = group.iter().map(|o| o.heap.as_ref().map_or(0, |h| h.1)).collect();
        let counts: Vec<u32> = group.iter().map(|o| o.tiles).collect();
        let n = group.len() as u32;
        unsafe {
            queue.UpdateTileMappings(
                &group[0].resource,
                n,
                Some(coords.as_ptr()),
                Some(sizes.as_ptr()),
                group[0].heap.as_ref().map(|h| &h.0),
                n,
                Some(flags.as_ptr()),
                Some(offsets.as_ptr()),
                Some(counts.as_ptr()),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) struct Counts {
    pub(crate) tier: i32,
    pub(crate) buffers: u64,
    pub(crate) reserved: u64,
    pub(crate) held: u64,
    pub(crate) mapped: u64,
    pub(crate) whole: u64,
    pub(crate) refused: u64,
    pub(crate) maps: u64,
    pub(crate) unmaps: u64,
}

#[cfg(feature = "diagnostics")]
pub(crate) fn counts(class: Class) -> Counts {
    let i = class as usize;
    let get = |a: &[AtomicU64; CLASSES]| a[i].load(Ordering::Relaxed);
    Counts {
        tier: TIER.load(Ordering::Relaxed).max(0),
        buffers: get(&BUFFERS),
        reserved: get(&RESERVED),
        held: get(&HELD),
        mapped: get(&MAPPED),
        whole: get(&WHOLE),
        refused: get(&REFUSED),
        maps: MAPS[i].swap(0, Ordering::Relaxed),
        unmaps: UNMAPS[i].swap(0, Ordering::Relaxed),
    }
}

#[cfg(test)]
mod defer_tests {
    use super::{Class, DEFER_DEFAULT, DEFER_FRAMES, Defer, parse_defer};

    #[test]
    fn rt_defer_unmap_parses_defaults_and_overrides() {
        assert_eq!(DEFER_DEFAULT, Defer::Off);
        assert_eq!(parse_defer(None), Defer::Off);
        assert_eq!(parse_defer(Some("")), Defer::Off);
        assert_eq!(parse_defer(Some("off")), Defer::Off);
        assert_eq!(parse_defer(Some("0")), Defer::Off);
        assert_eq!(parse_defer(Some("never")), Defer::Never);
        assert_eq!(parse_defer(Some(" JAMAIS ")), Defer::Never);
        assert_eq!(parse_defer(Some("1")), Defer::After { frames: DEFER_FRAMES });
        assert_eq!(parse_defer(Some("on")), Defer::After { frames: DEFER_FRAMES });
        assert_eq!(parse_defer(Some("8")), Defer::After { frames: 8 });
        assert_eq!(parse_defer(Some("10000")), Defer::After { frames: 600 });
        assert_eq!(parse_defer(Some("bogus")), Defer::Off);
    }

    #[test]
    fn rt_defer_unmap_ready_waits_for_submission_and_frames() {
        let after = Defer::After { frames: DEFER_FRAMES };
        assert!(!after.ready((10, 100), 9, 200));
        assert!(!after.ready((10, 100), 10, 103));
        assert!(after.ready((10, 100), 10, 104));
        assert!(!Defer::Never.ready((10, 100), 9, 1000));
        assert!(Defer::Never.ready((10, 100), 10, 100 + DEFER_FRAMES));
        assert!(Defer::Off.ready((10, 100), 0, 0));
        assert!(Class::Structures.rt() && Class::Positions.rt() && !Class::Geometry.rt());
    }
}

#[cfg(test)]
mod no_sparse_tests {
    use super::no_sparse_setting;

    #[test]
    fn reserved_buffers_stay_sparse_for_amd_under_wine_and_off_on_other_wine_gpus() {
        assert!(!no_sparse_setting(None, false, false));
        assert!(!no_sparse_setting(None, false, true));
        assert!(no_sparse_setting(None, true, false));
        assert!(!no_sparse_setting(None, true, true));
        assert!(!no_sparse_setting(Some("0"), true, false));
        assert!(!no_sparse_setting(Some("0"), false, false));
        assert!(no_sparse_setting(Some("1"), false, true));
        assert!(no_sparse_setting(Some("1"), true, true));
        assert!(no_sparse_setting(Some("on"), false, false));
    }
}

#[cfg(test)]
mod span_tests {
    use super::{geometry_whole_fits, round_up_to_chunk, span_chunks, take_unmapped};

    #[test]
    fn geometry_whole_threshold_includes_16gb_cards_with_os_reserve_and_excludes_12gb() {
        assert!(!geometry_whole_fits(0));
        assert!(!geometry_whole_fits(8 << 30));
        assert!(!geometry_whole_fits(12 << 30));
        assert!(!geometry_whole_fits((14 << 30) - 1));
        assert!(geometry_whole_fits(14 << 30));
        assert!(geometry_whole_fits(16_064 << 20));
        assert!(geometry_whole_fits(16_338 << 20));
        assert!(geometry_whole_fits(24 << 30));
    }

    #[test]
    fn unmapped_chunks_leave_with_their_pending_mappings() {
        use std::collections::{BTreeMap, BTreeSet};
        let mut chunks = BTreeMap::from([(0, true), (1, false), (2, true), (3, false)]);
        let mut pending = BTreeSet::from([(7, 0), (7, 1), (7, 2), (8, 3)]);
        let gone = take_unmapped(&mut chunks, |&mapped| mapped);
        assert_eq!(gone, vec![1, 3]);
        for c in gone {
            pending.remove(&(7, c));
        }
        assert_eq!(chunks.into_keys().collect::<Vec<_>>(), vec![0, 2]);
        assert_eq!(pending, BTreeSet::from([(7, 0), (7, 2), (8, 3)]));
    }

    #[test]
    fn rounds_nonempty_width_without_overflow() {
        assert_eq!(round_up_to_chunk(0, 4), Some(4));
        assert_eq!(round_up_to_chunk(4, 4), Some(4));
        assert_eq!(round_up_to_chunk(5, 4), Some(8));
        assert_eq!(round_up_to_chunk(u64::MAX, 4), None);
        assert_eq!(round_up_to_chunk(1, 0), None);
    }

    #[test]
    fn span_uses_one_byte_for_zero_length_and_clamps_to_width() {
        assert_eq!(span_chunks(16, 4, 3, 0), Some((0, 0)));
        assert_eq!(span_chunks(16, 4, 3, 2), Some((0, 1)));
        assert_eq!(span_chunks(16, 4, 12, 100), Some((3, 3)));
        assert_eq!(span_chunks(16, 4, 16, 1), None);
    }

    #[test]
    fn overflowing_span_end_saturates_at_buffer_end() {
        assert_eq!(span_chunks(16, 4, 15, u64::MAX), Some((3, 3)));
        assert_eq!(span_chunks(16, 4, 8, u64::MAX), Some((2, 3)));
    }
}

#[cfg(test)]
mod pressure_tests {
    use super::{IDLE_PRESSURE_US, IDLE_US, idle_timeout_us};

    #[test]
    fn idle_timeout_shortens_only_under_pressure_and_when_switched_on() {
        assert_eq!(idle_timeout_us(false, false), IDLE_US);
        assert_eq!(idle_timeout_us(false, true), IDLE_US);
        assert_eq!(idle_timeout_us(true, false), IDLE_US);
        assert_eq!(idle_timeout_us(true, true), IDLE_PRESSURE_US);
        assert!(IDLE_PRESSURE_US < IDLE_US);
    }
}
