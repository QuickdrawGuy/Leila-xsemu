use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, PCSTR, s};

use crate::askwhy::{Ask, Who};
use crate::host::{HostList, host, transition};
use crate::sparse::{Class, Span, Sparse};

mod opt;
pub(crate) use opt::memo_answered;

fn pool_bytes() -> u64 {
    let mb = std::env::var("LEILA_RT_POSITIONS_MB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&mb| (1..4096).contains(&mb))
        .unwrap_or(POOL_MB);
    mb << 20
}

const POOL_MB: u64 = 512;

const POOL_CHUNK: u64 = 1 << 20;

fn pool_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| pool_budget_for(std::env::var("LEILA_RT_POOL_BUDGET").ok().as_deref()))
}

fn pool_budget_for(env: Option<&str>) -> bool {
    matches!(
        env.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

const WHOLE_POOL_MIN: u64 = 64 << 20;

fn whole_pool_bytes(requested: u64, budget: Option<u64>) -> u64 {
    let Some(budget) = budget.filter(|&b| b > 0) else { return requested };
    let floor = WHOLE_POOL_MIN.min(requested);
    let capped = (budget / 16).clamp(floor, requested);
    (capped & !((1 << 20) - 1)).max(requested.min(1 << 20)).min(requested)
}

const BLOCK_CHUNK: u64 = 64 << 10;

pub(crate) const SLOT_POOL: u8 = 254;
pub(crate) const SLOT_INSTANCES: u8 = leila_shader::emit::sites::SLOT_RTAS;

pub(crate) fn instances_view(slot: u8) -> Option<usize> {
    let k = slot.checked_sub(SLOT_INSTANCES)?;
    (k < leila_shader::emit::sites::RTAS_VIEWS).then_some(usize::from(k))
}

pub(crate) fn is_positions_slot(slot: u8) -> bool {
    slot == SLOT_POOL || instances_view(slot).is_some()
}

const NONE: u32 = u32::MAX;

struct Ready {
    device: ID3D12Device5,
    decode: Pass,
    positions: Pass,
    empty: ID3D12Resource,
    empty_gpu: u64,
    counts: ID3D12Resource,
    counts_gpu: u64,
    #[cfg(feature = "diagnostics")]
    counts_data: usize,
    copies: Copies,
}

struct Copies {
    _pool: ID3D12Resource,
    gpu: u64,
    triangles: Pass,
    copy: Pass,
    instances: Pass,
}

unsafe impl Send for Ready {}
unsafe impl Sync for Ready {}

static READY: OnceLock<Option<Ready>> = OnceLock::new();

fn ready() -> Option<&'static Ready> {
    if !crate::bvh::hooked() {
        return None;
    }
    READY
        .get_or_init(|| {
            let r = make_ready();
            if r.is_none() && leila_shader::emit::host_inline_rt() {
                tracing::warn!(
                    "host ray tracing: off, the title's build, rehydrate and copy calls make no structures, and the \
                     dispatches of the programs translated with host queries are dropped"
                );
            }
            r
        })
        .as_ref()
}

fn made() -> Option<&'static Ready> {
    READY.get().and_then(Option::as_ref)
}

pub fn inline_rt_switched_off() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| {
        leila_core::switch::off("LEILA_RT")
            || !host_rt_switch_on(std::env::var("LEILA_HOST_RT").ok().as_deref())
    }) || TURNED_OFF.load(Ordering::Relaxed)
}

pub fn host_inline_rt() -> bool {
    leila_shader::emit::host_inline_rt()
}

pub fn allow_no_ray_tracing() -> bool {
    leila_core::switch::on("LEILA_ALLOW_NO_RT") || leila_core::switch::off("LEILA_RT")
}

static TURNED_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn turn_off_inline_rt() {
    TURNED_OFF.store(true, Ordering::Relaxed);
}

pub(crate) fn inline_rt(device: &ID3D12Device) -> bool {
    let tier = crate::host::raytracing_tier(device).unwrap_or(0);
    if inline_rt_switched_off() {
        tracing::warn!(
            tier = %crate::host::tier_text(tier),
            "host ray tracing: off (LEILA_RT=0, LEILA_HOST_RT=0 or settings.ini ray_tracing = off): programs keep \
             their walks and every ray misses"
        );
        return false;
    }
    tier >= D3D12_RAYTRACING_TIER_1_1.0
}

fn host_rt_switch_on(value: Option<&str>) -> bool {
    !matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

fn host_rt_available() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !host_rt_switch_on(std::env::var("LEILA_HOST_RT").ok().as_deref()) {
            return false;
        }
        if !crate::bvh::hooked() {
            return false;
        }
        let Some(host) = host() else { return false };
        crate::host::raytracing_tier(&host.device).unwrap_or(0) >= D3D12_RAYTRACING_TIER_1_1.0
    })
}

fn make_ready() -> Option<Ready> {
    let _zone = leila_tracy::zone!("ray tracing: set-up");
    let host = host()?;
    if !leila_shader::emit::host_inline_rt() {
        return None;
    }
    if !host_rt_switch_on(std::env::var("LEILA_HOST_RT").ok().as_deref()) {
        tracing::warn!(
            "host ray tracing: off by LEILA_HOST_RT (picture-changing): no structures are built, ray-query \
             dispatches and the walks of the console's structures are dropped, and indirectly lit places are dark"
        );
        return None;
    }
    let tier = crate::host::raytracing_tier(&host.device).unwrap_or(0);
    TIER.store(tier as u64, Ordering::Relaxed);
    tracing::info!(tier = %crate::host::tier_text(tier), "host ray tracing: the device's ray-tracing tier");
    if !leila_shader::emit::host_inline_rt() {
        return None;
    }
    if tier < D3D12_RAYTRACING_TIER_1_1.0 {
        tracing::warn!("host ray tracing: needs tier 1.1 (inline ray queries, the tier-1.1 vertex formats)");
        return None;
    }
    let device = host.device.cast::<ID3D12Device5>().ok()?;
    let decode = pass(&host.device, "packed indices", DECODE, &DECODE_ROOT)?;
    let positions = pass(&host.device, "quantised positions", POSITIONS, &POSITIONS_ROOT)?;
    let size = pool_bytes();
    let Some(copies) = make_copies(&host.device, size) else {
        tracing::warn!(
            mb = size >> 20,
            "host ray tracing: the positions' pool or passes could not be made (its size: LEILA_RT_POSITIONS_MB)"
        );
        return None;
    };
    tracing::info!(mb = size >> 20, "host ray tracing: on, the triangles' positions are copied into a pool");
    #[cfg(feature = "diagnostics")]
    let (counts, counts_data) = match counts_heap_for(true) {
        CountsHeap::CpuShared => {
            let (counts, data) = host.shared_buffer(crate::hostmem::Pool::RayTracing, COUNTS_BYTES)?;
            unsafe { std::ptr::write_bytes(data, 0, COUNTS_BYTES as usize) };
            (counts, data as usize)
        }
        CountsHeap::DeviceLocal => unreachable!(),
    };
    #[cfg(not(feature = "diagnostics"))]
    let counts = match counts_heap_for(false) {
        CountsHeap::DeviceLocal => host.uav_buffer(crate::hostmem::Pool::RayTracing, COUNTS_BYTES)?,
        CountsHeap::CpuShared => unreachable!(),
    };
    crate::host::name(&counts, || "host ray tracing counts".into());
    let empty = make_empty(host, &device)?;
    let empty_gpu = unsafe { empty.GetGPUVirtualAddress() };
    let counts_gpu = unsafe { counts.GetGPUVirtualAddress() };
    Some(Ready {
        device,
        decode,
        positions,
        empty,
        empty_gpu,
        counts,
        counts_gpu,
        #[cfg(feature = "diagnostics")]
        counts_data,
        copies,
    })
}

fn make_copies(device: &ID3D12Device, size: u64) -> Option<Copies> {
    let triangles = pass(device, "triangle positions", triangles_source(), &TRIANGLES_ROOT)?;
    let copy = pass(device, "copies of positions", COPY, &COPY_ROOT)?;
    let instances = pass(device, "instances with their copies", INSTANCES, &INSTANCES_ROOT)?;
    const WHAT: &str = "ray tracing positions' pool";
    let sparse = Sparse::new(size, POOL_CHUNK, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, Class::Positions);
    let (size, pool) = match &sparse {
        Some(s) => {
            crate::host::note_buffer(WHAT, s.resource(), size);
            (size, s.resource().clone())
        }
        None => {
            let budgeted = pool_budget();
            let budget = budgeted.then(|| crate::cardmem::figures().map(|f| f.budget)).flatten();
            let whole = if budgeted { whole_pool_bytes(size, budget) } else { size };
            if whole != size {
                tracing::info!(
                    requested_mb = size >> 20,
                    pool_mb = whole >> 20,
                    budget_mb = budget.unwrap_or(0) >> 20,
                    "host ray tracing: the positions' pool, made whole, is capped by the card's budget \
                     (LEILA_RT_POOL_BUDGET=0 keeps LEILA_RT_POSITIONS_MB; LEILA_RT_POSITIONS_MB=<MiB> sets it)"
                );
            }
            let size = whole;
            crate::sparse::whole(Class::Positions);
            (size, buffer(size, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, WHAT)?)
        }
    };
    crate::host::name(&pool, || "host ray tracing: the positions' pool".into());
    let gpu = unsafe { pool.GetGPUVirtualAddress() };
    *ranges() = Some(Pool::new(size, sparse));
    Some(Copies { _pool: pool, gpu, triangles, copy, instances })
}

const COUNT_DWORDS: u32 = leila_shader::emit::sites::SAMPLES_AT + leila_shader::emit::sites::SAMPLES;

pub(crate) const POSITION_COUNTS_AT: u32 = 34000 / 4;
const POSITION_COUNTS: u32 = 16;
const _: () = assert!(COUNT_DWORDS <= POSITION_COUNTS_AT);

const COUNTS_DWORDS: u32 = POSITION_COUNTS_AT + POSITION_COUNTS;

const COUNTS_BYTES: u64 = (COUNTS_DWORDS as u64) * 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CountsHeap {
    DeviceLocal,
    CpuShared,
}

const fn counts_heap_for(diagnostics: bool) -> CountsHeap {
    if diagnostics {
        CountsHeap::CpuShared
    } else {
        CountsHeap::DeviceLocal
    }
}

pub(crate) struct Range {
    at: u64,
    len: u64,
    triangles: u64,
    array: bool,
    span: Option<Span>,
}

impl Drop for Range {
    fn drop(&mut self) {
        if let Some(p) = ranges().as_mut() {
            p.give(self);
        }
    }
}

struct Runs(BTreeMap<u64, u64>);

impl Runs {
    fn new(len: u64) -> Runs {
        Runs(BTreeMap::from([(0, len)]))
    }

    fn take(&mut self, len: u64) -> Option<u64> {
        let (&at, &free) = self.0.iter().find(|e| *e.1 >= len)?;
        self.0.remove(&at);
        if free > len {
            self.0.insert(at + len, free - len);
        }
        Some(at)
    }

    fn give(&mut self, at: u64, len: u64) {
        let (mut from, mut n) = (at, len);
        if let Some((&before, &l)) = self.0.range(..at).next_back()
            && before + l == at
        {
            self.0.remove(&before);
            from = before;
            n += l;
        }
        if let Some(l) = self.0.remove(&(at + len)) {
            n += l;
        }
        self.0.insert(from, n);
    }
}

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
struct Pool {
    size: u64,
    sparse: Option<Arc<Sparse>>,
    free: Runs,
    used: u64,
    most: u64,
    copies: u64,
    copy_bytes: u64,
    triangles: u64,
    arrays: u64,
    array_bytes: u64,
}

impl Pool {
    fn new(size: u64, sparse: Option<Arc<Sparse>>) -> Pool {
        Pool {
            size,
            sparse,
            free: Runs::new(size),
            used: 0,
            most: 0,
            copies: 0,
            copy_bytes: 0,
            triangles: 0,
            arrays: 0,
            array_bytes: 0,
        }
    }

    fn take(&mut self, len: u64, triangles: u64, array: bool) -> Option<Range> {
        let at = self.free.take(len)?;
        self.used += len;
        self.most = self.most.max(self.used);
        if array {
            self.arrays += 1;
            self.array_bytes += len;
        } else {
            self.copies += 1;
            self.copy_bytes += len;
            self.triangles += triangles;
        }
        Some(Range { at, len, triangles, array, span: None })
    }

    fn give(&mut self, r: &Range) {
        self.free.give(r.at, r.len);
        self.used -= r.len;
        if r.array {
            self.arrays -= 1;
            self.array_bytes -= r.len;
        } else {
            self.copies -= 1;
            self.copy_bytes -= r.len;
            self.triangles -= r.triangles;
        }
    }
}

static POOL: Mutex<Option<Pool>> = Mutex::new(None);

fn ranges() -> std::sync::MutexGuard<'static, Option<Pool>> {
    POOL.lock().unwrap_or_else(|e| e.into_inner())
}

fn allocate(len: u64, triangles: u64, array: bool) -> Option<Arc<Range>> {
    let len = len.max(16).next_multiple_of(16);
    let (taken, sparse) = {
        let mut p = ranges();
        let p = p.as_mut()?;
        (p.take(len, triangles, array), p.sparse.clone())
    };
    let r = taken.and_then(|mut r| {
        if let Some(s) = &sparse {
            r.span = Some(s.span(r.at, r.len)?);
        }
        Some(Arc::new(r))
    });
    if r.is_none() {
        POS[if array { X_ARRAYS_REFUSED } else { X_REFUSED }].fetch_add(1, Ordering::Relaxed);
    }
    r
}

fn triangles_of(d: &D3D12_RAYTRACING_GEOMETRY_DESC) -> u32 {
    let t = unsafe { d.Anonymous.Triangles };
    if t.VertexCount == 0 || t.VertexBuffer.StartAddress == 0 {
        0
    } else if t.IndexFormat == DXGI_FORMAT_UNKNOWN {
        t.VertexCount / 3
    } else {
        t.IndexCount / 3
    }
}

fn copy_len(geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> (u64, u64) {
    let triangles: u64 = geometries.iter().map(|g| u64::from(triangles_of(g))).sum();
    (4 * (geometries.len() as u64 + 2) + 36 * triangles, triangles)
}

const X_WRITTEN: usize = 0;
const X_IN_PLACE: usize = 1;
const X_TRIANGLES: usize = 2;
const X_REFUSED: usize = 3;
const X_COPIED: usize = 4;
const X_ARRAYS: usize = 5;
const X_ARRAYS_REFUSED: usize = 6;
#[cfg(feature = "diagnostics")]
const X_WITH: usize = 7;
#[cfg(feature = "diagnostics")]
const X_WITHOUT: usize = 8;
const X_ARRAYS_MOVED: usize = 9;
static POS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

fn make_empty(host: &'static crate::host::Host, device: &ID3D12Device5) -> Option<ID3D12Resource> {
    let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        ..Default::default()
    };
    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
    let structure = buffer(
        info.ResultDataMaxSizeInBytes,
        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        "ray tracing structure",
    )?;
    let scratch =
        brief_buffer(info.ScratchDataSizeInBytes.max(256), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing scratch")?;
    crate::host::name(&structure, || "host ray tracing: the empty top level".into());
    let list = host.new_list().ok()?;
    let l4 = list.list.cast::<ID3D12GraphicsCommandList4>().ok()?;
    unsafe {
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: structure.GetGPUVirtualAddress(),
            Inputs: inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
        };
        l4.BuildRaytracingAccelerationStructure(&desc, None);
    }
    list.keep(&scratch);
    list.close();
    host.execute(&[&list]);
    Some(structure)
}

#[track_caller]
fn buffer(size: u64, state: D3D12_RESOURCE_STATES, what: &'static str) -> Option<ID3D12Resource> {
    buffer_in(crate::heaps::Kind::Card, size, state, what)
}

#[track_caller]
fn brief_buffer(size: u64, state: D3D12_RESOURCE_STATES, what: &'static str) -> Option<ID3D12Resource> {
    buffer_in(crate::heaps::Kind::Brief, size, state, what)
}

#[track_caller]
fn buffer_in(
    kind: crate::heaps::Kind,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    what: &'static str,
) -> Option<ID3D12Resource> {
    let host = host()?;
    if let Some(made) = crate::heaps::buffer(
        &host.device,
        kind,
        crate::hostmem::Pool::RayTracing,
        size.max(256).next_multiple_of(256),
        state,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    ) {
        crate::host::note_buffer(what, &made, size);
        return Some(made);
    }
    crate::made::at(what, size);
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(256).next_multiple_of(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    let r = unsafe {
        host.device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)
    };
    match r {
        Ok(()) => made.inspect(|b| {
            crate::hostmem::committed(crate::hostmem::Pool::RayTracing, &heap, b);
            crate::host::note_buffer(what, b, size);
        }),
        Err(e) => {
            C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
            tracing::warn!(error = %e, size, "host ray tracing: no buffer");
            None
        }
    }
}

mod temporary {
    use super::*;

    const ALIGN: u64 = 64 << 10;
    const CACHE_BYTES: u64 = 32 << 20;
    const CACHE_COUNT: usize = 32;
    const POOL_MOST: u64 = CACHE_BYTES / 2;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(super) enum Reuse {
        Off,
        Inputs,
        Scratch,
        All,
    }

    pub(super) fn parse_reuse(raw: Option<&str>) -> Reuse {
        let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Reuse::Off;
        };
        if v == "0"
            || v.eq_ignore_ascii_case("off")
            || v.eq_ignore_ascii_case("false")
            || v.eq_ignore_ascii_case("no")
        {
            Reuse::Off
        } else if v.eq_ignore_ascii_case("inputs") || v.eq_ignore_ascii_case("input") {
            Reuse::Inputs
        } else if v.eq_ignore_ascii_case("scratch") {
            Reuse::Scratch
        } else if v == "1"
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
            || v.eq_ignore_ascii_case("all")
        {
            Reuse::All
        } else {
            Reuse::Off
        }
    }

    fn mode() -> Reuse {
        static MODE: OnceLock<Reuse> = OnceLock::new();
        let asked = *MODE.get_or_init(|| {
            let mode = parse_reuse(std::env::var("LEILA_RT_REUSE_BUFFERS").ok().as_deref());
            if mode != Reuse::Off {
                tracing::info!(?mode, "host ray tracing: temporary build buffers reused (LEILA_RT_REUSE_BUFFERS)");
            }
            mode
        });
        if asked == Reuse::Off && crate::flip::on(crate::flip::RT_LEAN) { Reuse::Inputs } else { asked }
    }

    pub(super) fn capacity_for(bytes: u64) -> Option<u64> {
        (bytes > 0 && bytes <= POOL_MOST).then(|| bytes.next_multiple_of(ALIGN))
    }

    pub(super) fn best_spare<I: Iterator<Item = u64>>(caps: I, capacity: u64) -> Option<usize> {
        caps.enumerate()
            .filter(|(_, c)| *c >= capacity && *c <= capacity.saturating_mul(2))
            .min_by_key(|(_, c)| *c)
            .map(|(i, _)| i)
    }

    struct Spare {
        resource: ID3D12Resource,
        capacity: u64,
        state: D3D12_RESOURCE_STATES,
    }
    unsafe impl Send for Spare {}

    static SPARES: Mutex<Vec<Spare>> = Mutex::new(Vec::new());

    fn rent(l: &HostList, bytes: u64, what: &'static str) -> Option<Spare> {
        let capacity = capacity_for(bytes)?;
        if let Ok(mut spares) = SPARES.try_lock() {
            if let Some(i) = best_spare(spares.iter().map(|s| s.capacity), capacity) {
                let mut found = spares.swap_remove(i);
                drop(spares);
                if found.state != D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                    unsafe {
                        l.list.ResourceBarrier(&[transition(
                            &found.resource,
                            found.state,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        )]);
                    }
                    found.state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
                }
                tracing::trace!(what, bytes, capacity = found.capacity, "host ray tracing: reused temporary buffer");
                return Some(found);
            }
        }
        brief_buffer(capacity, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, what).map(|resource| Spare {
            resource,
            capacity,
            state: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        })
    }

    struct Lease {
        spare: Option<Spare>,
        end: D3D12_RESOURCE_STATES,
    }
    unsafe impl Send for Lease {}

    impl Drop for Lease {
        fn drop(&mut self) {
            let Some(mut spare) = self.spare.take() else { return };
            spare.state = self.end;
            if spare.capacity > POOL_MOST || mode() == Reuse::Off {
                return;
            }
            let mut spare = Some(spare);
            if let Ok(mut spares) = SPARES.try_lock() {
                let total = spares.iter().map(|s| s.capacity).sum::<u64>();
                if spares.len() < CACHE_COUNT
                    && total.saturating_add(spare.as_ref().map_or(0, |s| s.capacity)) <= CACHE_BYTES
                {
                    spares.push(spare.take().expect("spare"));
                }
            }
            drop(spare);
        }
    }

    fn single(l: &HostList, bytes: u64, what: &'static str) -> Option<ID3D12Resource> {
        let resource = brief_buffer(bytes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, what)?;
        l.keep(&resource);
        Some(resource)
    }

    pub(super) fn input(l: &HostList, bytes: u64, what: &'static str) -> Option<ID3D12Resource> {
        if !matches!(mode(), Reuse::Inputs | Reuse::All) || capacity_for(bytes).is_none() {
            return single(l, bytes, what);
        }
        let Some(spare) = rent(l, bytes, what) else {
            return single(l, bytes, what);
        };
        let resource = spare.resource.clone();
        l.hold(Box::new(Lease { spare: Some(spare), end: D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE }));
        Some(resource)
    }

    pub(super) fn scratch(l: &HostList, bytes: u64, what: &'static str) -> Option<ID3D12Resource> {
        if !matches!(mode(), Reuse::Scratch | Reuse::All) || capacity_for(bytes).is_none() {
            return single(l, bytes, what);
        }
        let Some(spare) = rent(l, bytes, what) else {
            return single(l, bytes, what);
        };
        let resource = spare.resource.clone();
        l.hold(Box::new(Lease { spare: Some(spare), end: D3D12_RESOURCE_STATE_UNORDERED_ACCESS }));
        Some(resource)
    }
}

#[cfg(test)]
mod reuse_tests {
    use super::temporary::{Reuse, best_spare, capacity_for, parse_reuse};

    #[test]
    fn reuse_switch_parses_defaults_and_modes() {
        assert_eq!(parse_reuse(None), Reuse::Off);
        assert_eq!(parse_reuse(Some("")), Reuse::Off);
        assert_eq!(parse_reuse(Some("0")), Reuse::Off);
        assert_eq!(parse_reuse(Some(" OFF ")), Reuse::Off);
        assert_eq!(parse_reuse(Some("bogus")), Reuse::Off);
        assert_eq!(parse_reuse(Some("inputs")), Reuse::Inputs);
        assert_eq!(parse_reuse(Some(" Scratch ")), Reuse::Scratch);
        assert_eq!(parse_reuse(Some("1")), Reuse::All);
        assert_eq!(parse_reuse(Some("on")), Reuse::All);
        assert_eq!(parse_reuse(Some("all")), Reuse::All);
    }

    #[test]
    fn reuse_capacity_is_whole_64k_and_capped() {
        assert_eq!(capacity_for(0), None);
        assert_eq!(capacity_for(1), Some(64 << 10));
        assert_eq!(capacity_for(64 << 10), Some(64 << 10));
        assert_eq!(capacity_for((64 << 10) + 1), Some(128 << 10));
        assert_eq!(capacity_for(16 << 20), Some(16 << 20));
        assert_eq!(capacity_for((16 << 20) + 1), None);
    }

    #[test]
    fn best_spare_chooses_smallest_fitting_within_twice() {
        let caps = [2u64, 8, 4];
        assert_eq!(best_spare(caps.into_iter(), 2), Some(0));
        assert_eq!(best_spare(caps.into_iter(), 3), Some(2));
        assert_eq!(best_spare(caps.into_iter(), 5), Some(1));
        assert_eq!(best_spare(caps.into_iter(), 9), None);
        assert_eq!(best_spare(caps.into_iter(), 1), Some(0));
    }
}

static TIER: AtomicU64 = AtomicU64::new(0);

const C_BUILDS: usize = 0;
const C_UPDATES: usize = 1;
const C_REHYDRATES: usize = 2;
const C_COPIES: usize = 3;
const C_UPDATE_WITHOUT: usize = 4;
const C_TOPS: usize = 5;
const C_FREED: usize = 6;
const C_FREED_OTHER: usize = 7;
const C_COPY_WITHOUT: usize = 8;
const C_NO_MEMORY: usize = 9;
const C_NO_LIST: usize = 10;
const C_IN_PLACE: usize = 11;
const C_DECODED: usize = 12;
const C_POSITIONS: usize = 13;
const C_POSITION_VERTICES: usize = 14;
const C_CALL_BUILDS: usize = 15;
const C_CALL_REHYDRATES: usize = 16;
const C_CALL_COPIES: usize = 17;
const C_COMPACTED: usize = 18;
const C_COMPACTED_FROM: usize = 19;
const C_COMPACTED_TO: usize = 20;
const C_COMPACT_UNFLAGGED: usize = 21;
const C_COMPACT_UNREAD: usize = 22;
const C_COPY_OTHER_MODE: usize = 23;
const C_POST_ASKED: usize = 24;
const C_POST_GIVEN: usize = 25;
const C_POST_UNFLAGGED: usize = 26;
const C_POST_NO_COPY: usize = 27;
const C_POST_OTHER_TYPE: usize = 28;
const C_POST_NO_BUFFER: usize = 29;
const C_TRANSFORMS: usize = 30;
const C_PREBUILD_BOTTOM: usize = 31;
const C_PREBUILD_TOP: usize = 32;
const C_PREBUILD_CONSOLE: usize = 33;
const C_PREBUILD_STREAM: usize = 34;
const C_ENDED_WITH_MEMORY: usize = 35;
const C_ENDED_UNLEASED: usize = 36;
const C_REHYDRATE_OVER: usize = 37;
#[cfg(feature = "diagnostics")]
const C_NAMED_ENDED: usize = 38;
const C_SLABS_MADE: usize = 39;
const C_SLABS_RELEASED: usize = 40;
const C_BLOCKS_MADE: usize = 41;
const C_BLOCKS_RELEASED: usize = 42;
const C_BLOCKS_TITLE: usize = 43;
const C_LARGER: usize = 44;
const C_UNPLACED: usize = 45;
const C_FREED_NEITHER: usize = 46;
const C_ASIDE: usize = 47;
const C_SCRATCH_NONE: usize = 48;
const C_SCRATCH_NOT_OWNED: usize = 49;
const C_SCRATCH_SHORT: usize = 50;
const C_SCRATCH_UNALIGNED: usize = 51;
const C_UPDATE_RESIZED: usize = 52;
const C_DECODES_KEPT: usize = 53;
const C_UPDATE_UNSIZED: usize = 54;
const C_REFUSED: usize = 55;
static MET_AT_OPEN: AtomicU64 = AtomicU64::new(0);
const C_PREBUILD_ZERO: usize = C_REFUSED + Refusal::ALL.len();
static C: [AtomicU64; C_PREBUILD_ZERO + Refusal::ALL.len()] = [const { AtomicU64::new(0) }; C_PREBUILD_ZERO + Refusal::ALL.len()];

const P_BOUND_HOST: usize = 0;
const P_BOUND_EMPTY: usize = 1;
const P_DROPPED: usize = 2;
const P_WALKS_BOUND: usize = 3;
static P: [[AtomicU64; 4]; leila_shader::emit::sites::PROGRAMS] =
    [const { [const { AtomicU64::new(0) }; 4] }; leila_shader::emit::sites::PROGRAMS];

#[cfg(feature = "diagnostics")]
static DECLARED: Mutex<Vec<(String, [u64; 3])>> = Mutex::new(Vec::new());

fn count(hash: &str, what: usize) {
    if let Some(k) = u64::from_str_radix(hash, 16).ok().and_then(leila_shader::emit::sites::program) {
        P[k][what].fetch_add(1, Ordering::Relaxed);
        return;
    }
    #[cfg(feature = "diagnostics")]
    if what < 3 {
        let mut d = DECLARED.lock().unwrap_or_else(|e| e.into_inner());
        match d.iter_mut().find(|e| e.0 == hash) {
            Some(e) => e.1[what] += 1,
            None => {
                let mut n = [0; 3];
                n[what] = 1;
                d.push((hash.to_owned(), n));
            }
        }
    }
}
static SCRATCH_MOST: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    VertexFormat,
    IndexFormat,
    Alignment,
    NoCopy,
    Procedural,
    Layout,
    Unreadable,
    Header,
}

impl Refusal {
    const ALL: [Refusal; 8] = [
        Refusal::VertexFormat,
        Refusal::IndexFormat,
        Refusal::Alignment,
        Refusal::NoCopy,
        Refusal::Procedural,
        Refusal::Layout,
        Refusal::Unreadable,
        Refusal::Header,
    ];

    fn name(self) -> &'static str {
        match self {
            Refusal::VertexFormat => "vertex format",
            Refusal::IndexFormat => "index format",
            Refusal::Alignment => "alignment",
            Refusal::NoCopy => "no host copy",
            Refusal::Procedural => "procedural",
            Refusal::Layout => "array of pointers",
            Refusal::Unreadable => "unreadable",
            Refusal::Header => "format 16 header",
        }
    }

    fn index(self) -> usize {
        Refusal::ALL.iter().position(|r| *r == self).unwrap_or(0)
    }

    fn count(self) {
        C[C_REFUSED + self.index()].fetch_add(1, Ordering::Relaxed);
    }

    fn zero(self) {
        C[C_PREBUILD_ZERO + self.index()].fetch_add(1, Ordering::Relaxed);
    }
}

struct Structure {
    resource: ID3D12Resource,
    gpu: u64,
    size: u64,
    lease: Option<Arc<Lease>>,
    span: Option<Arc<Span>>,
    top: bool,
    updatable: bool,
    build_flags: u32,
    geom_sig: u64,
    holds: Option<Arc<Holds>>,
    range: Option<Arc<Range>>,
    ranges: Option<Arc<Vec<Arc<Range>>>>,
    compactable: bool,
    compacted: Option<(Arc<PostBuild>, u32)>,
    updated: Option<(Arc<PostBuild>, u32)>,
    indices: Option<Arc<Kept>>,
}

struct Kept {
    resource: ID3D12Resource,
    at: Vec<(usize, u64, u32, bool)>,
}

unsafe impl Send for Kept {}
unsafe impl Sync for Kept {}

impl Kept {
    fn takes(&self, decodes: &[(usize, (u64, u64), u32, bool, u32)]) -> bool {
        same_decodes(&self.at, decodes)
    }
}

fn same_decodes(at: &[(usize, u64, u32, bool)], decodes: &[(usize, (u64, u64), u32, bool, u32)]) -> bool {
    at.len() == decodes.len() && at.iter().zip(decodes).all(|(k, d)| k.0 == d.0 && k.2 == d.2 && k.3 == d.3)
}

impl Structure {
    fn qword(slot: &(Arc<PostBuild>, u32)) -> u64 {
        unsafe { std::ptr::read_volatile(slot.0.data.cast::<u64>().add(slot.1 as usize)) }
    }

    fn compacted_size(&self) -> Option<u64> {
        let n = [&self.updated, &self.compacted].into_iter().flatten().map(Self::qword).find(|&n| n != 0)?;
        (n <= self.size).then_some(n)
    }

    fn resized(&self) -> bool {
        let written = |slot: &Option<(Arc<PostBuild>, u32)>| slot.as_ref().map(Self::qword).filter(|&n| n != 0);
        matches!((written(&self.updated), written(&self.compacted)), (Some(update), Some(build)) if update != build)
    }
}

struct PostBuild {
    resource: ID3D12Resource,
    data: *mut u8,
}

unsafe impl Send for PostBuild {}
unsafe impl Sync for PostBuild {}

unsafe impl Send for Structure {}

static MAP: std::sync::RwLock<Option<BTreeMap<u64, Structure>>> = std::sync::RwLock::new(None);

static SLOTS: Mutex<BTreeMap<u64, (Arc<PostBuild>, usize)>> = Mutex::new(BTreeMap::new());

pub(crate) fn size_copied(l: &HostList, to: usize, from: usize, len: u64) -> bool {
    if len != 8 {
        return false;
    }
    let Some((post, at)) = SLOTS.lock().unwrap_or_else(|e| e.into_inner()).get(&(from as u64)).cloned() else {
        return false;
    };
    l.defer_write(to as *mut u8, crate::queue::Written::Mapped(at), 8);
    l.hold(Box::new(post));
    C[C_POST_GIVEN].fetch_add(1, Ordering::Relaxed);
    true
}

fn map() -> std::sync::RwLockWriteGuard<'static, Option<BTreeMap<u64, Structure>>> {
    MAP.write().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn map_read() -> std::sync::RwLockReadGuard<'static, Option<BTreeMap<u64, Structure>>> {
    MAP.read().unwrap_or_else(|e| e.into_inner())
}

static BOTTOMS: AtomicU64 = AtomicU64::new(1);

#[allow(clippy::type_complexity)]
fn bottom(s: &Structure) -> Option<(u64, usize, usize, Option<(u64, u32, u32)>)> {
    use windows::core::Interface;
    (!s.top).then(|| {
        (
            s.gpu,
            s.resource.as_raw() as usize,
            s.range.as_ref().map_or(0, |r| Arc::as_ptr(r) as usize),
            s.span.as_ref().map(|p| p.chunks()),
        )
    })
}

fn put(m: &mut BTreeMap<u64, Structure>, at: u64, s: Structure) -> Option<Structure> {
    let new = bottom(&s);
    #[cfg(feature = "diagnostics")]
    with(&ENDED, |e| e.remove(&at));
    let old = m.insert(at, s);
    if new != old.as_ref().and_then(bottom) {
        BOTTOMS.fetch_add(1, Ordering::Relaxed);
    }
    old
}

fn gone(m: &mut BTreeMap<u64, Structure>, at: u64) -> Option<Structure> {
    let old = m.remove(&at);
    if old.as_ref().is_some_and(|s| !s.top) {
        BOTTOMS.fetch_add(1, Ordering::Relaxed);
    }
    old
}

static LOST_STANDING: AtomicU64 = AtomicU64::new(0);
static KEPT_STANDING: AtomicU64 = AtomicU64::new(0);

fn keep_refused_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_RT_KEEP_REFUSED"))
}

fn keeps_standing(on: bool, flags: u32, standing: (bool, bool)) -> bool {
    on && flags & 0x20 != 0 && standing == (false, true)
}

fn refused_at(m: &mut BTreeMap<u64, Structure>, dest: u64, flags: u32) -> Option<Structure> {
    let s = m.get(&dest)?;
    if keeps_standing(keep_refused_on(), flags, (s.top, s.updatable)) {
        KEPT_STANDING.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    LOST_STANDING.fetch_add(1, Ordering::Relaxed);
    gone(m, dest)
}

fn refused_job_at(m: &mut BTreeMap<u64, Structure>, job: &Job) -> Option<Structure> {
    let same = m.get(&job.dest).is_some_and(|s| {
        update_compatible((s.top, s.updatable, s.build_flags, s.geom_sig), job.top, job.flags, job_geom_signature(job))
    });
    refused_at(m, job.dest, if same { job.flags } else { 0 })
}

const AT_ONCE: u32 = 40;
const TURN: u32 = 60;

pub(crate) fn line() {
    static LAST: Mutex<(u64, u32, u32)> = Mutex::new((0, 0, 0));
    if cfg!(feature = "diagnostics") {
        return;
    }
    if C[C_CALL_BUILDS].load(Ordering::Relaxed) + C[C_CALL_REHYDRATES].load(Ordering::Relaxed) == 0 {
        return;
    }
    let c = |i: usize| C[i].load(Ordering::Relaxed);
    let mut why: Vec<(&str, u64)> =
        Refusal::ALL.iter().enumerate().map(|(i, r)| (r.name(), c(C_REFUSED + i))).collect();
    why.extend([
        ("no buffer", c(C_NO_MEMORY)),
        ("no list", c(C_NO_LIST)),
        ("larger than its range", c(C_LARGER)),
        ("no range", c(C_UNPLACED)),
        ("scratch", c(C_SCRATCH_NONE) + c(C_SCRATCH_NOT_OWNED) + c(C_SCRATCH_SHORT) + c(C_SCRATCH_UNALIGNED)),
        ("triangle copies", POS[X_REFUSED].load(Ordering::Relaxed)),
        ("copy of none", c(C_COPY_WITHOUT)),
        ("instance arrays", POS[X_ARRAYS_REFUSED].load(Ordering::Relaxed)),
    ]);
    let (lost, kept) = (LOST_STANDING.load(Ordering::Relaxed), KEPT_STANDING.load(Ordering::Relaxed));
    let faults = lost + kept + why.iter().map(|w| w.1).sum::<u64>();
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        last.1 += 1;
        let new = faults != last.0 && last.2 < AT_ONCE;
        if !new && last.1 % TURN != 1 {
            return;
        }
        last.2 += u32::from(new);
        last.0 = faults;
    }
    let (mut bottoms, mut tops, mut bytes) = (0u32, 0u32, 0u64);
    if let Some(m) = map_read().as_ref() {
        for s in m.values() {
            if s.top { tops += 1 } else { bottoms += 1 }
            bytes += s.size;
        }
    }
    tracing::info!(
        "ray structures: {bottoms} bottom and {tops} top alive ({} MB); since the start: {} built, {} updated, {} \
         prebuilt ({} over one that stood), {} ended with their memory; refused: {}; of those that stood {lost} lost, \
         {kept} kept",
        bytes >> 20,
        c(C_BUILDS),
        c(C_UPDATES),
        c(C_REHYDRATES),
        c(C_REHYDRATE_OVER),
        c(C_ENDED_WITH_MEMORY),
        refusals(&why),
    );
}

fn refusals(why: &[(&str, u64)]) -> String {
    let met: Vec<String> = why.iter().filter(|w| w.1 != 0).map(|(name, n)| format!("{name} {n}")).collect();
    if met.is_empty() { "none".to_owned() } else { met.join(", ") }
}

#[cfg(test)]
mod refused_tests {
    use super::*;

    #[test]
    fn only_a_refused_update_of_a_bottom_level_keeps_what_stood() {
        let (update, full) = (0x20 | ALLOW_UPDATE, ALLOW_UPDATE);
        assert!(keeps_standing(true, update, (false, true)));
        assert!(!keeps_standing(false, update, (false, true)), "off");
        assert!(!keeps_standing(true, full, (false, true)), "a full build may be another mesh");
        assert!(!keeps_standing(true, update, (false, false)), "takes no updates");
        assert!(!keeps_standing(true, update, (true, true)), "a top level");
    }

    #[test]
    fn the_line_names_only_what_was_refused() {
        assert_eq!(refusals(&[("a", 0), ("b", 0)]), "none");
        assert_eq!(refusals(&[("a", 2), ("b", 0), ("c", 1)]), "a 2, c 1");
    }
}

fn live_parts<'a, I, B, L, S, R, K>(
    items: I,
    cap: usize,
    key: K,
) -> (Vec<u64>, Vec<u32>, Vec<B>, Vec<L>, Vec<S>, Vec<R>)
where
    I: IntoIterator<
        Item = (
            bool,
            u64,
            u64,
            u32,
            &'a B,
            Option<&'a L>,
            Option<&'a S>,
            Option<&'a R>,
        ),
    >,
    B: Clone + 'a,
    L: Clone + 'a,
    S: Clone + 'a,
    R: Clone + 'a,
    K: Fn(&B) -> usize,
{
    let mut table = Vec::with_capacity(cap * 2);
    let mut offsets = Vec::with_capacity(cap);
    let mut buffers = Vec::with_capacity(32);
    let mut leases = Vec::with_capacity(cap);
    let mut spans = Vec::with_capacity(cap);
    let mut ranges = Vec::with_capacity(cap);
    let mut seen = crate::host::FastSet::default();
    for (top, address, gpu, offset, buffer, lease, span, range) in items {
        if top {
            continue;
        }
        table.extend_from_slice(&[address, gpu]);
        offsets.push(offset);
        if seen.insert(key(buffer)) {
            buffers.push(buffer.clone());
        }
        if let Some(lease) = lease {
            leases.push(lease.clone());
        }
        if let Some(span) = span {
            spans.push(span.clone());
        }
        if let Some(range) = range {
            ranges.push(range.clone());
        }
    }
    (table, offsets, buffers, leases, spans, ranges)
}

struct Live {
    table: Vec<u64>,
    offsets: Vec<u32>,
    gpu: Option<LiveGpu>,
    holds: Arc<Holds>,
    ranges: Arc<Vec<Arc<Range>>>,
}

fn live_slab_for(asked: Option<&str>) -> bool {
    !matches!(
        asked.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

fn live_slab_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| live_slab_for(std::env::var("LEILA_RT_LIVE_SLAB").ok().as_deref()))
}

fn live_table_layout(table_words: usize, offset_words: usize) -> (u64, u64) {
    let table_bytes = (table_words as u64 * 8).max(16);
    let offsets_at = table_bytes.next_multiple_of(256);
    let offsets_bytes = (offset_words as u64 * 4).max(16);
    (offsets_at, (offsets_at + offsets_bytes).next_multiple_of(256))
}

#[cfg(test)]
#[test]
fn live_table_slices_keep_both_arrays_apart_on_256_bytes() {
    assert_eq!(live_table_layout(0, 0), (256, 512));
    assert_eq!(live_table_layout(6, 3), (256, 512));
    let (at, total) = live_table_layout(80, 40);
    assert_eq!((at, total), (768, 1024));
    assert!(at >= 80 * 8 && total >= at + 40 * 4);
}

const LIVE_SLAB_MIN: u64 = 2 << 20;

struct LiveSlab {
    resource: Option<ID3D12Resource>,
    data: *mut u8,
    gpu: u64,
    cap: u64,
}
unsafe impl Send for LiveSlab {}
unsafe impl Sync for LiveSlab {}

impl Drop for LiveSlab {
    fn drop(&mut self) {
        if let Some(resource) = self.resource.take() {
            crate::host::retire(resource);
        }
    }
}

static LIVE_SLAB: Mutex<Option<(Arc<LiveSlab>, u64)>> = Mutex::new(None);

struct LiveGpu {
    slab: Arc<LiveSlab>,
    table_gpu: u64,
    offsets_gpu: u64,
}

fn upload_live_tables(table: &[u64], offsets: &[u32]) -> Option<LiveGpu> {
    let (offsets_at, total) = live_table_layout(table.len(), offsets.len());
    crate::traffic::add(crate::traffic::RT_TABLES, total);
    let mut cur = LIVE_SLAB.lock().unwrap_or_else(|e| e.into_inner());
    let at = match cur.as_mut() {
        Some((slab, used)) if *used + total <= slab.cap => {
            let at = *used;
            *used += total;
            Some((slab.clone(), at))
        }
        _ => None,
    };
    let (slab, at) = match at {
        Some(found) => found,
        None => {
            let host = host()?;
            let cap = total.max(LIVE_SLAB_MIN);
            let (resource, data) = host
                .card_mapped_buffer(crate::hostmem::Pool::RayTracing, cap)
                .or_else(|| host.upload_buffer(crate::hostmem::Pool::RayTracing, cap))?;
            crate::host::name(&resource, || "host ray tracing: bottom-level table slab".into());
            let gpu = unsafe { resource.GetGPUVirtualAddress() };
            let slab = Arc::new(LiveSlab { resource: Some(resource), data, gpu, cap });
            *cur = Some((slab.clone(), total));
            (slab, 0)
        }
    };
    drop(cur);
    unsafe {
        let base = slab.data.add(at as usize);
        std::ptr::write_bytes(base, 0, 16);
        std::ptr::copy_nonoverlapping(table.as_ptr().cast::<u8>(), base, table.len() * 8);
        let o = base.add(offsets_at as usize);
        std::ptr::write_bytes(o, 0, 16);
        std::ptr::copy_nonoverlapping(offsets.as_ptr().cast::<u8>(), o, offsets.len() * 4);
    }
    let base = slab.gpu + at;
    Some(LiveGpu { slab, table_gpu: base, offsets_gpu: base + offsets_at })
}
unsafe impl Send for Live {}
unsafe impl Sync for Live {}

static TABLES: AtomicU64 = AtomicU64::new(0);

static LIVE: Mutex<Option<(u64, Arc<Live>)>> = Mutex::new(None);

fn live() -> Arc<Live> {
    if let Some(live) = opt::live_lean() {
        return live;
    }
    let mut kept = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let (at, table, offsets, buffers, leases, spans, ranges) = {
        let m = map_read();
        let at = BOTTOMS.load(Ordering::Relaxed);
        if let Some((made_at, live)) = kept.as_ref()
            && *made_at == at
        {
            return live.clone();
        }
        let cap = m.as_ref().map_or(0, |m| m.len());
        let items = m
            .as_ref()
            .into_iter()
            .flat_map(|m| m.iter())
            .map(|(&address, s)| {
                (
                    s.top,
                    address,
                    s.gpu,
                    s.range.as_ref().map_or(NONE, |r| r.at as u32),
                    &s.resource,
                    s.lease.as_ref(),
                    s.span.as_ref(),
                    s.range.as_ref(),
                )
            });
        let (table, offsets, buffers, leases, spans, ranges) =
            live_parts(items, cap, |r: &ID3D12Resource| r.as_raw() as usize);
        (at, table, offsets, buffers, leases, spans, ranges)
    };
    let gpu = live_slab_on().then(|| upload_live_tables(&table, &offsets)).flatten();
    let live = Arc::new(Live {
        table,
        offsets,
        gpu,
        ranges: Arc::new(ranges),
        holds: Arc::new(Holds { buffers, leases, spans }),
    });
    TABLES.fetch_add(1, Ordering::Relaxed);
    let old = kept.replace((at, live.clone()));
    drop(kept);
    drop(old);
    live
}

struct Holds {
    #[allow(dead_code)]
    buffers: Vec<ID3D12Resource>,
    #[allow(dead_code)]
    leases: Vec<Arc<Lease>>,
    #[allow(dead_code)]
    spans: Vec<Arc<Span>>,
}
unsafe impl Send for Holds {}
unsafe impl Sync for Holds {}

struct Held(#[allow(dead_code)] Arc<Holds>);
unsafe impl Send for Held {}

fn keep_holds(list: &HostList, holds: &Arc<Holds>) {
    if list.first(Arc::as_ptr(holds) as usize) {
        list.hold(Box::new(Held(holds.clone())));
    }
}

fn keep_span(list: &HostList, span: &Option<Arc<Span>>) {
    if let Some(span) = span
        && list.first(Arc::as_ptr(span) as usize)
    {
        list.hold(Box::new(span.clone()));
    }
}

fn keep_once<T: Send + Sync + 'static>(list: &HostList, thing: &Arc<T>) {
    if list.first(Arc::as_ptr(thing) as usize) {
        list.hold(Box::new(thing.clone()));
    }
}

fn end_at(at: u64) {
    let gone = map().as_mut().and_then(|m| gone(m, at));
    C[if gone.is_some() { C_FREED } else { C_FREED_OTHER }].fetch_add(1, Ordering::Relaxed);
    ended(at, gone);
}

fn ended(at: u64, gone: Option<Structure>) {
    if let Some(old) = heap_slots().as_mut().and_then(|s| s.built.remove(&at)) {
        crate::host::retire(old);
    }
    #[cfg(feature = "diagnostics")]
    {
        with(&MADE, |m| m.remove(&at));
        with(&TOPS, |m| m.remove(&at));
    }
    if fence_publish() {
        if let Some(gone) = gone {
            crate::host::retire(gone);
        }
    } else {
        drop(gone);
    }
}

pub(crate) fn released(at: usize, len: usize) {
    if made().is_none() || len == 0 {
        return;
    }
    let (from, to) = (at as u64, at as u64 + len as u64);
    let ended_here: Vec<(u64, Structure)> = {
        let mut m = map();
        let Some(m) = m.as_mut() else { return };
        let names: Vec<u64> = m.range(from..to).map(|(&a, _)| a).collect();
        names.into_iter().filter_map(|a| gone(m, a).map(|s| (a, s))).collect()
    };
    for (name, s) in ended_here {
        C[C_ENDED_WITH_MEMORY].fetch_add(1, Ordering::Relaxed);
        if s.lease.is_none() {
            C[C_ENDED_UNLEASED].fetch_add(1, Ordering::Relaxed);
        }
        if s.top {
            arrays_end(name, 1);
        }
        #[cfg(feature = "diagnostics")]
        with(&ENDED, |e| e.insert(name, ()));
        ended(name, Some(s));
    }
}

pub(crate) fn structure(list: &HostList, title: Option<u64>, hash: &str, view: u32) -> Option<(u64, u64)> {
    #[cfg(feature = "diagnostics")]
    if let (Some(t), Some(k)) = (title, u64::from_str_radix(hash, 16).ok().and_then(leila_shader::emit::sites::program)) {
        with(&BOUND_TOPS, |m| m.insert((k, view), t));
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = view;
    let ready = made();
    let Some(ready) = ready else {
        count(hash, P_DROPPED);
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                "host ray tracing: a program translated with ray queries is dispatched before the host side is ready \
                 (no builder call yet, the builder not hooked, the tier refused, or turned off by LEILA_HOST_RT=0): \
                 its dispatches are dropped until it is"
            );
        });
        return None;
    };
    list.note_rt_read();
    let pool = ready.copies.gpu;
    if crate::ablate::misses(hash) && !drop_unbuilt() {
        crate::ablate::did(crate::flip::RAYS_MISS, 1);
        list.keep(&ready.empty);
        return Some((ready.empty_gpu, pool));
    }
    if let Some(title) = title
        && let Some(s) = map_read().as_ref().and_then(|m| m.get(&title)).filter(|s| s.top)
    {
        list.keep(&s.resource);
        keep_span(list, &s.span);
        if let Some(holds) = &s.holds {
            keep_holds(list, holds);
        }
        if let Some(r) = &s.ranges {
            keep_once(list, r);
        }
        let array = match &s.range {
            Some(r) => {
                keep_once(list, r);
                pool + r.at
            }
            None => pool,
        };
        count(hash, P_BOUND_HOST);
        return Some((s.gpu, array));
    }
    if drop_unbuilt()
        && let Some(t) = title.filter(|&t| t != 0 && in_structure_memory(t))
    {
        count(hash, P_DROPPED);
        dropped_unbuilt(hash, t, "a top level in the title's structure memory not built yet");
        return None;
    }
    list.keep(&ready.empty);
    count(hash, P_BOUND_EMPTY);
    Some((ready.empty_gpu, pool))
}

const SLAB: u64 = 4 << 20;

const SLAB_OWN: u64 = SLAB / 2;

struct Slab {
    resource: ID3D12Resource,
    gpu: u64,
    len: u64,
    free: Runs,
    used: u64,
}

struct Slabs {
    by_id: BTreeMap<u64, Slab>,
    next: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    leases: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    leased: u64,
}

unsafe impl Send for Slabs {}

static SLABS: Mutex<Slabs> = Mutex::new(Slabs { by_id: BTreeMap::new(), next: 0, leases: 0, leased: 0 });

fn slabs() -> std::sync::MutexGuard<'static, Slabs> {
    SLABS.lock().unwrap_or_else(|e| e.into_inner())
}

struct Lease {
    slab: u64,
    at: u64,
    len: u64,
    resource: ID3D12Resource,
    gpu: u64,
}

unsafe impl Send for Lease {}

impl Lease {
    fn take(size: u64) -> Option<Lease> {
        let len = size.max(1).next_multiple_of(256);
        let mut s = slabs();
        let found = if len > SLAB_OWN {
            None
        } else {
            s.by_id.iter_mut().find_map(|(&id, b)| b.free.take(len).map(|at| (id, at)))
        };
        let (id, at) = match found {
            Some(f) => f,
            None => {
                let whole = if len > SLAB_OWN { len } else { SLAB };
                let (resource, _) = structure_buffer(whole, "ray tracing prebuilt structures", false)?;
                crate::host::name(&resource, || "host ray tracing: prebuilt structures".into());
                let gpu = unsafe { resource.GetGPUVirtualAddress() };
                let mut free = Runs::new(whole);
                let at = free.take(len)?;
                let id = s.next;
                s.next += 1;
                s.by_id.insert(id, Slab { resource, gpu, len: whole, free, used: 0 });
                C[C_SLABS_MADE].fetch_add(1, Ordering::Relaxed);
                (id, at)
            }
        };
        let b = s.by_id.get_mut(&id)?;
        b.used += len;
        let (resource, gpu) = (b.resource.clone(), b.gpu + at);
        s.leases += 1;
        s.leased += len;
        Some(Lease { slab: id, at, len, resource, gpu })
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let emptied = {
            let mut s = slabs();
            s.leases -= 1;
            s.leased -= self.len;
            match s.by_id.get_mut(&self.slab) {
                Some(b) => {
                    b.free.give(self.at, self.len);
                    b.used -= self.len;
                    if b.used == 0 { s.by_id.remove(&self.slab) } else { None }
                }
                None => None,
            }
        };
        if let Some(b) = emptied {
            C[C_SLABS_RELEASED].fetch_add(1, Ordering::Relaxed);
            crate::host::retire(b.resource);
        }
    }
}

#[cfg(feature = "diagnostics")]
fn slab_counts() -> (u64, u64, usize, u64, usize) {
    let s = slabs();
    let own = s.by_id.values().filter(|b| b.len != SLAB).count();
    (s.leases, s.leased, s.by_id.len(), s.by_id.values().map(|b| b.len).sum(), own)
}

struct Block {
    resource: ID3D12Resource,
    sparse: Option<Arc<Sparse>>,
    len: u64,
    width: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    arena: bool,
}

struct Blocks {
    by_gpu: BTreeMap<u64, Block>,
    title: BTreeSet<u64>,
}

unsafe impl Send for Blocks {}

static BLOCKS: Mutex<Blocks> = Mutex::new(Blocks { by_gpu: BTreeMap::new(), title: BTreeSet::new() });

fn blocks() -> std::sync::MutexGuard<'static, Blocks> {
    BLOCKS.lock().unwrap_or_else(|e| e.into_inner())
}

const ASIDE_MOST: usize = 16;

fn structure_buffer(size: u64, what: &'static str, reserved: bool) -> Option<(ID3D12Resource, Option<Arc<Sparse>>)> {
    const STATE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE;
    let mut aside = Vec::new();
    loop {
        let sparse = if reserved { Sparse::new(size, BLOCK_CHUNK, STATE, Class::Structures) } else { None };
        let made = match sparse {
            Some(s) => {
                crate::host::note_buffer(what, s.resource(), size);
                (s.resource().clone(), Some(s))
            }
            None => {
                if reserved {
                    crate::sparse::whole(Class::Structures);
                }
                (buffer(size, STATE, what)?, None)
            }
        };
        let (gpu, width) = unsafe { (made.0.GetGPUVirtualAddress(), made.0.GetDesc().Width) };
        if !crate::pager::meets_window(gpu, width) {
            return Some(made);
        }
        C[C_ASIDE].fetch_add(1, Ordering::Relaxed);
        if aside.len() >= ASIDE_MOST {
            tracing::warn!(
                tries = ASIDE_MOST + 1,
                size,
                "host ray tracing: every structure buffer made met streamed memory's address range; none is made"
            );
            return None;
        }
        aside.push(made);
    }
}

pub(crate) fn block(size: u64, title: impl FnOnce(u64) -> u64) -> u64 {
    if ready().is_none() {
        return title(size);
    }
    let Some((resource, sparse)) = structure_buffer(size, "ray tracing structure memory", true) else {
        C[C_BLOCKS_TITLE].fetch_add(1, Ordering::Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                size,
                "host ray tracing: no buffer for a block of the title's structure memory; the title's function makes it \
                 in title memory, and no structure is built in it"
            );
        });
        let at = title(size);
        if at != 0 {
            blocks().title.insert(at);
        }
        return at;
    };
    crate::host::name(&resource, || format!("host ray tracing: structure memory, {size} bytes"));
    let (gpu, width) = unsafe { (resource.GetGPUVirtualAddress(), resource.GetDesc().Width) };
    blocks().by_gpu.insert(gpu, Block { resource, sparse, len: size, width, arena: false });
    C[C_BLOCKS_MADE].fetch_add(1, Ordering::Relaxed);
    tracing::trace!(at = format_args!("{gpu:#x}"), size, "host ray tracing: a block of the title's structure memory made");
    gpu
}

pub(crate) fn freed(at: u64) -> bool {
    if at == 0 || made().is_none() {
        return true;
    }
    if crate::bvh::in_arena(at) && crate::bvh::handed_out(at) != 0 {
        end_at(at);
        arrays_end(at, 1);
        return true;
    }
    let (block, title) = {
        let mut b = blocks();
        match b.by_gpu.remove(&at) {
            Some(block) => (Some(block), false),
            None => (None, b.title.remove(&at)),
        }
    };
    if let Some(block) = block {
        let ended_here: Vec<(u64, Structure)> = {
            let mut m = map();
            m.as_mut().map_or_else(Vec::new, |m| {
                let names: Vec<u64> = m.range(at..at + block.len).map(|(&a, _)| a).collect();
                names.into_iter().filter_map(|a| gone(m, a).map(|s| (a, s))).collect()
            })
        };
        for (name, s) in ended_here {
            ended(name, Some(s));
        }
        arrays_end(at, block.len);
        C[C_BLOCKS_RELEASED].fetch_add(1, Ordering::Relaxed);
        crate::host::retire((block.resource, block.sparse));
        return false;
    }
    if !title {
        C[C_FREED_NEITHER].fetch_add(1, Ordering::Relaxed);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                "host ray tracing: the title frees structure memory at an address that is neither a range its arena \
                 handed out nor a block; the title's function frees it (the first 8 are said)"
            );
        }
        end_at(at);
        arrays_end(at, 1);
    }
    true
}

#[allow(clippy::type_complexity)]
fn range_at(dest: u64) -> Option<(ID3D12Resource, u64, Option<(Arc<Sparse>, u64)>)> {
    let in_arena = crate::bvh::in_arena(dest);
    let handed = if in_arena { crate::bvh::handed_out(dest) } else { 0 };
    let mut b = blocks();
    let (&base, block) = b.by_gpu.range_mut(..=dest).next_back()?;
    if dest >= base + block.len {
        return None;
    }
    let range = if in_arena {
        block.arena = true;
        handed
    } else if dest == base {
        block.len
    } else {
        0
    };
    Some((block.resource.clone(), range, block.sparse.clone().map(|s| (s, dest - base))))
}

fn placed(dest: u64, need: u64, what: &'static str) -> Option<(ID3D12Resource, Option<Arc<Span>>)> {
    let refuse = |why: Option<usize>| {
        if let Some(why) = why {
            C[why].fetch_add(1, Ordering::Relaxed);
        }
        if let Some(old) = map().as_mut().and_then(|m| refused_at(m, dest, 0))
            && fence_publish()
        {
            crate::host::retire(old);
        }
        None
    };
    match range_at(dest) {
        None | Some((_, 0, _)) => refuse(Some(C_UNPLACED)),
        Some((_, range, _)) if need > range => {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    at = format_args!("{dest:#x}"),
                    host = need,
                    range,
                    what,
                    "host ray tracing: a structure's host size is larger than the range the title gave it; refused \
                     (the first 8 are said)"
                );
            }
            refuse(Some(C_LARGER))
        }
        Some((block, _, None)) => Some((block, None)),
        Some((block, _, Some((sparse, at)))) => match sparse.span(at, need) {
            Some(span) => Some((block, Some(Arc::new(span)))),
            None => refuse(None),
        },
    }
}

pub(crate) fn window_opened(base: u64, len: u64) {
    let meets = |gpu: u64, width: u64| gpu < base + len && base < gpu + width;
    let blocks = blocks().by_gpu.iter().filter(|(g, b)| meets(**g, b.width)).count();
    let slabs = slabs().by_id.values().filter(|b| meets(b.gpu, b.len)).count();
    let n = (blocks + slabs) as u64;
    if n > 0 {
        MET_AT_OPEN.fetch_add(n, Ordering::Relaxed);
        tracing::warn!(
            n,
            "host ray tracing: structure buffers made before streamed memory's range was reserved meet it"
        );
    }
}

#[cfg(feature = "diagnostics")]
fn block_counts() -> (u64, u64, u64, u64) {
    let b = blocks();
    let (arena, other): (Vec<&Block>, Vec<&Block>) = b.by_gpu.values().partition(|b| b.arena);
    let bytes = |v: &[&Block]| v.iter().map(|b| b.width).sum::<u64>();
    (arena.len() as u64, bytes(&arena), other.len() as u64, bytes(&other))
}

#[derive(Clone)]
struct Shown {
    resource: ID3D12Resource,
    gpu: u64,
    span: Option<Arc<Span>>,
    holds: Option<Arc<Holds>>,
}

#[derive(Default)]
struct Slots {
    by_handle: HashMap<u64, (u64, Option<Shown>)>,
    built: HashMap<u64, Shown>,
}

unsafe impl Send for Slots {}

static HEAP_SLOTS: Mutex<Option<Slots>> = Mutex::new(None);

fn heap_slots() -> std::sync::MutexGuard<'static, Option<Slots>> {
    HEAP_SLOTS.lock().unwrap_or_else(|e| e.into_inner())
}

const H_RETIRED: usize = 0;
const H_RUN: usize = 1;
const H_UNREADY: usize = 2;
const H_DISPATCHES: usize = 3;
const H_NONE_SHOWN: usize = 4;
static H: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

pub(crate) fn show(handle: u64, title: u64, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<ID3D12Resource> {
    let mut s = heap_slots();
    let s = s.get_or_insert_with(Slots::default);
    let shown = s.built.get(&title).cloned().or_else(|| {
        made().map(|r| Shown {
            resource: r.empty.clone(),
            gpu: r.empty_gpu,
            span: None,
            holds: None,
        })
    });
    let Some(shown) = shown else {
        H[H_UNREADY].fetch_add(1, Ordering::Relaxed);
        s.by_handle.insert(handle, (title, None));
        return None;
    };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV { Location: shown.gpu },
        },
    };
    let host = host()?;
    unsafe { host.device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at) };
    crate::shows::wrote(at, None, "as a structure's view");
    let resource = shown.resource.clone();
    if let Some((_, Some(old))) = s.by_handle.insert(handle, (title, Some(shown))) {
        crate::host::retire(old);
    }
    Some(resource)
}

fn fence_publish() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = fence_publish_for(std::env::var("LEILA_RT_FENCE_PUBLISH").ok().as_deref());
        if on {
            tracing::info!("host ray tracing: fence-gated generation publication (LEILA_RT_FENCE_PUBLISH)");
        }
        on
    })
}

fn fence_publish_for(raw: Option<&str>) -> bool {
    raw.map(str::trim)
        .map(|v| v.eq_ignore_ascii_case("1") || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes"))
        .unwrap_or(false)
}

fn shown_built(
    l: &HostList,
    dest: u64,
    resource: &ID3D12Resource,
    gpu: u64,
    span: &Option<Arc<Span>>,
    holds: &Option<Arc<Holds>>,
) {
    if !fence_publish() {
        let mut s = heap_slots();
        if let Some(s) = s.as_mut()
            && s.built.get(&dest).is_some_and(|b| b.gpu == gpu)
        {
            let shown = s.built.get_mut(&dest).into_iter().chain(
                s.by_handle.values_mut().filter(|(t, _)| *t == dest).filter_map(|(_, now)| now.as_mut()),
            );
            for now in shown.filter(|n| n.gpu == gpu) {
                if let Some(old) = std::mem::replace(&mut now.holds, holds.clone()) {
                    crate::host::retire(old);
                }
                if let Some(old) = std::mem::replace(&mut now.span, span.clone()) {
                    crate::host::retire(old);
                }
            }
            return;
        }
    }
    let shown = Shown { resource: resource.clone(), gpu, span: span.clone(), holds: holds.clone() };
    l.defer_host(move || {
        H[H_RETIRED].fetch_add(1, Ordering::Relaxed);
        crate::host::retire(Remake { dest, shown: Some(shown.clone()) });
    });
}

struct Remake {
    dest: u64,
    shown: Option<Shown>,
}

impl Drop for Remake {
    fn drop(&mut self) {
        let Some(shown) = self.shown.take() else { return };
        H[H_RUN].fetch_add(1, Ordering::Relaxed);
        let gpu = shown.gpu;
        let fence = fence_publish();
        let mut retired: Vec<Shown> = Vec::new();
        let handles: Vec<u64> = {
            let mut s = heap_slots();
            let s = s.get_or_insert_with(Slots::default);
            if fence {
                for (_, (title, now)) in s.by_handle.iter_mut() {
                    if *title == self.dest
                        && let Some(n) = now
                        && n.gpu == gpu
                    {
                        retired.push(std::mem::replace(n, shown.clone()));
                    }
                }
            }
            if let Some(old) = s.built.insert(self.dest, shown.clone()) {
                retired.push(old);
            }
            s.by_handle
                .iter()
                .filter(|(_, (title, now))| *title == self.dest && now.as_ref().is_none_or(|n| n.gpu != gpu))
                .map(|(&h, _)| h)
                .collect()
        };
        for old in retired {
            crate::host::retire(old);
        }
        let (now, stale): (Vec<u64>, Vec<u64>) =
            handles.into_iter().partition(|&h| crate::descriptor::structure_view_at(h) == Some(self.dest));
        if !stale.is_empty() {
            let mut s = heap_slots();
            if let Some(s) = s.as_mut() {
                for h in &stale {
                    if let Some((_, Some(old))) = s.by_handle.remove(h) {
                        crate::host::retire(old);
                    }
                }
            }
        }
        for handle in now {
            crate::descriptor::remake(handle, crate::descriptor::host::By::Write);
        }
    }
}

#[cfg(test)]
mod fence_publish_tests {
    use super::fence_publish_for;

    #[test]
    fn fence_publish_switch_words() {
        for on in ["1", "on", "ON", " true ", "Yes"] {
            assert!(fence_publish_for(Some(on)), "{on:?}");
        }
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no"), Some("bogus")] {
            assert!(!fence_publish_for(off), "{off:?}");
        }
    }
}

pub(crate) fn heap_structures(list: &HostList, hash: &str) -> bool {
    if made().is_none() {
        count(hash, P_DROPPED);
        return false;
    }
    list.note_rt_read();
    H[H_DISPATCHES].fetch_add(1, Ordering::Relaxed);
    let entries: Vec<(u64, u64)> = heap_slots()
        .as_ref()
        .map(|s| s.by_handle.iter().map(|(&h, &(t, _))| (h, t)).collect())
        .unwrap_or_default();
    let stale: Vec<u64> = entries
        .iter()
        .filter(|&&(h, t)| crate::descriptor::structure_view_at(h) != Some(t))
        .map(|&(h, _)| h)
        .collect();
    let unmade: Vec<u64> = {
        let mut s = heap_slots();
        let s = s.get_or_insert_with(Slots::default);
        for h in &stale {
            if let Some((_, Some(old))) = s.by_handle.remove(h) {
                crate::host::retire(old);
            }
        }
        s.by_handle.iter().filter(|(_, (_, now))| now.is_none()).map(|(&h, _)| h).collect()
    };
    for handle in unmade {
        crate::descriptor::remake(handle, crate::descriptor::host::By::Write);
    }
    let mut titles: Vec<u64> = Vec::new();
    let mut shown = 0usize;
    if let Some(s) = heap_slots().as_ref() {
        for (title, now) in s.by_handle.values() {
            if let Some(now) = now {
                shown += 1;
                list.keep(&now.resource);
                keep_span(list, &now.span);
                if let Some(holds) = &now.holds {
                    keep_holds(list, holds);
                }
            }
            if !titles.contains(title) {
                titles.push(*title);
            }
        }
    }
    if let Some(m) = map_read().as_ref() {
        for title in &titles {
            if let Some(s) = m.get(title).filter(|s| s.top) {
                list.keep(&s.resource);
                keep_span(list, &s.span);
                if let Some(holds) = &s.holds {
                    keep_holds(list, holds);
                }
            }
        }
    }
    if shown == 0 {
        H[H_NONE_SHOWN].fetch_add(1, Ordering::Relaxed);
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                hash,
                "host ray tracing: a program that picks structures from the view heap is dispatched while no heap slot \
                 shows a structure: a slot its records name holds no structure view of the layer's"
            );
        });
    }
    true
}

#[cfg(feature = "diagnostics")]
fn heap_counts() -> [u64; 7] {
    let (mut host, mut empty) = (0u64, 0u64);
    let empty_gpu = made().map(|r| r.empty_gpu);
    if let Some(s) = heap_slots().as_ref() {
        for (_, now) in s.by_handle.values() {
            match now {
                Some(n) if Some(n.gpu) == empty_gpu => empty += 1,
                Some(_) => host += 1,
                None => {}
            }
        }
    }
    let h = |i: usize| H[i].load(Ordering::Relaxed);
    [host, empty, h(H_RETIRED), h(H_RUN), h(H_UNREADY), h(H_DISPATCHES), h(H_NONE_SHOWN)]
}

pub(crate) fn pool() -> Option<u64> {
    Some(made()?.copies.gpu)
}

pub(crate) fn counters() -> Option<u64> {
    made().map(|r| r.counts_gpu)
}

pub(crate) fn walks_bound(hash: &str) {
    count(hash, P_WALKS_BOUND);
    static SAID: std::sync::OnceLock<std::sync::RwLock<crate::host::FastSet<String>>> = std::sync::OnceLock::new();
    let lock = SAID.get_or_init(|| std::sync::RwLock::new(crate::host::FastSet::default()));
    if lock.read().unwrap_or_else(|e| e.into_inner()).contains(hash) {
        return;
    }
    let mut said = lock.write().unwrap_or_else(|e| e.into_inner());
    if said.insert(hash.to_owned()) {
        if leila_shader::emit::host_inline_rt() {
            tracing::warn!(hash, "host ray tracing: a program with query sites runs with its walks (its translation says why)");
        } else {
            tracing::debug!(hash, "host ray tracing: off, a program with query sites runs with its walks, every ray a miss");
        }
    }
}

pub(crate) fn walks_unbuilt(hash: &str) -> bool {
    let run = !drop_unbuilt() || !leila_shader::emit::host_inline_rt();
    if !run {
        dropped_unbuilt(hash, 0, "its walks of the console's structures, which nothing builds");
    } else {
        static SAID: std::sync::OnceLock<std::sync::RwLock<crate::host::FastSet<String>>> = std::sync::OnceLock::new();
        let lock = SAID.get_or_init(|| std::sync::RwLock::new(crate::host::FastSet::default()));
        if !lock.read().unwrap_or_else(|e| e.into_inner()).contains(hash) {
            let mut said = lock.write().unwrap_or_else(|e| e.into_inner());
            if said.insert(hash.to_owned()) {
                if leila_shader::emit::host_inline_rt() {
                    tracing::warn!(
                        hash,
                        "host ray tracing: a program runs with its walks of the console's structures, which nothing builds"
                    );
                } else {
                    tracing::debug!(hash, "host ray tracing: off, a program runs with its walks, every ray a miss");
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let mut u = UNBUILT.lock().unwrap_or_else(|e| e.into_inner());
        match u.iter_mut().find(|e| e.0 == hash) {
            Some(e) => e.1 += 1,
            None => u.push((hash.to_owned(), 1)),
        }
    }
    run
}

fn in_structure_memory(at: u64) -> bool {
    let b = blocks();
    b.by_gpu.range(..=at).next_back().is_some_and(|(&gpu, block)| at < gpu + block.width)
}

fn drop_unbuilt() -> bool {
    static ASKED: OnceLock<Option<String>> = OnceLock::new();
    let asked = ASKED.get_or_init(|| std::env::var("LEILA_DROP_UNBUILT_RT").ok());
    drop_unbuilt_for(
        HOST_AMD.load(std::sync::atomic::Ordering::Relaxed),
        host_rt_available(),
        leila_shader::emit::nvidia_amd_paths(),
        asked.as_deref(),
    )
}

fn drop_unbuilt_for(amd: bool, host_rt: bool, bundle: bool, asked: Option<&str>) -> bool {
    match asked.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true") => true,
        Some("0" | "off" | "false") => false,
        _ => drop_unbuilt_default(amd, host_rt, bundle),
    }
}

fn drop_unbuilt_default(amd: bool, host_rt: bool, bundle: bool) -> bool {
    amd || !host_rt || bundle
}

#[cfg(test)]
#[test]
fn host_rt_switch_is_on_unless_an_off_word() {
    assert!(host_rt_switch_on(None));
    assert!(host_rt_switch_on(Some("")));
    for on in ["1", "on", "ON", "true", "yes", " 1 ", "anything else"] {
        assert!(host_rt_switch_on(Some(on)), "{on:?} should leave host ray tracing on");
    }
    for off in ["0", "off", "OFF", "false", "no", " 0 ", " off\r\n", "\tfalse "] {
        assert!(!host_rt_switch_on(Some(off)), "{off:?} should turn host ray tracing off");
    }
    let unset = std::env::var("LEILA_HOST_RT_UNSET_FOR_TEST").ok();
    assert!(host_rt_switch_on(unset.as_deref()));
}

#[cfg(test)]
#[test]
fn unbuilt_rt_dispatches_drop_by_default_where_nothing_builds_structures() {
    assert!(drop_unbuilt_default(true, true, false));
    assert!(drop_unbuilt_default(true, false, false));
    assert!(!drop_unbuilt_default(false, true, false));
    assert!(drop_unbuilt_default(false, false, false));
    assert!(drop_unbuilt_default(false, true, true));
    assert!(drop_unbuilt_default(true, true, true));
}

fn dropped_unbuilt(hash: &str, title: u64, why: &str) {
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.iter().any(|h| h == hash) {
        said.push(hash.to_owned());
        tracing::warn!(
            hash,
            title = format_args!("{title:#x}"),
            why,
            "host ray tracing: a dispatch over structures nothing has built is dropped (LEILA_DROP_UNBUILT_RT=0 runs it)"
        );
    }
}

#[cfg(feature = "diagnostics")]
static UNBUILT: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

fn read<T: Copy + Default>(at: u64) -> Option<T> {
    if let Some(v) = opt::windowed(at) {
        return Some(v);
    }
    if at == 0 {
        return None;
    }
    let mut v = T::default();
    let bytes = unsafe { std::slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    crate::host::read_into(at as *const u8, bytes).then_some(v)
}

struct Job {
    dest: u64,
    top: bool,
    flags: u32,
    count: u32,
    geometries: Vec<D3D12_RAYTRACING_GEOMETRY_DESC>,
    decodes: Vec<(usize, (u64, u64), u32, bool, u32)>,
    kept: Option<Arc<Kept>>,
    kept_taken: bool,
    positions: Vec<(usize, (u64, u64), u32, u32)>,
    transforms: Vec<(usize, u64, [u32; 12])>,
    instances: Option<(u64, u32)>,
    array: Option<Arc<Range>>,
    info: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
    block: Option<ID3D12Resource>,
    span: Option<(Arc<Span>, u64)>,
    scratch: Option<(u64, u64)>,
    posts: Vec<u64>,
    #[cfg(feature = "diagnostics")]
    described: Vec<[u32; 16]>,
    #[cfg(feature = "diagnostics")]
    sources: Vec<Source>,
}

pub(crate) fn built(list: usize, count: u32, descs: *const u8) {
    let Some(ready) = ready() else { return };
    C[C_CALL_BUILDS].fetch_add(1, Ordering::Relaxed);
    let count = u64::from(count.min(4096));
    let scratches: Vec<u64> = (0..count).map(|i| read::<u64>(descs as u64 + i * 80 + 0x28).unwrap_or(0)).collect();
    let ordered_scratches = ordered_scratch_addresses(&scratches);
    let mut jobs = Vec::new();
    for i in 0..count {
        let d = descs as u64 + i * 80;
        let Some(dest) = read::<u64>(d).filter(|&a| a != 0) else { continue };
        let posts = post_asks(d);
        if let Some(mut job) = job(dest, d + 8, false) {
            job.posts = posts;
            size_job(ready, &mut job);
            let geom_sig = job_geom_signature(&job);
            let standing = (job.flags & 0x20 != 0)
                .then(|| {
                    map_read()
                        .as_ref()
                        .and_then(|m| m.get(&dest))
                        .filter(|s| {
                            update_compatible((s.top, s.updatable, s.build_flags, s.geom_sig), job.top, job.flags, geom_sig)
                        })
                        .map(|s| s.size)
                })
                .flatten();
            let (need, what) = match standing {
                Some(size) => (size, "an update"),
                None if job.flags & 0x20 != 0 => (job.info.ResultDataMaxSizeInBytes, "an update with no structure, a full build"),
                None => (job.info.ResultDataMaxSizeInBytes, "a build"),
            };
            let Some((block, span)) = placed(dest, need, what) else { continue };
            let update = if standing.is_some() { job.flags } else { 0 };
            let Some(scratch) = title_scratch(dest, update, scratches[i as usize], &ordered_scratches) else { continue };
            job.block = Some(block);
            job.span = span.map(|s| (s, need));
            job.scratch = Some(scratch);
            jobs.push(job);
        }
    }
    record(list, jobs, false);
}

fn ordered_scratch_addresses(addresses: &[u64]) -> std::borrow::Cow<'_, [u64]> {
    if addresses.is_sorted() {
        return std::borrow::Cow::Borrowed(addresses);
    }
    let mut sorted = addresses.to_vec();
    sorted.sort_unstable();
    std::borrow::Cow::Owned(sorted)
}

fn scratch_range(sorted: &[u64], at: u64, left: u64) -> u64 {
    let after = sorted.partition_point(|&address| address <= at);
    sorted.get(after).map_or(left, |&next| (next - at).min(left))
}

fn title_scratch(dest: u64, flags: u32, at: u64, all: &[u64]) -> Option<(u64, u64)> {
    let refuse = |why: usize| {
        C[why].fetch_add(1, Ordering::Relaxed);
        if let Some(old) = map().as_mut().and_then(|m| refused_at(m, dest, flags))
            && fence_publish()
        {
            crate::host::retire(old);
        }
        None
    };
    if at == 0 {
        return refuse(C_SCRATCH_NONE);
    }
    let Some(copy) = crate::shadow::find(at, 1).filter(|c| c.owned()) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                "host ray tracing: a build's scratch is not in memory the card owns; refused"
            );
        });
        return refuse(C_SCRATCH_NOT_OWNED);
    };
    let left = copy.left(at);
    let range = scratch_range(all, at, left);
    let gpu = copy.gpu(at);
    if !gpu.is_multiple_of(256) {
        return refuse(C_SCRATCH_UNALIGNED);
    }
    COPIES.with(|c| c.borrow_mut().push((copy, at, range)));
    Some((gpu, range))
}

fn post_asks(d: u64) -> Vec<u64> {
    let (Some(n), Some(at)) = (read::<u32>(d + 0x30), read::<u64>(d + 0x38)) else { return Vec::new() };
    let mut asks = Vec::new();
    for p in 0..u64::from(n.min(16)) {
        let Some(words) = read::<[u32; 3]>(at + p * 16) else { continue };
        let dest = u64::from(words[0]) | u64::from(words[1]) << 32;
        let kind = words[2];
        if dest == 0 {
            continue;
        }
        if kind == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE.0 as u32 {
            C[C_POST_ASKED].fetch_add(1, Ordering::Relaxed);
            asks.push(dest);
            continue;
        }
        C[C_POST_OTHER_TYPE].fetch_add(1, Ordering::Relaxed);
        static SAID: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !said.contains(&kind) {
            said.push(kind);
            tracing::warn!(
                kind,
                dest = format_args!("{dest:#x}"),
                "host ray tracing: the title asks for post-build information of a type other \
                 than the compacted size; not answered"
            );
        }
    }
    asks
}

pub(crate) fn rehydrated(list: usize, count: u32, descs: *const u8, cpu: *const u64) {
    let Some(ready) = ready() else { return };
    C[C_CALL_REHYDRATES].fetch_add(1, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = cpu;
    let mut jobs = Vec::new();
    let dests: Vec<(u64, u64, u64)> = (0..u64::from(count.min(4096)))
        .filter_map(|i| {
            let d = descs as u64 + i * 48;
            read::<u64>(d).filter(|&a| a != 0).map(|dest| (i, d, dest))
        })
        .collect();
    let over = map_read().as_ref().map_or(0, |m| dests.iter().filter(|e| m.contains_key(&e.2)).count());
    C[C_REHYDRATE_OVER].fetch_add(over as u64, Ordering::Relaxed);
    for (i, d, dest) in dests {
        #[cfg(not(feature = "diagnostics"))]
        let _ = i;
        if let Some(mut job) = job(dest, d + 8, true) {
            job.flags &= !0x20;
            size_job(ready, &mut job);
            #[cfg(feature = "diagnostics")]
            leaf_flags(&job, d, cpu as u64, i);
            jobs.push(job);
        }
    }
    record(list, jobs, true);
}

fn copy_disjoint() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| copy_disjoint_for(std::env::var("LEILA_RT_COPY_DISJOINT").ok().as_deref()))
}

fn copy_disjoint_for(env: Option<&str>) -> bool {
    !matches!(
        env.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

fn overlaps(a: u64, a_len: u64, b: u64, b_len: u64) -> bool {
    a_len != 0 && b_len != 0 && a < b.saturating_add(b_len) && b < a.saturating_add(a_len)
}

pub(crate) fn copied(list: usize, dest: u64, source: u64, mode: u32) {
    let Some(ready) = ready() else { return };
    const COMPACT: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT.0 as u32;
    const CLONE: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE.0 as u32;
    C[C_CALL_COPIES].fetch_add(1, Ordering::Relaxed);
    if mode == CLONE && dest == source {
        return;
    }
    if mode != COMPACT && mode != CLONE {
        C[C_COPY_OTHER_MODE].fetch_add(1, Ordering::Relaxed);
        static SAID: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !said.contains(&mode) {
            said.push(mode);
            tracing::warn!(
                mode,
                "host ray tracing: a structure copy of a mode other than clone and compact; made as a clone"
            );
        }
    }
    let sized = map_read().as_ref().and_then(|m| m.get(&source)).map(|from| {
        let compact = (mode == COMPACT)
            .then(|| {
                if !from.compactable {
                    C[C_COMPACT_UNFLAGGED].fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                let n = from.compacted_size();
                if n.is_none() {
                    C[C_COMPACT_UNREAD].fetch_add(1, Ordering::Relaxed);
                }
                n
            })
            .flatten();
        (compact, compact.unwrap_or(from.size), from.top, from.gpu)
    });
    let Some((compact, size, source_top, source_gpu)) = sized else {
        C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
        if let Some(old) = map().as_mut().and_then(|m| refused_at(m, dest, 0))
            && fence_publish()
        {
            crate::host::retire(old);
        }
        return;
    };
    let Some((block, span)) = placed(dest, size, if compact.is_some() { "a compaction copy" } else { "a copy" }) else {
        return;
    };
    let done = crate::list::with_recording(list as crate::object::This, |l, state| {
        let mut m = map();
        let m = m.get_or_insert_with(BTreeMap::new);
        let Some(from) = m.get(&source) else {
            C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
            if let Some(old) = refused_at(m, dest, 0)
                && fence_publish()
            {
                l.hold(Box::new(old));
            }
            return;
        };
        let (from_gpu, from_size, top, holds) = (from.gpu, from.size, from.top, from.holds.clone());
        let (build_flags, geom_sig) = (from.build_flags, from.geom_sig);
        if from.gpu != source_gpu
            || from.top != source_top
            || compact.unwrap_or(from.size) != size
            || (compact.is_some() && (!from.compactable || from.compacted_size() != compact))
        {
            if let Some(old) = refused_at(m, dest, 0)
                && fence_publish()
            {
                l.hold(Box::new(old));
            }
            return;
        }
        let (updatable, compactable, compacted, updated) = match compact {
            Some(_) => (from.updatable, false, None, None),
            None => (from.updatable, from.compactable, from.compacted.clone(), from.updated.clone()),
        };
        if let Some(n) = compact {
            C[C_COMPACTED].fetch_add(1, Ordering::Relaxed);
            C[C_COMPACTED_FROM].fetch_add(from.size, Ordering::Relaxed);
            C[C_COMPACTED_TO].fetch_add(n, Ordering::Relaxed);
        }
        let (from_resource, from_span) = (from.resource.clone(), from.span.clone());
        let (from_range, ranges) = (from.range.clone(), from.ranges.clone());
        let from_indices = from.indices.clone();
        let Ok(l4) = l.list.cast::<ID3D12GraphicsCommandList4>() else {
            if let Some(old) = refused_at(m, dest, 0)
                && fence_publish()
            {
                l.hold(Box::new(old));
            }
            return;
        };
        let (resource, gpu) = (block, dest);
        let fits = |s: &Structure| s.range.as_ref().zip(from_range.as_ref()).is_some_and(|(d, f)| d.len >= f.len);
        let range = from_range.as_ref().and_then(|f| {
            let own = m.get(&dest).filter(|s| s.top == top && fits(s)).and_then(|s| s.range.clone());
            own.or_else(|| allocate(f.len, f.triangles, f.array))
        });
        if top && from_range.is_some() && range.is_none() {
            if let Some(old) = refused_at(m, dest, 0)
                && fence_publish()
            {
                l.hold(Box::new(old));
            }
            return;
        }
        let how = if compact.is_some() {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT
        } else {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE
        };
        structure_copy_wait(l, crate::barriers::Wait::StructureCopyBefore);
        let staging = if copy_disjoint() && overlaps(from_gpu, from_size, gpu, size) {
            let Some(lease) = Lease::take(size.max(from_size)) else {
                if let Some(old) = refused_at(m, dest, 0)
                    && fence_publish()
                {
                    l.hold(Box::new(old));
                }
                return;
            };
            Some(lease)
        } else {
            None
        };
        let copy_positions = from_range.is_some() && range.is_some();
        l.note_rt_write();
        l.noted_barrier();
        if let Some(lease) = staging {
            let mut before = vec![uav_barrier_for(&from_resource), uav_barrier_for(&lease.resource)];
            if copy_positions {
                before.push(uav_barrier_for(&ready.copies._pool));
            }
            unsafe {
                l4.ResourceBarrier(&before);
                l4.CopyRaytracingAccelerationStructure(lease.gpu, from_gpu, how);
                l4.ResourceBarrier(&[uav_barrier_for(&lease.resource), uav_barrier_for(&resource)]);
                l4.CopyRaytracingAccelerationStructure(
                    gpu,
                    lease.gpu,
                    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE,
                );
            }
            l.hold(Box::new(lease));
        } else {
            let (pre_targets, pre_len) = pre_copy_uav_targets(
                &from_resource,
                &resource,
                copy_positions.then_some(&ready.copies._pool),
            );
            let pre_barriers = pre_targets.map(uav_barrier_for);
            unsafe {
                l4.ResourceBarrier(&pre_barriers[..pre_len]);
                l4.CopyRaytracingAccelerationStructure(gpu, from_gpu, how);
            }
        }
        if let (Some(f), Some(r)) = (&from_range, &range) {
            let copies = &ready.copies;
            copies.copy.bind(l);
            let quads = (f.len / 16) as u32;
            let groups = quads.div_ceil(64).clamp(1, MOST_GROUPS);
            unsafe {
                let constants = [f.at as u32, r.at as u32, quads, groups * 64];
                l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                l.list.SetComputeRootUnorderedAccessView(1, copies.gpu);
                l.list.Dispatch(groups, 1, 1);
            }
            l.hold(Box::new([f.clone(), r.clone()]));
            state.host_compute_lost();
            POS[X_COPIED].fetch_add(1, Ordering::Relaxed);
        }
        unsafe {
            if copy_positions {
                l4.ResourceBarrier(&[uav_barrier_for(&resource), uav_barrier_for(&ready.copies._pool)]);
            } else {
                l4.ResourceBarrier(&[uav_barrier_for(&resource)]);
            }
        }
        structure_copy_wait(l, crate::barriers::Wait::StructureCopyAfter);
        l.keep(&from_resource);
        l.keep(&resource);
        keep_span(l, &from_span);
        keep_span(l, &span);
        let old_span = span.clone();
        let old_holds = holds.clone();
        let shown_resource = resource.clone();
        let old = put(
            m,
            dest,
            Structure {
                resource,
                gpu,
                size,
                lease: None,
                span,
                top,
                updatable,
                build_flags,
                geom_sig,
                holds,
                range,
                ranges,
                compactable,
                compacted,
                updated,
                indices: from_indices,
            },
        );
        if fence_publish() {
            if let Some(old) = old {
                l.hold(Box::new(old));
            }
            if top {
                shown_built(l, dest, &shown_resource, gpu, &old_span, &old_holds);
            }
        }
        C[C_COPIES].fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        if top {
            with(&TOPS, |m| {
                if let Some(d) = m.get(&source).cloned() {
                    m.insert(dest, d);
                }
            });
        } else {
            with(&MADE, |m| {
                let geometries = m.get(&source).map(|f| f.geometries.clone()).unwrap_or_default();
                m.insert(dest, Made { how: format!("copied from {source:#x}"), geometries });
            });
        }
    });
    if done.is_none() {
        C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
    }
}

fn job(dest: u64, inputs: u64, rehydrate: bool) -> Option<Job> {
    let refuse = |r: Refusal, flags: u32| -> Option<Job> {
        r.count();
        let update = !rehydrate && matches!(r, Refusal::NoCopy | Refusal::Unreadable | Refusal::Header);
        let flags = if update { flags } else { 0 };
        if let Some(old) = map().as_mut().and_then(|m| refused_at(m, dest, flags))
            && fence_publish()
        {
            crate::host::retire(old);
        }
        None
    };
    let Header { top, flags, count, descs: at } = match header(inputs) {
        Ok(h) => h,
        Err(r) => return refuse(r, 0),
    };
    let mut job = Job {
        dest,
        top,
        flags,
        count,
        geometries: Vec::new(),
        decodes: Vec::new(),
        kept: None,
        kept_taken: false,
        positions: Vec::new(),
        transforms: Vec::new(),
        instances: None,
        array: None,
        info: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default(),
        block: None,
        span: None,
        scratch: None,
        posts: Vec::new(),
        #[cfg(feature = "diagnostics")]
        described: Vec::new(),
        #[cfg(feature = "diagnostics")]
        sources: Vec::new(),
    };
    if count == 0 {
        return Some(job);
    }
    if top {
        let len = u64::from(count) * 64;
        let Some(copy) = crate::shadow::find(at, len).filter(|c| c.left(at) >= len) else {
            return refuse(Refusal::NoCopy, flags);
        };
        let gpu = copy.gpu(at);
        if gpu % 4 != 0 {
            return refuse(Refusal::Alignment, flags);
        }
        job.instances = Some((gpu, (gpu & 15) as u32));
        #[cfg(feature = "diagnostics")]
        {
            let mut d = vec![[0u32; 16]; count.min(1 << 16) as usize];
            let bytes = unsafe { std::slice::from_raw_parts_mut(d.as_mut_ptr().cast::<u8>(), d.len() * 64) };
            if crate::host::read_title(at as *const u8, bytes) {
                job.described = d;
            }
        }
        COPIES.with(|c| c.borrow_mut().push((copy, at, len)));
        return Some(job);
    }
    let mut copies = Vec::new();
    for i in 0..u64::from(count.min(MOST_GEOMETRIES)) {
        match geometry(at + i * 56, &mut copies) {
            Ok((g, decode, positions, transform, seen)) => {
                if let Some((source, triangles, swap, ib_bytes)) = decode {
                    job.decodes.push((job.geometries.len(), source, triangles, swap, ib_bytes));
                }
                if let Some((source, stride)) = positions {
                    let vertices = unsafe { g.Anonymous.Triangles.VertexCount };
                    job.positions.push((job.geometries.len(), source, vertices, stride));
                }
                if let Some((at, bytes)) = transform {
                    job.transforms.push((job.geometries.len(), at, bytes));
                }
                job.geometries.push(g);
                #[cfg(feature = "diagnostics")]
                job.sources.push(seen);
                #[cfg(not(feature = "diagnostics"))]
                let () = seen;
            }
            Err(r) => return refuse(r, flags),
        }
    }
    COPIES.with(|c| c.borrow_mut().extend(copies));
    Some(job)
}

fn size_job(ready: &Ready, job: &mut Job) {
    let stand_in = ready.empty_gpu;
    let mut geometries = job.geometries.clone();
    for g in job.transforms.iter().map(|t| t.0) {
        geometries[g].Anonymous.Triangles.Transform3x4 = stand_in;
    }
    for g in job.decodes.iter().map(|d| d.0) {
        geometries[g].Anonymous.Triangles.IndexBuffer = stand_in;
    }
    for g in job.positions.iter().map(|p| p.0) {
        geometries[g].Anonymous.Triangles.VertexBuffer.StartAddress = stand_in;
    }
    let instances = if job.top && job.count > 0 { stand_in } else { 0 };
    let inputs = host_inputs(job.top, job.flags & !0x20, job.count, &geometries, instances);
    if opt::prebuild_known(&inputs, &geometries, &mut job.info) {
        return;
    }
    unsafe { ready.device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut job.info) };
    opt::prebuild_remember(&inputs, &geometries, &job.info);
}

thread_local! {
    static COPIES: std::cell::RefCell<Vec<(Arc<crate::shadow::Shadow>, u64, u64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn component(format: u32) -> Option<u64> {
    match format {
        6 | 16 | 24 => Some(4),
        10 | 34 | 13 | 37 | 11 | 35 => Some(2),
        28 | 31 | 49 | 51 => Some(1),
        _ => None,
    }
}

fn vertex_bytes(format: u32) -> u64 {
    match format {
        6 => 12,
        16 | 10 | 13 | 11 => 8,
        34 | 37 | 35 | 24 | 28 | 31 => 4,
        _ => 2,
    }
}

#[cfg(feature = "diagnostics")]
type Seen = Source;
#[cfg(not(feature = "diagnostics"))]
type Seen = ();

const MOST_GEOMETRIES: u32 = 1 << 16;

struct Header {
    top: bool,
    flags: u32,
    count: u32,
    descs: u64,
}

fn header(at: u64) -> Result<Header, Refusal> {
    let _window = opt::window(at, 24);
    let words = read::<[u32; 6]>(at).ok_or(Refusal::Unreadable)?;
    parse_header(words)
}

fn parse_header(words: [u32; 6]) -> Result<Header, Refusal> {
    let [kind, flags, count, layout, lo, hi] = words;
    if count > 0 && layout != 0 {
        return Err(Refusal::Layout);
    }
    Ok(Header { top: kind == 0, flags: flags & 0x3F, count, descs: u64::from(lo) | u64::from(hi) << 32 })
}

struct Described {
    desc: D3D12_RAYTRACING_GEOMETRY_DESC,
    index_format: u32,
    vertex_format: u32,
    transform: u64,
    indices: u32,
    vertices: u32,
    ib: u64,
    vb: u64,
    stride: u64,
    swap: bool,
}

fn describe(g: u64, stand_in: u64) -> Result<Described, Refusal> {
    let _window = opt::window(g, 56);
    let Some(words) = read::<[u32; 14]>(g) else {
        return match read::<u32>(g) {
            Some(kind) if kind != 0 => Err(Refusal::Procedural),
            _ => Err(Refusal::Unreadable),
        };
    };
    parse_described(words, stand_in)
}

fn parse_described(words: [u32; 14], stand_in: u64) -> Result<Described, Refusal> {
    let [kind, flags, tf_lo, tf_hi, index_format, vertex_format, indices, vertices, ib_lo, ib_hi, vb_lo, vb_hi, st_lo, st_hi] =
        words;
    if kind != 0 {
        return Err(Refusal::Procedural);
    }
    let transform = u64::from(tf_lo) | u64::from(tf_hi) << 32;
    let ib = u64::from(ib_lo) | u64::from(ib_hi) << 32;
    let vb = u64::from(vb_lo) | u64::from(vb_hi) << 32;
    let stride_word = u64::from(st_lo) | u64::from(st_hi) << 32;
    let stride = stride_word & 0x7FFF;
    let swap = stride_word & 0x8000 != 0;
    let comp = component(vertex_format).ok_or(Refusal::VertexFormat)?;
    if vertices > 0 && stride % comp != 0 {
        return Err(Refusal::Alignment);
    }
    let (vertex_host, stride_host) =
        if vertex_format == 16 { (DXGI_FORMAT_R32G32B32_FLOAT, 12) } else { (DXGI_FORMAT(vertex_format as i32), stride) };
    let (index_host, count_host) = match index_format {
        0 => (DXGI_FORMAT_UNKNOWN, indices),
        57 | 42 => (DXGI_FORMAT(index_format as i32), indices),
        53 => (DXGI_FORMAT_R16_UINT, indices / 3 * 3),
        _ => return Err(Refusal::IndexFormat),
    };
    let present = |yes: bool| if yes { stand_in } else { 0 };
    let desc = D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(flags as i32 & 3),
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: present(transform != 0),
                IndexFormat: index_host,
                VertexFormat: vertex_host,
                IndexCount: count_host,
                VertexCount: vertices,
                IndexBuffer: present(index_format != 0),
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                    StartAddress: present(vertices > 0),
                    StrideInBytes: stride_host,
                },
            },
        },
    };
    Ok(Described { desc, index_format, vertex_format, transform, indices, vertices, ib, vb, stride, swap })
}

const RT_ALLOW_UPDATE: u32 = 0x01;
const RT_PREFER_FAST_TRACE: u32 = 0x04;
const RT_PREFER_FAST_BUILD: u32 = 0x08;
const RT_PERFORM_UPDATE: u32 = 0x20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FastTrace {
    Off,
    Blas,
    All,
    Tlas,
    Static,
    TlasFast,
    Rdna4,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FastBuild {
    Off,
    Tlas,
    Dynamic,
}

fn fast_trace_from(env: Option<&str>) -> FastTrace {
    let word = env.map(str::trim).unwrap_or_default().to_ascii_lowercase();
    match word.as_str() {
        "blas" | "3" => FastTrace::Blas,
        "all" | "2" => FastTrace::All,
        "tlas" => FastTrace::Tlas,
        "static" | "1" | "on" | "true" | "yes" => FastTrace::Static,
        "tlas_fast" | "4" => FastTrace::TlasFast,
        "rdna4" => FastTrace::Rdna4,
        "" | "off" | "0" | "false" | "no" => FastTrace::Off,
        other => {
            tracing::warn!("LEILA_RT_FAST_TRACE: {other:?} is not one of off, blas, all, tlas, static, tlas_fast, rdna4; off");
            FastTrace::Off
        }
    }
}

fn fast_build_from(env: Option<&str>) -> FastBuild {
    let word = env.map(str::trim).unwrap_or_default().to_ascii_lowercase();
    match word.as_str() {
        "tlas" => FastBuild::Tlas,
        "dynamic" | "1" | "on" | "true" | "yes" => FastBuild::Dynamic,
        "" | "off" | "0" | "false" | "no" | "default" => FastBuild::Off,
        other => {
            tracing::warn!("LEILA_RT_FAST_BUILD: {other:?} is none of off, tlas, dynamic; off");
            FastBuild::Off
        }
    }
}

fn static_fast_trace_from(env: Option<&str>) -> bool {
    match env.map(str::trim).unwrap_or_default().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => true,
        "" | "0" | "off" | "false" | "no" => false,
        other => {
            tracing::warn!("LEILA_RT_STATIC_FAST_TRACE: {other:?} is not a switch word; off");
            false
        }
    }
}

fn rt_prefs() -> (FastTrace, FastBuild, bool) {
    static PREFS: OnceLock<(FastTrace, FastBuild, bool)> = OnceLock::new();
    *PREFS.get_or_init(|| {
        let trace = fast_trace_from(std::env::var("LEILA_RT_FAST_TRACE").ok().as_deref());
        let build = fast_build_from(std::env::var("LEILA_RT_FAST_BUILD").ok().as_deref());
        let static_trace = static_fast_trace_from(std::env::var("LEILA_RT_STATIC_FAST_TRACE").ok().as_deref());
        if trace != FastTrace::Off || build != FastBuild::Off || static_trace {
            tracing::info!(
                ?trace,
                ?build,
                static_trace,
                "host ray tracing: build preferences (LEILA_RT_FAST_TRACE, LEILA_RT_FAST_BUILD, LEILA_RT_STATIC_FAST_TRACE)"
            );
        }
        (trace, build, static_trace)
    })
}

fn rt_build_flags(top: bool, flags: u32) -> u32 {
    let (trace, build, static_trace) = rt_prefs();
    rt_flags_with(trace, build, static_trace, HOST_RDNA4.load(std::sync::atomic::Ordering::Relaxed), top, flags)
}

fn rt_flags_with(
    trace: FastTrace,
    build: FastBuild,
    static_trace: bool,
    rdna4: bool,
    top: bool,
    flags: u32,
) -> u32 {
    let updatable = flags & (RT_ALLOW_UPDATE | RT_PERFORM_UPDATE) != 0;
    let fast_trace = |f: u32| (f | RT_PREFER_FAST_TRACE) & !RT_PREFER_FAST_BUILD;
    let fast_build = |f: u32| (f | RT_PREFER_FAST_BUILD) & !RT_PREFER_FAST_TRACE;
    let trace_selects = match trace {
        FastTrace::Off | FastTrace::TlasFast => false,
        FastTrace::Blas => !top && !updatable,
        FastTrace::All => true,
        FastTrace::Tlas => top,
        FastTrace::Static => top || !updatable,
        FastTrace::Rdna4 => rdna4 || top,
    };
    if trace_selects {
        return fast_trace(flags);
    }
    let promote = match build {
        FastBuild::Off => trace == FastTrace::TlasFast && top,
        FastBuild::Tlas => top,
        FastBuild::Dynamic => top || updatable,
    };
    let flags = if promote { fast_build(flags) } else { flags };
    if static_trace && !top && !updatable && flags & RT_PREFER_FAST_BUILD != 0 {
        fast_trace(flags)
    } else {
        flags
    }
}

#[cfg(test)]
mod build_pref_tests {
    use super::*;

    #[test]
    fn off_keeps_the_titles_flags() {
        for f in [0, RT_ALLOW_UPDATE, RT_PREFER_FAST_BUILD, RT_PREFER_FAST_TRACE | RT_ALLOW_UPDATE, 0x10] {
            for top in [false, true] {
                for rdna4 in [false, true] {
                    assert_eq!(rt_flags_with(FastTrace::Off, FastBuild::Off, false, rdna4, top, f), f);
                }
            }
        }
    }

    #[test]
    fn tlas_fast_build_only_top_levels() {
        assert_eq!(
            rt_flags_with(FastTrace::Off, FastBuild::Tlas, false, false, true, RT_PREFER_FAST_TRACE),
            RT_PREFER_FAST_BUILD
        );
        assert_eq!(
            rt_flags_with(FastTrace::Off, FastBuild::Tlas, false, false, false, RT_PREFER_FAST_TRACE),
            RT_PREFER_FAST_TRACE
        );
        assert_eq!(
            rt_flags_with(FastTrace::Off, FastBuild::Dynamic, false, false, false, RT_ALLOW_UPDATE),
            RT_ALLOW_UPDATE | RT_PREFER_FAST_BUILD
        );
        assert_eq!(
            rt_flags_with(FastTrace::Off, FastBuild::Dynamic, false, false, false, RT_PERFORM_UPDATE),
            RT_PERFORM_UPDATE | RT_PREFER_FAST_BUILD
        );
        assert_eq!(
            rt_flags_with(FastTrace::Off, FastBuild::Tlas, false, false, true, ALLOW_COMPACTION | 0x10),
            ALLOW_COMPACTION | 0x10 | RT_PREFER_FAST_BUILD
        );
    }

    #[test]
    fn fast_trace_wins_and_static_trace_only_built_once_bottoms() {
        assert_eq!(
            rt_flags_with(FastTrace::All, FastBuild::Tlas, false, false, true, RT_PREFER_FAST_BUILD),
            RT_PREFER_FAST_TRACE
        );
        assert_eq!(rt_flags_with(FastTrace::Blas, FastBuild::Off, false, false, false, RT_ALLOW_UPDATE), RT_ALLOW_UPDATE);
        assert_eq!(
            rt_flags_with(FastTrace::Blas, FastBuild::Off, false, false, false, RT_PREFER_FAST_BUILD),
            RT_PREFER_FAST_TRACE
        );
        assert_eq!(
            rt_flags_with(FastTrace::Blas, FastBuild::Off, false, false, true, RT_PREFER_FAST_BUILD),
            RT_PREFER_FAST_BUILD
        );
        assert_eq!(
            rt_flags_with(FastTrace::Off, FastBuild::Off, true, false, false, RT_PREFER_FAST_BUILD),
            RT_PREFER_FAST_TRACE
        );
        assert_eq!(
            rt_flags_with(FastTrace::Off, FastBuild::Off, true, false, true, RT_PREFER_FAST_BUILD),
            RT_PREFER_FAST_BUILD
        );
        assert_eq!(
            rt_flags_with(FastTrace::Blas, FastBuild::Tlas, false, false, true, RT_PREFER_FAST_BUILD),
            RT_PREFER_FAST_BUILD
        );
    }

    #[test]
    fn extra_fast_trace_modes_select_the_right_structures() {
        use FastTrace::*;
        for f in 0u32..=0x3F {
            for top in [false, true] {
                let off = rt_flags_with(FastTrace::Off, FastBuild::Off, false, true, top, f);
                assert_eq!(off, f);
                let out = rt_flags_with(All, FastBuild::Off, false, false, top, f);
                assert_eq!(out & !0x3F, 0);
                assert_eq!(out & 0x4, 0x4);
                assert_eq!(out & 0x8, 0);
                assert_eq!(out & !0xC, f & !0xC, "only the two preference bits change");
            }
        }
        assert_eq!(rt_flags_with(Tlas, FastBuild::Off, false, false, true, 0x8 | 0x1), 0x4 | 0x1);
        assert_eq!(rt_flags_with(Tlas, FastBuild::Off, false, false, false, 0x8 | 0x1), 0x8 | 0x1);
        assert_eq!(rt_flags_with(Static, FastBuild::Off, false, false, false, 0x8 | 0x2), 0x4 | 0x2);
        assert_eq!(rt_flags_with(Static, FastBuild::Off, false, false, false, 0x8 | 0x1), 0x8 | 0x1);
        assert_eq!(rt_flags_with(Rdna4, FastBuild::Off, false, false, true, 0x8), 0x4);
        assert_eq!(rt_flags_with(Rdna4, FastBuild::Off, false, false, false, 0x8 | 0x1), 0x8 | 0x1);
        assert_eq!(rt_flags_with(Rdna4, FastBuild::Off, false, true, false, 0x8 | 0x1), 0x4 | 0x1);
        assert_eq!(rt_flags_with(TlasFast, FastBuild::Off, false, false, true, 0x4 | 0x1), 0x8 | 0x1);
        assert_eq!(rt_flags_with(TlasFast, FastBuild::Off, false, false, false, 0x4 | 0x1), 0x4 | 0x1);
    }

    #[test]
    fn parsers_read_the_words_and_fall_back_to_off() {
        assert_eq!(fast_trace_from(None), FastTrace::Off);
        for off in ["", "0", "off", "OFF", "false", "no", "garbage"] {
            assert_eq!(fast_trace_from(Some(off)), FastTrace::Off, "{off:?}");
        }
        assert_eq!(fast_trace_from(Some(" BLAS ")), FastTrace::Blas);
        assert_eq!(fast_trace_from(Some("all")), FastTrace::All);
        assert_eq!(fast_trace_from(Some("tlas")), FastTrace::Tlas);
        for on in ["static", "1", "on", "TRUE", "yes", " yes "] {
            assert_eq!(fast_trace_from(Some(on)), FastTrace::Static, "{on:?}");
        }
        assert_eq!(fast_trace_from(Some("tlas_fast")), FastTrace::TlasFast);
        assert_eq!(fast_trace_from(Some("rdna4")), FastTrace::Rdna4);

        assert_eq!(fast_build_from(None), FastBuild::Off);
        for off in ["", "0", "off", "OFF", "false", "no", "default", " default ", "garbage"] {
            assert_eq!(fast_build_from(Some(off)), FastBuild::Off, "{off:?}");
        }
        assert_eq!(fast_build_from(Some(" tlas ")), FastBuild::Tlas);
        for on in ["dynamic", "1", "on", "true", "YES"] {
            assert_eq!(fast_build_from(Some(on)), FastBuild::Dynamic, "{on:?}");
        }

        assert!(!static_fast_trace_from(None));
        for off in ["", "0", "off", "false", "no", "garbage"] {
            assert!(!static_fast_trace_from(Some(off)), "{off:?}");
        }
        for on in ["1", "on", "TRUE", "yes", " yes "] {
            assert!(static_fast_trace_from(Some(on)), "{on:?}");
        }
    }
}

fn host_inputs(
    top: bool,
    flags: u32,
    count: u32,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    instances: u64,
) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: if top {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL
        } else {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL
        },
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(rt_build_flags(top, flags) as i32),
        NumDescs: if top { count } else { geometries.len() as u32 },
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: if top {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: instances }
        } else {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: geometries.as_ptr() }
        },
    }
}

pub(crate) fn prebuild(inputs: u64, stream: u64) -> Option<[u64; 3]> {
    let Some(ready) = ready() else {
        C[C_PREBUILD_CONSOLE].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    if stream != 0 {
        C[C_PREBUILD_STREAM].fetch_add(1, Ordering::Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                stream = format_args!("{stream:#x}"),
                "host ray tracing: a prebuild with a stream description; answered with the host's sizes of its \
                 inputs, the description not read"
            );
        });
    }
    let stand_in = ready.empty_gpu;
    let sized = header(inputs).and_then(|h| {
        let mut geometries = Vec::new();
        if !h.top {
            for i in 0..u64::from(h.count.min(MOST_GEOMETRIES)) {
                geometries.push(describe(h.descs + i * 56, stand_in)?.desc);
            }
        }
        let instances = if h.top && h.count > 0 { stand_in } else { 0 };
        let inputs = host_inputs(h.top, h.flags, h.count, &geometries, instances);
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        if !opt::prebuild_known(&inputs, &geometries, &mut info) {
            unsafe { ready.device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
            opt::prebuild_remember(&inputs, &geometries, &info);
        }
        Ok((h.top, h.top.then_some(h.count), info))
    });
    match sized {
        Ok((top, top_count, info)) => {
            C[if top { C_PREBUILD_TOP } else { C_PREBUILD_BOTTOM }].fetch_add(1, Ordering::Relaxed);
            if let Some(count) = top_count.filter(|_| info.ResultDataMaxSizeInBytes > 0) {
                let mut asked = top_asks();
                let most = asked.entry(info.ResultDataMaxSizeInBytes).or_insert(0);
                *most = (*most).max(count);
            }
            let result = info.ResultDataMaxSizeInBytes;
            let scratch = if result > 0 { info.ScratchDataSizeInBytes.max(256) } else { info.ScratchDataSizeInBytes };
            Some([result, scratch, info.UpdateScratchDataSizeInBytes])
        }
        Err(r) => {
            r.zero();
            Some([0; 3])
        }
    }
}

#[allow(clippy::type_complexity)]
fn geometry(
    g: u64,
    copies: &mut Vec<(Arc<crate::shadow::Shadow>, u64, u64)>,
) -> Result<
    (
        D3D12_RAYTRACING_GEOMETRY_DESC,
        Option<((u64, u64), u32, bool, u32)>,
        Option<((u64, u64), u32)>,
        Option<(u64, [u32; 12])>,
        Seen,
    ),
    Refusal,
> {
    let Described { mut desc, index_format, vertex_format, transform, indices, vertices, ib, vb, stride, swap } =
        describe(g, 0)?;
    let comp = component(vertex_format).ok_or(Refusal::VertexFormat)?;
    let mut copy_of = |at: u64, len: u64| -> Result<u64, Refusal> {
        let c = crate::shadow::find(at, len).ok_or(Refusal::NoCopy)?;
        if c.left(at) < len {
            return Err(Refusal::NoCopy);
        }
        let gpu = c.gpu(at);
        copies.push((c, at, len));
        Ok(gpu)
    };
    let transform_bytes = if transform != 0 {
        Some((transform, read::<[u32; 12]>(transform).ok_or(Refusal::Unreadable)?))
    } else {
        None
    };
    let quantised = vertex_format == 16;
    let mut positions = None;
    let vertex_gpu = if vertices > 0 {
        let len = u64::from(vertices - 1) * stride + vertex_bytes(vertex_format);
        let gpu = if quantised {
            let header = vb.checked_sub(HEADER).ok_or(Refusal::Header)?;
            crate::pieces::header(header, vb);
            read::<[u32; 8]>(crate::pieces::readable(header, HEADER, crate::pieces::Reader::Header)).ok_or(Refusal::Header)?;
            copy_of(header, HEADER + len)? + HEADER
        } else {
            copy_of(vb, len)?
        };
        if gpu % comp != 0 {
            return Err(Refusal::Alignment);
        }
        if quantised {
            let header = gpu - HEADER;
            positions = Some(((header & !15, header & 15), stride as u32));
            0
        } else {
            gpu
        }
    } else {
        0
    };
    let (index_gpu, decode) = match index_format {
        0 => (0, None),
        57 | 42 => {
            let size = if index_format == 57 { 2 } else { 4 };
            let gpu = copy_of(ib, u64::from(indices) * size)?;
            if gpu % size != 0 {
                return Err(Refusal::Alignment);
            }
            (gpu, None)
        }
        _ => {
            let len = crate::bvh::packed_indices(ib);
            if len == 0 {
                return Err(Refusal::Unreadable);
            }
            let ib_bytes = u32::try_from(len)
                .ok()
                .filter(|&n| n <= u32::MAX - 16)
                .ok_or(Refusal::Unreadable)?;
            let gpu = copy_of(ib, len)?;
            if gpu % 4 != 0 {
                return Err(Refusal::Alignment);
            }
            (0, Some(((gpu & !15, gpu & 15), indices / 3, swap, ib_bytes)))
        }
    };
    unsafe {
        let t = &mut desc.Anonymous.Triangles;
        t.Transform3x4 = 0;
        t.IndexBuffer = index_gpu;
        t.VertexBuffer.StartAddress = vertex_gpu;
    }
    #[cfg(feature = "diagnostics")]
    let seen = Source {
        vertices_at: vb,
        indices_at: ib,
        transform_at: transform,
        stride,
        vertex_format,
        index_format,
        swap,
        vertices,
        indices,
    };
    #[cfg(not(feature = "diagnostics"))]
    let seen = ();
    Ok((desc, decode, positions, transform_bytes, seen))
}

fn place_transforms(l: &HostList, jobs: &mut Vec<Job>) {
    let n: usize = jobs.iter().map(|j| j.transforms.len()).sum();
    if n == 0 {
        return;
    }
    let Some((gpu, data)) = l.scratch(48 * n as u64) else {
        C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
        let mut m = map();
        jobs.retain(|j| {
            if j.transforms.is_empty() {
                return true;
            }
            if let Some(old) = m.as_mut().and_then(|m| refused_job_at(m, j))
                && fence_publish()
            {
                l.hold(Box::new(old));
            }
            false
        });
        return;
    };
    let mut at = 0u64;
    for job in jobs.iter_mut() {
        for &(g, _, bytes) in &job.transforms {
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<u8>(), data.add(at as usize), 48) };
            job.geometries[g].Anonymous.Triangles.Transform3x4 = gpu + at;
            at += 48;
        }
    }
    C[C_TRANSFORMS].fetch_add(n as u64, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    {
        let kept: Vec<(u64, [u32; 12])> =
            jobs.iter().flat_map(|j| j.transforms.iter().map(|&(_, at, bytes)| (at, bytes))).collect();
        l.defer_host(move || transforms_checked(&kept));
    }
}

#[cfg(feature = "diagnostics")]
fn transforms_checked(kept: &[(u64, [u32; 12])]) {
    for &(at, bytes) in kept {
        let mut now = [0u32; 12];
        let to = unsafe { std::slice::from_raw_parts_mut(now.as_mut_ptr().cast::<u8>(), 48) };
        let i = if !crate::host::read_title(at as *const u8, to) {
            T_UNREADABLE
        } else if now != bytes {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    at = format_args!("{at:#x}"),
                    "host ray tracing: a geometry transform changed in title memory between the title's build call and \
                     the submission of its list, the build used the bytes at the call (the first 8 are said)"
                );
            }
            T_CHANGED
        } else {
            T_SAME
        };
        TRANSFORM_CHECK[i].fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(feature = "diagnostics")]
static TRANSFORM_CHECK: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
#[cfg(feature = "diagnostics")]
const T_SAME: usize = 0;
#[cfg(feature = "diagnostics")]
const T_CHANGED: usize = 1;
#[cfg(feature = "diagnostics")]
const T_UNREADABLE: usize = 2;

fn record(list: usize, jobs: Vec<Job>, rehydrate: bool) {
    let copies = COPIES.with(|c| std::mem::take(&mut *c.borrow_mut()));
    if jobs.is_empty() {
        return;
    }
    let Some(ready) = made() else { return };
    let done = crate::list::with_recording(list as crate::object::This, |l, state| {
        for (copy, at, len) in &copies {
            copy.refresh(l, *at, *len, Ask::sized(Who::RtRange, *len));
        }
        let passes = record_jobs(ready, l, jobs, rehydrate);
        if passes {
            state.host_compute_lost();
        }
    });
    if done.is_none() {
        C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
    }
}

#[inline]
fn next_indexed<'a, T>(items: &'a [(usize, T)], cursor: &mut usize, index: usize) -> Option<&'a T> {
    while items.get(*cursor).is_some_and(|(at, _)| *at < index) {
        *cursor += 1;
    }
    let (at, item) = items.get(*cursor)?;
    if *at != index {
        return None;
    }
    *cursor += 1;
    Some(item)
}

#[cfg(test)]
mod indexed_table_tests {
    use super::next_indexed;

    #[test]
    fn sorted_cursor_matches_linear_lookup_for_sparse_indices() {
        let tables = [(1usize, 10usize), (4, 40), (7, 70)];
        let mut cursor = 0;

        for index in 0..9 {
            let expected = tables
                .iter()
                .find(|(at, _)| *at == index)
                .map(|(_, value)| value);
            assert_eq!(next_indexed(&tables, &mut cursor, index), expected);
        }
        assert_eq!(cursor, tables.len());
    }

    #[test]
    #[ignore = "microbenchmark; run in release mode with --ignored --nocapture"]
    fn benchmark_sorted_table_cursor() {
        use std::{hint::black_box, time::Instant};

        for (jobs, rounds) in [(64usize, 1_000usize), (256, 250), (1_024, 50), (4_096, 5)] {
            let tables: Vec<(usize, usize)> =
                (0..jobs).step_by(2).map(|index| (index, index)).collect();

            let begin = Instant::now();
            for _ in 0..rounds {
                for job in 0..jobs {
                    black_box(
                        tables
                            .iter()
                            .find(|(at, _)| *at == job)
                            .map(|(_, value)| value),
                    );
                }
            }
            let linear = begin.elapsed();

            let begin = Instant::now();
            for _ in 0..rounds {
                let mut cursor = 0;
                for job in 0..jobs {
                    black_box(next_indexed(&tables, &mut cursor, job));
                }
            }
            let sorted = begin.elapsed();

            println!(
                "rt_table_lookup jobs={jobs} tables={} rounds={rounds} linear_find={:.2} ms sorted_cursor={:.2} ms speedup={:.2}x",
                tables.len(),
                linear.as_secs_f64() * 1_000.0,
                sorted.as_secs_f64() * 1_000.0,
                linear.as_secs_f64() / sorted.as_secs_f64().max(1e-9),
            );
        }
    }
}

fn record_jobs(ready: &Ready, l: &HostList, mut jobs: Vec<Job>, rehydrate: bool) -> bool {
    let _zone = leila_tracy::zone!("ray tracing: host structure builds recorded");
    let Ok(l4) = l.list.cast::<ID3D12GraphicsCommandList4>() else { return false };
    place_transforms(l, &mut jobs);
    if jobs.is_empty() {
        return false;
    }
    l.note_rt_write();
    let mut displaced: Vec<Structure> = Vec::new();
    let keep_on = keep_indices_on();
    if keep_on {
        let m = map_read();
        for i in 0..jobs.len() {
            let j = &jobs[i];
            if j.flags & 0x20 == 0 || j.top || j.decodes.is_empty() {
                continue;
            }
            let sig = job_geom_signature(j);
            let kept = m
                .as_ref()
                .and_then(|m| m.get(&j.dest))
                .filter(|s| {
                    !s.top
                        && s.updatable
                        && update_compatible((s.top, s.updatable, s.build_flags, s.geom_sig), j.top, j.flags, sig)
                })
                .and_then(|s| s.indices.clone())
                .filter(|k| k.takes(&j.decodes));
            jobs[i].kept = kept;
            jobs[i].kept_taken = jobs[i].kept.is_some();
        }
    }
    for job in &mut jobs {
        let Some(kept) = job.kept.clone() else { continue };
        for &(g, at, ..) in &kept.at {
            job.geometries[g].Anonymous.Triangles.IndexBuffer = at;
        }
        l.keep(&kept.resource);
        C[C_DECODES_KEPT].fetch_add(kept.at.len() as u64, Ordering::Relaxed);
    }
    let share = share_packed_indices();
    let keys = job_decode_keys(&jobs);
    let keeps =
        |j: &Job| keep_on && j.kept.is_none() && !j.top && j.flags & ALLOW_UPDATE != 0 && !j.decodes.is_empty();
    let keep_keys: Vec<Vec<DecodeKey>> = jobs
        .iter()
        .enumerate()
        .map(|(i, j)| if keeps(j) { keys[i].clone() } else { Vec::new() })
        .collect();
    let keep_plan = plan_decode_offsets(&keep_keys, share);
    let keeping = keep_plan.bytes;
    let kept_out =
        (keeping > 0).then(|| buffer(keeping, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing kept indices")).flatten();
    let in_call = |j: &Job| j.kept.is_none() && !(kept_out.is_some() && keeps(j));
    let call_keys: Vec<Vec<DecodeKey>> = jobs
        .iter()
        .enumerate()
        .map(|(i, j)| if in_call(j) { keys[i].clone() } else { Vec::new() })
        .collect();
    let call_plan = plan_decode_offsets(&call_keys, share);
    let positions: u64 = jobs
        .iter()
        .flat_map(|j| j.positions.iter().map(|p| (u64::from(p.2) * 12).next_multiple_of(256)))
        .sum();
    let decoded = call_plan.bytes + positions;
    let out = (decoded > 0)
        .then(|| temporary::input(l, decoded, "ray tracing decoded inputs"))
        .flatten();
    let mut passes = false;
    let mut written: Vec<ID3D12Resource> = Vec::new();
    if decoded > 0 && out.is_none() {
        jobs.retain(|j| {
            if (!in_call(j) || j.decodes.is_empty()) && j.positions.is_empty() {
                return true;
            }
            if let Some(old) = map().as_mut().and_then(|m| refused_job_at(m, j))
                && fence_publish()
            {
                displaced.push(old);
            }
            false
        });
    }
    let call_base = out.as_ref().map(|o| {
        unsafe { o.GetGPUVirtualAddress() }
    });
    let mut call = call_base.map(|base| (base, call_plan.bytes));
    let own = kept_out.as_ref().map(|o| {
        unsafe { o.GetGPUVirtualAddress() }
    });
    if jobs.iter().any(|j| j.kept.is_none() && !j.decodes.is_empty()) {
        ready.decode.bind(l);
        passes = true;
    }
    for (job_index, job) in jobs.iter_mut().enumerate() {
        if job.kept.is_some() {
            continue;
        }
        let keep = kept_out.is_some() && keeps(job);
        let plan = if keep { &keep_plan } else { &call_plan };
        let base = if keep { own } else { call_base };
        let mut at_kept = Vec::new();
        for (decode_index, &(g, (source, bias), triangles, swap, ib_bytes)) in job.decodes.iter().enumerate() {
            let Some(base) = base else { break };
            let to = base + plan.offsets[job_index][decode_index];
            if plan.dispatch[job_index][decode_index] {
                unsafe {
                    let vertex_count = job.geometries[g].Anonymous.Triangles.VertexCount;
                    let constants = [triangles, u32::from(swap), bias as u32, vertex_count, ib_bytes];
                    l.list.SetComputeRoot32BitConstants(0, 5, constants.as_ptr().cast(), 0);
                    l.list.SetComputeRootShaderResourceView(1, source);
                    l.list.SetComputeRootUnorderedAccessView(2, to);
                    l.list.Dispatch(triangles.div_ceil(2).div_ceil(64).max(1), 1, 1);
                }
                C[C_DECODED].fetch_add(1, Ordering::Relaxed);
            }
            job.geometries[g].Anonymous.Triangles.IndexBuffer = to;
            at_kept.push((g, to, triangles, swap));
        }
        if keep && let Some(resource) = &kept_out {
            job.kept = Some(Arc::new(Kept { resource: resource.clone(), at: at_kept }));
        }
    }
    if jobs.iter().any(|j| !j.positions.is_empty()) {
        ready.positions.bind(l);
        passes = true;
    }
    if let Some((base, at)) = call.as_mut() {
        for job in &mut jobs {
            for &(g, (source, bias), vertices, stride) in &job.positions {
                unsafe {
                    let constants = [vertices, stride, bias as u32, 0];
                    l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                    l.list.SetComputeRootShaderResourceView(1, source);
                    l.list.SetComputeRootUnorderedAccessView(2, *base + *at);
                    l.list.Dispatch(vertices.div_ceil(64).max(1), 1, 1);
                    job.geometries[g].Anonymous.Triangles.VertexBuffer.StartAddress = *base + *at;
                }
                *at += (u64::from(vertices) * 12).next_multiple_of(256);
                C[C_POSITIONS].fetch_add(1, Ordering::Relaxed);
                C[C_POSITION_VERTICES].fetch_add(u64::from(vertices), Ordering::Relaxed);
            }
        }
    }
    written.extend(out.into_iter());
    written.extend(kept_out.into_iter());
    type InstanceTable = (ID3D12Resource, Arc<Holds>, Arc<Vec<Arc<Range>>>);
    let mut tables: Vec<(usize, InstanceTable)> = Vec::new();
    let mut arrays_written: Vec<u64> = Vec::new();
    for (k, job) in jobs.iter_mut().enumerate() {
        if job.top {
            job.array = instance_array(job);
        }
        let Some((source, bias)) = job.instances else { continue };
        let Some(array) = job.array.clone() else {
            continue;
        };
        let Some(out) = temporary::input(l, u64::from(job.count) * 64, "ray tracing instances") else {
            continue;
        };
        let live = live();
        let (table, offsets, holds) = (&live.table, &live.offsets, live.holds.clone());
        let ranges = live.ranges.clone();
        let (table_gpu, offsets_gpu) = if let Some(gpu) = &live.gpu {
            if let Some(resource) = &gpu.slab.resource {
                l.keep(resource);
            }
            (gpu.table_gpu, gpu.offsets_gpu)
        } else {
            let bytes = (table.len() as u64 * 8).max(16);
            let Some((table_gpu, data)) = l.scratch(bytes) else { continue };
            unsafe { std::ptr::copy_nonoverlapping(table.as_ptr().cast::<u8>(), data, table.len() * 8) };
            let bytes = (offsets.len() as u64 * 4).max(16);
            let Some((offsets_gpu, data)) = l.scratch(bytes) else { continue };
            unsafe { std::ptr::copy_nonoverlapping(offsets.as_ptr().cast::<u8>(), data, offsets.len() * 4) };
            (table_gpu, offsets_gpu)
        };
        let batched = live_slab_on();
        let first = !batched || arrays_written.is_empty();
        let wait = first || arrays_written.contains(&array.at);
        if wait {
            arrays_written.clear();
        }
        arrays_written.push(array.at);
        if first {
            ready.copies.instances.bind(l);
        }
        l.hold(Box::new(array.clone()));
        #[cfg(feature = "diagnostics")]
        count_instances(&job.described, table, offsets);
        let array_gpu = ready.copies.gpu + array.at;
        unsafe {
            let constants = [job.count, (table.len() / 2) as u32, bias, 0];
            l.list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
            l.list.SetComputeRootShaderResourceView(1, source - u64::from(bias));
            l.list.SetComputeRootShaderResourceView(2, table_gpu);
            l.list.SetComputeRootShaderResourceView(3, offsets_gpu);
            l.list.SetComputeRootUnorderedAccessView(4, out.GetGPUVirtualAddress());
            l.list.SetComputeRootUnorderedAccessView(
                5,
                ready.counts_gpu + u64::from(leila_shader::emit::sites::RT_COUNTS) * 4,
            );
            l.list.SetComputeRootUnorderedAccessView(6, array_gpu);
            if wait {
                l.list.ResourceBarrier(&[uav_barrier_for(&ready.copies._pool)]);
            }
            l.list.ResourceBarrier(&[uav_barrier()]);
            l.list.Dispatch(job.count.div_ceil(64), 1, 1);
        }
        l.keep(&ready.counts);
        POS[X_ARRAYS].fetch_add(1, Ordering::Relaxed);
        passes = true;
        tables.push((k, (out.clone(), holds, ranges)));
        written.push(out);
    }
    if !written.is_empty() {
        let mut barriers = Vec::with_capacity(written.len() + 2);
        barriers.push(uav_barrier_for(&ready.counts));
        barriers.push(uav_barrier_for(&ready.copies._pool));
        barriers.extend(written.iter().map(|w| {
            transition(w, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)
        }));
        unsafe { l.list.ResourceBarrier(&barriers) };
        for w in &written {
            l.keep(w);
        }
    }
    let mut descs = Vec::new();
    let mut scratch_at: Vec<(Result<u64, u64>, u64, u64)> = Vec::new();
    let mut scratch_len = 0u64;
    let mut writes: Vec<(usize, Arc<Range>)> = Vec::new();
    let skip_sizes = skip_update_sizes_on();
    let standing_compactable: Vec<Option<bool>> = if skip_sizes {
        let m = map_read();
        jobs.iter()
            .enumerate()
            .map(|(i, j)| {
                if j.flags & 0x20 == 0 || jobs[..i].iter().any(|e| e.dest == j.dest) {
                    return None;
                }
                let s = m.as_ref()?.get(&j.dest)?;
                (s.top == j.top && s.updatable).then_some(s.compactable)
            })
            .collect()
    } else {
        Vec::new()
    };
    let post_qwords = if skip_sizes {
        jobs.iter()
            .enumerate()
            .filter(|(i, j)| {
                takes_size(j.flags, standing_compactable.get(*i).copied().flatten(), !j.posts.is_empty())
            })
            .count() as u64
    } else {
        jobs.iter().filter(|j| j.flags & ALLOW_COMPACTION != 0).count() as u64
    };
    let post = (post_qwords > 0).then(|| post_build(post_qwords)).flatten();
    let mut slots = 0u32;
    #[allow(clippy::type_complexity)]
    let mut tops: Vec<(u64, ID3D12Resource, u64, Option<Arc<Span>>, Option<Arc<Holds>>)> = Vec::new();
    {
        let mut table_cursor = 0;
        for (k, job) in jobs.iter_mut().enumerate() {
            let instances = next_indexed(&tables, &mut table_cursor, k);
            if job.top && job.count > 0 && job.array.is_none() {
                if let Some(old) = map().as_mut().and_then(|m| refused_at(m, job.dest, 0))
                    && fence_publish()
                {
                    displaced.push(old);
                }
                continue;
            }
            if job.top && job.count > 0 && instances.is_none() {
                Refusal::NoCopy.count();
                if let Some(old) = map().as_mut().and_then(|m| refused_at(m, job.dest, 0))
                    && fence_publish()
                {
                    displaced.push(old);
                }
                continue;
            }
            let mapped = map_read().as_ref().and_then(|m| m.get(&job.dest)).map(|s| {
                (
                    s.top,
                    s.updatable,
                    s.size,
                    s.resource.clone(),
                    s.gpu,
                    s.lease.clone(),
                    s.build_flags,
                    s.geom_sig,
                    s.compactable,
                )
            });
            let geom_sig = job_geom_signature(job);
            let can_update = mapped
                .as_ref()
                .is_some_and(|s| update_compatible((s.0, s.1, s.6, s.7), job.top, job.flags, geom_sig));
            let (flags, updating, fell_back) = normalize_update_flags(job.flags, can_update);
            if fell_back {
                C[C_UPDATE_WITHOUT].fetch_add(1, Ordering::Relaxed);
            }
            let instance_descs = instances.map_or(0, |t| unsafe { t.0.GetGPUVirtualAddress() });
            let inputs = host_inputs(job.top, flags, job.count, &job.geometries, instance_descs);
            let info = job.info;
            let prev_compactable = mapped.as_ref().filter(|_| updating).is_some_and(|s| s.8);
            let standing = if skip_sizes {
                updating.then(|| mapped.as_ref().filter(|s| s.0 == job.top && s.1).map(|s| s.8)).flatten()
            } else {
                None
            };
            let compactable = if skip_sizes {
                flags & ALLOW_COMPACTION != 0 && standing.unwrap_or(true)
            } else {
                flags & ALLOW_COMPACTION != 0 || (updating && prev_compactable)
            };
            let sizes = if skip_sizes { takes_size(flags, standing, !job.posts.is_empty()) } else { compactable }
                && slots < post_qwords as u32;
            if skip_sizes && updating && flags & ALLOW_COMPACTION != 0 && !sizes {
                C[C_UPDATE_UNSIZED].fetch_add(1, Ordering::Relaxed);
            }
            let placed = match &job.block {
                Some(block) => Some((block.clone(), job.dest, None)),
                None => match mapped.filter(|s| s.0 == job.top && s.2 >= info.ResultDataMaxSizeInBytes && s.5.is_some()) {
                    Some(s) => {
                        C[C_IN_PLACE].fetch_add(1, Ordering::Relaxed);
                        Some((s.3, s.4, s.5))
                    }
                    None => Lease::take(info.ResultDataMaxSizeInBytes)
                        .map(|l| (l.resource.clone(), l.gpu, Some(Arc::new(l)))),
                },
            };
            let title_range = job.block.as_ref().map(|_| range_at(job.dest).map_or(0, |r| r.1));
            let mut m = map();
            let m = m.get_or_insert_with(BTreeMap::new);
            let Some((resource, gpu, lease)) = placed else {
                if let Some(old) = refused_at(m, job.dest, 0)
                    && fence_publish()
                {
                    displaced.push(old);
                }
                continue;
            };
            let stable = !(0x20 | ALLOW_COMPACTION);
            if updating
                && !m.get(&job.dest).is_some_and(|s| {
                    s.gpu == gpu
                        && s.top == job.top
                        && s.updatable
                        && (s.build_flags & stable) == (flags & stable)
                        && s.geom_sig == geom_sig
                })
            {
                if let Some(old) = refused_at(m, job.dest, 0)
                    && fence_publish()
                {
                    displaced.push(old);
                }
                continue;
            }
            if job.kept_taken && !updating {
                C[C_UPDATE_WITHOUT].fetch_add(1, Ordering::Relaxed);
                if let Some(old) = refused_at(m, job.dest, 0)
                    && fence_publish()
                {
                    displaced.push(old);
                }
                continue;
            }
            {
                let full = info.ResultDataMaxSizeInBytes;
                let writes = if updating { m.get(&job.dest).map_or(full, |s| s.size) } else { full };
                let room = build_room(job.span.as_ref().map(|s| s.1), title_range);
                if writes > room {
                    C[C_LARGER].fetch_add(1, Ordering::Relaxed);
                    if let Some(old) = refused_at(m, job.dest, 0)
                        && fence_publish()
                    {
                        displaced.push(old);
                    }
                    continue;
                }
            }
            let need = if updating { info.UpdateScratchDataSizeInBytes } else { info.ScratchDataSizeInBytes };
            let scratch_pos = match job.scratch {
                Some((at, range)) => {
                    if need <= range {
                        Ok(at)
                    } else if updating {
                        C[C_SCRATCH_SHORT].fetch_add(1, Ordering::Relaxed);
                        if let Some(old) = refused_at(m, job.dest, job.flags)
                            && fence_publish()
                        {
                            displaced.push(old);
                        }
                        continue;
                    } else {
                        let offset = scratch_len;
                        scratch_len += need.max(1).next_multiple_of(256);
                        Err(offset)
                    }
                }
                None => {
                    let offset = scratch_len;
                    scratch_len += need.max(1).next_multiple_of(256);
                    Err(offset)
                }
            };
            let size = match &lease {
                Some(l) => l.len,
                None if updating => m.get(&job.dest).map_or(info.ResultDataMaxSizeInBytes, |s| s.size),
                None => info.ResultDataMaxSizeInBytes,
            };
            scratch_at.push((scratch_pos, need.max(1), size.max(1)));
            l.keep(&resource);
            let span = job.span.as_ref().map(|s| s.0.clone());
            keep_span(l, &span);
            if let Some(lease) = &lease {
                l.hold(Box::new(lease.clone()));
            }
            let holds = instances.map(|t| t.1.clone());
            if let Some(h) = &holds {
                keep_holds(l, h);
            }
            let ranges = instances.map(|t| t.2.clone());
            if let Some(r) = &ranges {
                l.hold(Box::new(r.clone()));
            }
            let range = if job.top {
                job.array.clone()
            } else {
                let (len, triangles) = copy_len(&job.geometries);
                let own = m
                    .get(&job.dest)
                    .filter(|s| s.gpu == gpu)
                    .and_then(|s| s.range.clone())
                    .filter(|r| r.len >= len);
                let range = if triangles == 0 {
                    None
                } else if let Some(own) = own {
                    POS[X_IN_PLACE].fetch_add(1, Ordering::Relaxed);
                    Some(own)
                } else {
                    allocate(len, triangles, false)
                };
                if let Some(r) = &range {
                    writes.push((k, r.clone()));
                }
                range
            };
            let query_post_build =
                emit_post_build_query(flags & ALLOW_COMPACTION != 0, updating, skip_update_post_build());
            let slot = post.as_ref().filter(|_| sizes && query_post_build).map(|p| {
                slots += 1;
                (p.clone(), slots - 1)
            });
            let at = slot.as_ref().map(|s| s.1);
            let prev_compacted = if updating { m.get(&job.dest).and_then(|s| s.compacted.clone()) } else { None };
            let fallback_slot = (!query_post_build).then(|| prev_compacted.clone()).flatten();
            if job.top {
                tops.push((job.dest, resource.clone(), gpu, span.clone(), holds.clone()));
            }
            if updating && m.get(&job.dest).is_some_and(Structure::resized) {
                C[C_UPDATE_RESIZED].fetch_add(1, Ordering::Relaxed);
            }
            let (compacted, updated) = if updating { (prev_compacted, slot) } else { (slot, None) };
            if let Some(old) = put(
                m,
                job.dest,
                Structure {
                    resource,
                    gpu,
                    size,
                    lease,
                    span,
                    top: job.top,
                    updatable: flags & 0x1 != 0,
                    build_flags: flags & !0x20,
                    geom_sig,
                    holds,
                    range,
                    ranges,
                    compactable,
                    compacted,
                    updated,
                    indices: job.kept.clone(),
                },
            ) && fence_publish()
            {
                displaced.push(old);
            }
            descs.push((
                D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: gpu,
                    Inputs: inputs,
                    SourceAccelerationStructureData: if updating { gpu } else { 0 },
                    ScratchAccelerationStructureData: 0,
                },
                k,
                at,
                fallback_slot,
            ));
            let counter = match (rehydrate, job.top, updating) {
                (true, ..) => C_REHYDRATES,
                (_, true, _) => C_TOPS,
                (_, _, true) => C_UPDATES,
                _ => C_BUILDS,
            };
            C[counter].fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            if job.top {
                let described = Arc::new(std::mem::take(&mut job.described));
                with(&TOPS, |m| {
                    let builds = m.entry(job.dest).or_default();
                    builds.push_front(described);
                    builds.truncate(KEPT_BUILDS);
                });
            } else {
                let how = match (rehydrate, updating, job.flags & 0x20 != 0) {
                    (true, ..) => "rehydrated",
                    (_, true, _) => "updated",
                    (_, false, true) => "built (an update without a structure)",
                    _ => "built",
                };
                let geometries = job
                    .geometries
                    .iter()
                    .enumerate()
                    .map(|(g, d)| {
                        let t = unsafe { d.Anonymous.Triangles };
                        Geometry {
                            vertex_format: t.VertexFormat.0 as u32,
                            stride: t.VertexBuffer.StrideInBytes,
                            vertices: t.VertexCount,
                            index_format: t.IndexFormat.0 as u32,
                            indices: t.IndexCount,
                            transform: t.Transform3x4 != 0,
                            packed: job.decodes.iter().any(|x| x.0 == g),
                            quantised: job.positions.iter().any(|x| x.0 == g),
                            opaque: d.Flags.0 & 1 != 0,
                            source: job.sources[g],
                        }
                    })
                    .collect();
                with(&MADE, |m| m.insert(job.dest, Made { how: how.to_owned(), geometries }));
            }
        }
    }
    for old in displaced {
        l.hold(Box::new(old));
    }
    if descs.is_empty() {
        return passes;
    }
    SCRATCH_MOST.fetch_max(scratch_len, Ordering::Relaxed);
    let scratch = if scratch_len == 0 {
        None
    } else {
        let Some(scratch) = temporary::scratch(l, scratch_len, "ray tracing scratch") else {
            let mut m = map();
            for (_, k, _, _) in &descs {
                if let Some(old) = m.as_mut().and_then(|m| refused_at(m, jobs[*k].dest, 0))
                    && fence_publish()
                {
                    l.hold(Box::new(old));
                }
            }
            return passes;
        };
        Some(scratch)
    };
    let base = scratch.as_ref().map_or(0, |s| unsafe { s.GetGPUVirtualAddress() });
    let mut before = vec![uav_barrier()];
    if let Some(p) = &post {
        before.push(transition(&p.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
    }
    unsafe { l4.ResourceBarrier(&before) };
    l.used_pipeline("[layer: host ray-tracing builds]");
    if !writes.is_empty() {
        write_copies(&ready.copies, l, &jobs, &writes);
        passes = true;
    }
    crate::cardzones::own(l, "layer: ray-tracing structure builds");
    unsafe {
        let post_gpu = post.as_ref().map_or(0, |p| p.resource.GetGPUVirtualAddress());
        let mut batch = (descs.len() > 1).then(BuildBatch::default);
        for ((desc, k, slot, _), &(at, scratch_size, result_size)) in descs.iter_mut().zip(&scratch_at) {
            if desc.SourceAccelerationStructureData != 0
                && !jobs[*k].top
                && slot.is_none()
                && crate::ablate::left_out(crate::flip::NO_BUILDS)
            {
                continue;
            }
            desc.ScratchAccelerationStructureData = match at {
                Ok(title) => title,
                Err(offset) => base + offset,
            };
            if batch.as_mut().is_some_and(|batch| {
                batch.push(
                    jobs[*k].top,
                    desc.DestAccelerationStructureData,
                    result_size,
                    desc.ScratchAccelerationStructureData,
                    scratch_size,
                )
            }) {
                l4.ResourceBarrier(&[uav_barrier()]);
            }
            let info = slot.map(|s| D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                DestBuffer: post_gpu + 8 * u64::from(s),
                InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
            });
            l4.BuildRaytracingAccelerationStructure(desc, info.as_ref().map(std::slice::from_ref));
        }
        l4.ResourceBarrier(&[uav_barrier()]);
    }
    for (dest, resource, gpu, span, holds) in &tops {
        shown_built(l, *dest, resource, *gpu, span, holds);
    }
    give_sizes(l, post.as_ref(), &jobs, &descs);
    if let Some(scratch) = &scratch {
        l.keep(scratch);
    }
    drop(jobs);
    passes
}

const ALLOW_COMPACTION: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;
const ALLOW_UPDATE: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;

fn keep_indices_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_RT_KEEP_INDICES"))
}

fn skip_update_sizes_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_RT_SKIP_UPDATE_SIZES"))
}

fn takes_size(flags: u32, standing: Option<bool>, asked: bool) -> bool {
    flags & ALLOW_COMPACTION != 0 && (standing.unwrap_or(true) || asked)
}

#[cfg(test)]
mod rt_update_tests {
    use super::{ALLOW_COMPACTION, ALLOW_UPDATE, RT_PERFORM_UPDATE, same_decodes, takes_size};

    #[test]
    fn updates_of_compacted_structures_write_no_compacted_size() {
        let flags = ALLOW_UPDATE | ALLOW_COMPACTION;
        assert!(takes_size(flags, None, false));
        assert!(takes_size(flags | RT_PERFORM_UPDATE, Some(true), false));
        assert!(!takes_size(flags | RT_PERFORM_UPDATE, Some(false), false));
        assert!(takes_size(flags | RT_PERFORM_UPDATE, Some(false), true));
        assert!(!takes_size(ALLOW_UPDATE, None, true));
    }

    #[test]
    fn kept_indices_serve_only_the_same_decodes() {
        let kept = [(0usize, 0x1000u64, 64u32, false), (2, 0x1100, 9, true)];
        let decodes = [(0usize, (0xa000u64, 12u64), 64u32, false, 384u32), (2, (0xb000, 12), 9, true, 384)];
        let moved = [(0usize, (0xc000u64, 4u64), 64u32, false, 384u32), (2, (0xd000, 4), 9, true, 384)];
        assert!(same_decodes(&kept, &decodes));
        assert!(same_decodes(&kept, &moved));
        assert!(!same_decodes(&kept, &[(1, (0xa000, 12), 64, false, 384), (2, (0xb000, 12), 9, true, 384)]));
        assert!(!same_decodes(&kept, &[(0, (0xa000, 12), 63, false, 384), (2, (0xb000, 12), 9, true, 384)]));
        assert!(!same_decodes(&kept, &[(0, (0xa000, 12), 64, true, 384), (2, (0xb000, 12), 9, true, 384)]));
        assert!(!same_decodes(&kept, &decodes[..1]));
    }
}

fn normalize_update_flags(mut flags: u32, can_update: bool) -> (u32, bool, bool) {
    let fell_back = flags & 0x20 != 0 && !can_update;
    if fell_back {
        flags &= !0x20;
    }
    let updating = flags & 0x20 != 0;
    (flags, updating, fell_back)
}

fn skip_update_post_build() -> bool {
    static SKIP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SKIP.get_or_init(|| {
        crate::host::on_wine() && !std::env::var("LEILA_WINE_AS_UPDATE_QUERY").is_ok_and(|v| v.trim() == "1")
    })
}

fn emit_post_build_query(compactable: bool, updating: bool, on_wine: bool) -> bool {
    compactable && !(updating && on_wine)
}

fn post_build(qwords: u64) -> Option<Arc<PostBuild>> {
    let (resource, data) = host()?.shared_scratch(crate::hostmem::Pool::RayTracing, qwords * 8).or_else(|| {
        C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
        None
    })?;
    crate::host::name(&resource, || "host ray tracing: compacted sizes".into());
    unsafe { std::ptr::write_bytes(data, 0, qwords as usize * 8) };
    Some(Arc::new(PostBuild { resource, data }))
}

fn give_sizes(
    l: &HostList,
    post: Option<&Arc<PostBuild>>,
    jobs: &[Job],
    descs: &[(
        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
        usize,
        Option<u32>,
        Option<(Arc<PostBuild>, u32)>,
    )],
) {
    if let Some(post) = post {
        unsafe {
            l.list.ResourceBarrier(&[transition(
                &post.resource,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
        }
        l.keep(&post.resource);
    }
    let mut post_barriers = PostCopyBarriers::new(uav_barrier);
    for (_, k, slot, fallback) in descs {
        let job = &jobs[*k];
        if job.posts.is_empty() {
            continue;
        }
        let source = match (post, slot) {
            (Some(post), Some(slot)) => Some((post, *slot)),
            _ => fallback.as_ref().map(|(p, s)| (p, *s)),
        };
        let Some((src_post, src_slot)) = source else {
            let why = if job.flags & ALLOW_COMPACTION == 0 { C_POST_UNFLAGGED } else { C_POST_NO_BUFFER };
            C[why].fetch_add(job.posts.len() as u64, Ordering::Relaxed);
            continue;
        };
        for &dest in &job.posts {
            if crate::pieces::holds(dest, 8) {
                crate::pieces::refused(crate::pieces::Refused::PostBuild, dest, 8);
                continue;
            }
            crate::bufobj::destination(dest as usize, 8);
            if crate::regions::owned(dest as usize, 8) {
                let from = src_post.data as usize + 8 * src_slot as usize;
                l.defer_write(dest as *mut u8, crate::queue::Written::Mapped(from), 8);
                SLOTS.lock().unwrap_or_else(|e| e.into_inner()).insert(dest, (src_post.clone(), from));
                continue;
            }
            let Some(copy) = crate::shadow::find(dest, 8).filter(|c| c.left(dest) >= 8 && !c.owned() && !c.uploaded())
            else {
                C[C_POST_NO_COPY].fetch_add(1, Ordering::Relaxed);
                continue;
            };
            copy.refresh(l, dest, 8, Ask::sized(Who::RtRange, 8));
            copy.gpu_writes(l, dest, 8);
            l.keep(&src_post.resource);
            unsafe {
                l.list.CopyBufferRegion(&copy.buffer, copy.offset(dest), &src_post.resource, 8 * u64::from(src_slot), 8);
            }
            post_barriers.push(copy.buffer.as_raw() as usize, || uav_barrier_for(&copy.buffer), uav_barrier);
            C[C_POST_GIVEN].fetch_add(1, Ordering::Relaxed);
        }
    }
    let barriers = post_barriers.as_slice();
    if !barriers.is_empty() {
        unsafe { l.list.ResourceBarrier(barriers) };
    }
}

struct PostCopyBarriers<B> {
    inline_keys: [usize; 8],
    inline_len: usize,
    overflow_keys: Option<HashSet<usize>>,
    inline_barriers: [B; 8],
    overflow_barriers: Vec<B>,
}

impl<B> PostCopyBarriers<B> {
    fn new(mut make_empty: impl FnMut() -> B) -> Self {
        Self {
            inline_keys: [0; 8],
            inline_len: 0,
            overflow_keys: None,
            inline_barriers: std::array::from_fn(|_| make_empty()),
            overflow_barriers: Vec::new(),
        }
    }

    fn push(&mut self, key: usize, make_barrier: impl FnOnce() -> B, mut make_empty: impl FnMut() -> B) {
        if let Some(set) = self.overflow_keys.as_mut() {
            if set.insert(key) {
                self.overflow_barriers.push(make_barrier());
            }
            return;
        }
        if self.inline_keys[..self.inline_len].contains(&key) {
            return;
        }
        if self.inline_len < self.inline_keys.len() {
            self.inline_keys[self.inline_len] = key;
            self.inline_barriers[self.inline_len] = make_barrier();
            self.inline_len += 1;
            return;
        }
        let mut keys = HashSet::with_capacity(16);
        let mut barriers = Vec::with_capacity(16);
        for i in 0..self.inline_len {
            keys.insert(self.inline_keys[i]);
            barriers.push(std::mem::replace(&mut self.inline_barriers[i], make_empty()));
        }
        keys.insert(key);
        barriers.push(make_barrier());
        self.overflow_keys = Some(keys);
        self.overflow_barriers = barriers;
    }

    fn as_slice(&self) -> &[B] {
        if self.overflow_keys.is_some() {
            &self.overflow_barriers
        } else {
            &self.inline_barriers[..self.inline_len]
        }
    }
}

const MOST_GROUPS: u32 = 65535;

static TOP_ASKS: Mutex<BTreeMap<u64, u32>> = Mutex::new(BTreeMap::new());

fn top_asks() -> std::sync::MutexGuard<'static, BTreeMap<u64, u32>> {
    TOP_ASKS.lock().unwrap_or_else(|e| e.into_inner())
}

static ARRAYS: Mutex<BTreeMap<u64, Arc<Range>>> = Mutex::new(BTreeMap::new());

fn arrays() -> std::sync::MutexGuard<'static, BTreeMap<u64, Arc<Range>>> {
    ARRAYS.lock().unwrap_or_else(|e| e.into_inner())
}

fn arrays_end(at: u64, len: u64) {
    let ended: Vec<Arc<Range>> = {
        let mut a = arrays();
        let names: Vec<u64> = a.range(at..at + len.max(1)).map(|(&n, _)| n).collect();
        names.into_iter().filter_map(|n| a.remove(&n)).collect()
    };
    drop(ended);
}

fn instance_array(job: &Job) -> Option<Arc<Range>> {
    let len = u64::from(job.count) * 4;
    if let Some(r) = arrays().get(&job.dest).filter(|r| r.len >= len) {
        return Some(r.clone());
    }
    let given = range_at(job.dest).map_or(0, |r| r.1);
    let most = top_asks().range(..=given).map(|(_, &count)| count).max().unwrap_or(0);
    let made = allocate(u64::from(most.max(job.count)) * 4, 0, true);
    match &made {
        Some(r) => {
            if arrays().insert(job.dest, r.clone()).is_some() {
                POS[X_ARRAYS_MOVED].fetch_add(1, Ordering::Relaxed);
            }
        }
        None => {
            if let Some(old) = map().as_mut().and_then(|m| refused_at(m, job.dest, 0))
                && fence_publish()
            {
                crate::host::retire(old);
            }
        }
    }
    made
}

fn write_copies(copies: &Copies, l: &HostList, jobs: &[Job], writes: &[(usize, Arc<Range>)]) {
    l.used_pipeline("[layer: position copies]");
    crate::cardzones::own(l, "layer: position copies for the builds");
    copies.triangles.bind(l);
    let align = |a: u64| (a & !15, (a & 15) as u32);
    for (k, range) in writes {
        let job = &jobs[*k];
        let geometries = job.geometries.len() as u32;
        let mut first = 0u32;
        for (g, d) in job.geometries.iter().enumerate() {
            let triangles = triangles_of(d);
            let t = unsafe { d.Anonymous.Triangles };
            let index_size = match t.IndexFormat {
                DXGI_FORMAT_R16_UINT => 2,
                DXGI_FORMAT_R32_UINT => 4,
                _ => 0,
            };
            let any = if t.VertexBuffer.StartAddress != 0 { t.VertexBuffer.StartAddress } else { copies.gpu };
            let (vb, vbias) = align(any);
            let (ib, ibias) = align(if index_size != 0 && t.IndexBuffer != 0 { t.IndexBuffer } else { any });
            let (tf, tbias) = align(if t.Transform3x4 != 0 { t.Transform3x4 } else { any });
            let groups = triangles.div_ceil(64).clamp(1, MOST_GROUPS);
            let constants = [
                triangles,
                first,
                g as u32,
                geometries,
                t.VertexFormat.0 as u32,
                t.VertexBuffer.StrideInBytes as u32,
                t.VertexCount,
                vbias,
                index_size,
                ibias,
                u32::from(t.Transform3x4 != 0),
                tbias,
                groups * 64,
                0,
                0,
                0,
            ];
            unsafe {
                l.list.SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
                l.list.SetComputeRootShaderResourceView(1, vb);
                l.list.SetComputeRootShaderResourceView(2, ib);
                l.list.SetComputeRootShaderResourceView(3, tf);
                l.list.SetComputeRootUnorderedAccessView(4, copies.gpu + range.at);
                l.list.Dispatch(groups, 1, 1);
            }
            first += triangles;
        }
        l.hold(Box::new(range.clone()));
        POS[X_WRITTEN].fetch_add(1, Ordering::Relaxed);
        POS[X_TRIANGLES].fetch_add(u64::from(first), Ordering::Relaxed);
    }
}

#[cfg(feature = "diagnostics")]
fn count_instances(described: &[[u32; 16]], table: &[u64], offsets: &[u32]) {
    let (mut with, mut without) = (0u64, 0u64);
    let mut unnamed: Vec<u64> = Vec::new();
    for d in described {
        let bottom = u64::from(d[14]) | u64::from(d[15]) << 32;
        if bottom == 0 {
            continue;
        }
        let (mut lo, mut hi) = (0, offsets.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if table[2 * mid] < bottom {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo < offsets.len() && table[2 * lo] == bottom {
            if offsets[lo] != NONE {
                with += 1;
            } else {
                without += 1;
            }
        } else {
            unnamed.push(bottom);
        }
    }
    POS[X_WITH].fetch_add(with, Ordering::Relaxed);
    POS[X_WITHOUT].fetch_add(without, Ordering::Relaxed);
    if !unnamed.is_empty() {
        let n = self::with(&ENDED, |e| unnamed.iter().filter(|a| e.contains_key(a)).count());
        C[C_NAMED_ENDED].fetch_add(n as u64, Ordering::Relaxed);
    }
}

fn structure_copy_wait(l: &HostList, wait: crate::barriers::Wait) {
    if crate::host::on_wine() {
        crate::barriers::wait(l, wait);
    }
}

fn uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    }
}

fn uav_barrier_for(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(resource) },
            }),
        },
    }
}

#[derive(Default)]
struct BuildBatch {
    top: Option<bool>,
    results: BTreeMap<u64, u64>,
    scratch: BTreeMap<u64, u64>,
}

impl BuildBatch {
    fn push(&mut self, top: bool, dest: u64, result_size: u64, scratch: u64, scratch_size: u64) -> bool {
        let dest_end = dest.saturating_add(result_size.max(1));
        let scratch_end = scratch.saturating_add(scratch_size.max(1));
        let overlaps = |ranges: &BTreeMap<u64, u64>, at: u64, end: u64| {
            ranges.range(..end).next_back().is_some_and(|(_, &last_end)| at < last_end)
        };
        let barrier = self.top.is_some_and(|old| old != top)
            || overlaps(&self.results, dest, dest_end)
            || overlaps(&self.scratch, scratch, scratch_end);
        if barrier {
            self.results.clear();
            self.scratch.clear();
        }
        self.top = Some(top);
        self.results.insert(dest, dest_end);
        self.scratch.insert(scratch, scratch_end);
        barrier
    }
}

fn build_room(span: Option<u64>, title_range: Option<u64>) -> u64 {
    match (span, title_range) {
        (Some(span), Some(range)) => span.min(range),
        (Some(span), None) => span,
        (None, Some(range)) => range,
        (None, None) => u64::MAX,
    }
}

#[inline]
fn update_compatible(existing: (bool, bool, u32, u64), top: bool, flags: u32, geom_sig: u64) -> bool {
    let mask = !(0x20 | ALLOW_COMPACTION);
    existing.0 == top && existing.1 && (existing.2 & mask) == (flags & mask) && existing.3 == geom_sig
}

fn geom_signature(
    top: bool,
    count: u32,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    transformed: impl Fn(usize) -> bool,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    top.hash(&mut h);
    count.hash(&mut h);
    if !top {
        geometries.len().hash(&mut h);
        for (g, d) in geometries.iter().enumerate() {
            d.Type.0.hash(&mut h);
            d.Flags.0.hash(&mut h);
            if d.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
                let t = unsafe { d.Anonymous.Triangles };
                t.VertexFormat.0.hash(&mut h);
                t.VertexCount.hash(&mut h);
                t.IndexFormat.0.hash(&mut h);
                t.IndexCount.hash(&mut h);
                transformed(g).hash(&mut h);
            } else if d.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS {
                let a = unsafe { d.Anonymous.AABBs };
                a.AABBCount.hash(&mut h);
            }
        }
    }
    h.finish()
}

fn job_geom_signature(job: &Job) -> u64 {
    geom_signature(job.top, job.count, &job.geometries, |g| job.transforms.iter().any(|t| t.0 == g))
}

fn pre_copy_uav_targets<T: Copy + Eq>(from: T, dest: T, pool: Option<T>) -> ([T; 3], usize) {
    let mut out = [from; 3];
    let mut len = 1;
    if dest != from {
        out[len] = dest;
        len += 1;
    }
    if let Some(p) = pool
        && !out[..len].contains(&p)
    {
        out[len] = p;
        len += 1;
    }
    (out, len)
}

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

impl Pass {
    fn bind(&self, l: &HostList) {
        unsafe {
            l.list.SetComputeRootSignature(&self.root);
            l.list.SetPipelineState(&self.pso);
        }
    }
}

struct RootShape {
    constants: u32,
    srvs: u32,
    uavs: u32,
}

const DECODE_ROOT: RootShape = RootShape { constants: 5, srvs: 1, uavs: 1 };
const POSITIONS_ROOT: RootShape = RootShape { constants: 4, srvs: 1, uavs: 1 };
const INSTANCES_ROOT: RootShape = RootShape { constants: 4, srvs: 3, uavs: 3 };
const TRIANGLES_ROOT: RootShape = RootShape { constants: 16, srvs: 3, uavs: 1 };
const COPY_ROOT: RootShape = RootShape { constants: 4, srvs: 0, uavs: 1 };

fn pass(device: &ID3D12Device, what: &str, source: &str, shape: &RootShape) -> Option<Pass> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if compiled.is_err() {
        let text = errors.map(|e| {
            let b = unsafe { std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize()) };
            String::from_utf8_lossy(b).into_owned()
        });
        tracing::warn!(what, errors = text.unwrap_or_default(), "host ray tracing: a pass of ours does not compile");
        return None;
    }
    let code = code?;
    let mut params = vec![crate::host::root_param_constants(0, shape.constants)];
    params.extend((0..shape.srvs).map(|r| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, r)));
    params.extend((0..shape.uavs).map(|r| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, r)));
    let root = crate::host::root_signature_from_params(device, &params).ok()?;
    let pso = unsafe {
        let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
            ..Default::default()
        })
    };
    match pso {
        Ok(pso) => Some(Pass { root, pso }),
        Err(e) => {
            tracing::warn!(what, error = %e, "host ray tracing: a pass of ours has no pipeline");
            None
        }
    }
}

fn decoded_indices(triangles: u32) -> u64 {
    (u64::from(triangles.div_ceil(2)) * 12).next_multiple_of(256)
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct DecodeKey {
    source: u64,
    bias: u64,
    triangles: u32,
    swap: bool,
    vertex_count: u32,
    ib_bytes: u32,
}

struct DecodePlan {
    offsets: Vec<Vec<u64>>,
    dispatch: Vec<Vec<bool>>,
    bytes: u64,
}

fn job_decode_keys(jobs: &[Job]) -> Vec<Vec<DecodeKey>> {
    jobs.iter()
        .map(|job| {
            job.decodes
                .iter()
                .map(|&(g, (source, bias), triangles, swap, ib_bytes)| {
                    let vertex_count = unsafe { job.geometries[g].Anonymous.Triangles.VertexCount };
                    DecodeKey { source, bias, triangles, swap, vertex_count, ib_bytes }
                })
                .collect()
        })
        .collect()
}

fn plan_decode_offsets(keys: &[Vec<DecodeKey>], share: bool) -> DecodePlan {
    let mut offsets = vec![Vec::new(); keys.len()];
    let mut dispatch = vec![Vec::new(); keys.len()];
    let mut shared: HashMap<DecodeKey, u64> = HashMap::new();
    let mut bytes = 0u64;

    for (job, job_keys) in keys.iter().enumerate() {
        for &key in job_keys {
            let (at, first) = if share {
                if let Some(&at) = shared.get(&key) {
                    (at, false)
                } else {
                    let at = bytes;
                    bytes += decoded_indices(key.triangles);
                    shared.insert(key, at);
                    (at, true)
                }
            } else {
                let at = bytes;
                bytes += decoded_indices(key.triangles);
                (at, true)
            };
            offsets[job].push(at);
            dispatch[job].push(first);
        }
    }

    DecodePlan { offsets, dispatch, bytes }
}

fn share_packed_indices() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_RT_SHARE_PACKED_INDICES");
        if on {
            tracing::info!("host ray tracing: identical packed-index decodes share a dispatch (LEILA_RT_SHARE_PACKED_INDICES)");
        }
        on
    })
}

#[cfg(test)]
mod packed_index_sharing_tests {
    use super::{DecodeKey, decoded_indices, plan_decode_offsets};
    use std::collections::HashSet;

    fn key() -> DecodeKey {
        DecodeKey {
            source: 0x1000,
            bias: 12,
            triangles: 4,
            swap: false,
            vertex_count: 64,
            ib_bytes: 384,
        }
    }

    #[test]
    fn exact_shader_inputs_share_one_output_across_jobs() {
        let k = key();
        let plan = plan_decode_offsets(&[vec![k, k], vec![k]], true);
        let one = decoded_indices(k.triangles);
        assert_eq!(plan.bytes, one);
        assert_eq!(plan.offsets, vec![vec![0, 0], vec![0]]);
        assert_eq!(plan.dispatch, vec![vec![true, false], vec![false]]);
    }

    #[test]
    fn every_shader_input_is_part_of_the_sharing_key() {
        let k = key();
        let decoys = [
            DecodeKey { source: k.source + 16, ..k },
            DecodeKey { bias: k.bias + 4, ..k },
            DecodeKey { triangles: k.triangles + 1, ..k },
            DecodeKey { swap: true, ..k },
            DecodeKey { vertex_count: k.vertex_count + 1, ..k },
            DecodeKey { ib_bytes: k.ib_bytes + 4, ..k },
        ];
        let keys = std::iter::once(k).chain(decoys).collect::<Vec<_>>();
        let plan = plan_decode_offsets(std::slice::from_ref(&keys), true);
        let one = decoded_indices(k.triangles);
        assert_eq!(plan.bytes, one + decoys.iter().map(|d| decoded_indices(d.triangles)).sum::<u64>());
        assert_eq!(plan.offsets[0].iter().copied().collect::<HashSet<_>>().len(), keys.len());
        assert!(plan.dispatch[0].iter().all(|dispatch| *dispatch));
    }

    #[test]
    fn opt_out_keeps_one_dispatch_and_slot_per_geometry() {
        let k = key();
        let plan = plan_decode_offsets(&[vec![k, k], vec![k]], false);
        let one = decoded_indices(k.triangles);
        assert_eq!(plan.bytes, 3 * one);
        assert_eq!(plan.offsets, vec![vec![0, one], vec![2 * one]]);
        assert!(plan.dispatch.iter().flatten().all(|dispatch| *dispatch));
    }
}

const DECODE: &str = r"
cbuffer C : register(b0) { uint triangles; uint swap; uint bias; uint vertex_count; uint ib_bytes; };
ByteAddressBuffer ib : register(t0);
RWByteAddressBuffer outb : register(u0);
uint3 corners(uint tri, uint blocks, uint stream, uint capacity) {
    uint3 v = uint3(0u, 0u, 0u);
    uint id = tri >> 21;
    if (id < blocks) {
        uint2 rec = ib.Load2(bias + 12u + 16u * id);
        uint base = ((rec.x & 0x4000u) << 2) | (rec.y & 0xFFFFu);
        uint3 index = base + (uint3(tri, tri >> 7, tri >> 14) & 0x7Fu);
        if (max(index.x, max(index.y, index.z)) < capacity) {
            uint3 addr = stream + 2u * index;
            uint3 raw = uint3(ib.Load(addr.x & ~3u), ib.Load(addr.y & ~3u), ib.Load(addr.z & ~3u));
            uint3 values = (raw >> ((addr & 2u) * 8u)) & 0xFFFFu;
            v = max(values.x, max(values.y, values.z)) < vertex_count ? values : v;
        }
    }
    return swap != 0u ? v.zyx : v;
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint p = id.x;
    uint t = 2u * p;
    if (t >= triangles) return;
    uint2 header = ib.Load2(bias);
    uint blocks = header.x & 0x1FFFFu;
    uint words = header.y;
    uint first = 12u + 16u * blocks;
    if (vertex_count == 0u || first > ib_bytes || words > ((ib_bytes - first) >> 2) || t >= words) {
        outb.Store3(12u * p, uint3(0u, 0u, 0u));
        return;
    }
    uint at = first + 4u * words;
    uint capacity = ((ib_bytes - at) >> 2) * 2u;
    uint addr = bias + first + 4u * t;
    uint3 a = corners(ib.Load(addr), blocks, bias + at, capacity);
    uint3 b = uint3(0u, 0u, 0u);
    if (t + 1u < min(triangles, words)) {
        b = corners(ib.Load(addr + 4u), blocks, bias + at, capacity);
    }
    outb.Store3(12u * p, uint3(a.x | (a.y << 16), a.z | (b.x << 16), b.y | (b.z << 16)));
}
";

const HEADER: u64 = 32;

#[cfg(feature = "diagnostics")]
fn quantised(header: &[u32; 8], d0: u32, d1: u32) -> [f64; 3] {
    let q = [d0 >> 8, ((d1 & 0xFFFF) << 8) | (d0 & 0xFF), d1 >> 16];
    let p: [f32; 3] = std::array::from_fn(|i| q[i] as f32 * f32::from_bits(header[4 + i]) + f32::from_bits(header[i]));
    let p = p.map(f64::from);
    match header[3] {
        0 => [p[2], p[1], p[0]],
        1 => [p[1], p[2], p[0]],
        _ => p,
    }
}

const POSITIONS: &str = r"
cbuffer C : register(b0) { uint vertices; uint stride; uint bias; uint unused; };
ByteAddressBuffer vb : register(t0);
RWByteAddressBuffer outb : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint v = id.x;
    if (v >= vertices) return;
    uint4 head = vb.Load4(bias);
    float3 offset = asfloat(head.xyz);
    float3 scale = asfloat(vb.Load3(bias + 16u));
    uint2 d = vb.Load2(bias + 32u + stride * v);
    float3 q = float3(float(d.x >> 8), float(((d.y & 0xFFFFu) << 8) | (d.x & 0xFFu)), float(d.y >> 16));
    float3 p = q * scale + offset;
    float3 o = head.w == 0u ? p.zyx : (head.w == 1u ? p.yzx : p);
    uint3 u = asuint(o);
    uint3 m = u & 0x7FFFFFFFu;
    if (m.x > 0x501502F9u || m.y > 0x501502F9u || m.z > 0x501502F9u) {
        u = uint3(0x7FC00000u, 0x7FC00000u, 0x7FC00000u);
    }
    outb.Store3(12u * v, u);
}
";

const INSTANCES: &str = r"
cbuffer C : register(b0) { uint count; uint entries; uint bias; uint unused; };
ByteAddressBuffer src : register(t0);
ByteAddressBuffer table : register(t1);
RWByteAddressBuffer outb : register(u0);
RWByteAddressBuffer misses : register(u1);
ByteAddressBuffer copies : register(t2);
RWByteAddressBuffer arrayb : register(u2);
bool before(uint2 a, uint2 b) { return a.y == b.y ? a.x < b.x : a.y < b.y; }
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = id.x;
    if (i >= count) return;
    uint at = bias + 64u * i;
    uint4 d3 = src.Load4(at + 48u);
    d3.y &= 0x0FFFFFFFu;
    uint2 blas = d3.zw;
    uint copy = 4294967295u;
    if (blas.x != 0u || blas.y != 0u) {
        uint lo = 0u;
        uint hi = entries;
        while (lo < hi) {
            uint mid = (lo + hi) / 2u;
            bool less = before(table.Load2(16u * mid), blas);
            lo = less ? mid + 1u : lo;
            hi = less ? hi : mid;
        }
        bool found = false;
        if (lo < entries) {
            uint4 candidate = table.Load4(16u * lo);
            found = all(candidate.xy == blas);
            d3.zw = candidate.zw;
        }
        if (found) {
            copy = copies.Load(4u * lo);
        } else {
            d3.x &= 0x00FFFFFFu;
            d3.zw = uint2(0u, 0u);
            uint was;
            misses.InterlockedAdd(0, 1u, was);
        }
    }
    uint4 d0 = src.Load4(at);
    uint4 d1 = src.Load4(at + 16u);
    uint4 d2 = src.Load4(at + 32u);
    outb.Store4(64u * i, d0);
    outb.Store4(64u * i + 16u, d1);
    outb.Store4(64u * i + 32u, d2);
    outb.Store4(64u * i + 48u, d3);
    arrayb.Store(4u * i, copy);
}
";

const TRIANGLES: &str = r"
cbuffer C : register(b0) {
    uint triangles; uint first; uint geometry; uint geometries;
    uint format; uint stride; uint vertices; uint vbias;
    uint index_size; uint ibias; uint transform; uint tbias;
    uint threads; uint unused0; uint unused1; uint unused2;
};
ByteAddressBuffer vb : register(t0);
ByteAddressBuffer ib : register(t1);
ByteAddressBuffer tf : register(t2);
RWByteAddressBuffer outb : register(u0);
uint byte_at(uint a) { return (vb.Load(a & ~3u) >> ((a & 3u) * 8u)) & 0xFFu; }
uint half_at(uint a) { return (vb.Load(a & ~3u) >> ((a & 2u) * 8u)) & 0xFFFFu; }
float unorm16(uint h) { return float(h) / 65535.0; }
float snorm16(uint h) { return max(float(asint(h << 16u) >> 16) / 32767.0, -1.0); }
float unorm8(uint b) { return float(b) / 255.0; }
float snorm8(uint b) { return max(float(asint(b << 24u) >> 24) / 127.0, -1.0); }
float3 vertex(uint v) {
    uint a = vbias + stride * min(v, vertices - 1u);
    if (format == 6u) return asfloat(vb.Load3(a));
    if (format == 10u) return f16tof32(uint3(half_at(a), half_at(a + 2u), half_at(a + 4u)));
    if (format == 34u) return float3(f16tof32(uint2(half_at(a), half_at(a + 2u))), 0.0);
    if (format == 13u) return float3(snorm16(half_at(a)), snorm16(half_at(a + 2u)), snorm16(half_at(a + 4u)));
    if (format == 37u) return float3(snorm16(half_at(a)), snorm16(half_at(a + 2u)), 0.0);
    if (format == 11u) return float3(unorm16(half_at(a)), unorm16(half_at(a + 2u)), unorm16(half_at(a + 4u)));
    if (format == 35u) return float3(unorm16(half_at(a)), unorm16(half_at(a + 2u)), 0.0);
    if (format == 24u) {
        uint w = vb.Load(a);
        return float3(float(w & 0x3FFu), float((w >> 10) & 0x3FFu), float((w >> 20) & 0x3FFu)) / 1023.0;
    }
    if (format == 28u) return float3(unorm8(byte_at(a)), unorm8(byte_at(a + 1u)), unorm8(byte_at(a + 2u)));
    if (format == 31u) return float3(snorm8(byte_at(a)), snorm8(byte_at(a + 1u)), snorm8(byte_at(a + 2u)));
    if (format == 49u) return float3(unorm8(byte_at(a)), unorm8(byte_at(a + 1u)), 0.0);
    if (format == 51u) return float3(snorm8(byte_at(a)), snorm8(byte_at(a + 1u)), 0.0);
    return float3(0.0, 0.0, 0.0);
}
uint index_of(uint k) {
    if (index_size == 0u) return k;
    if (index_size == 2u) {
        uint a = ibias + 2u * k;
        return (ib.Load(a & ~3u) >> ((a & 2u) * 8u)) & 0xFFFFu;
    }
    return ib.Load(ibias + 4u * k);
}
float3 placed(float3 p, float4 r0, float4 r1, float4 r2) {
    if (transform == 0u) return p;
    return float3(dot(r0.xyz, p) + r0.w, dot(r1.xyz, p) + r1.w, dot(r2.xyz, p) + r2.w);
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x == 0u) {
        if (geometry == 0u) outb.Store(0u, geometries);
        outb.Store(4u + 4u * geometry, first);
        if (geometry + 1u == geometries) outb.Store(8u + 4u * geometry, first + triangles);
    }
    float4 r0 = float4(0.0, 0.0, 0.0, 0.0);
    float4 r1 = float4(0.0, 0.0, 0.0, 0.0);
    float4 r2 = float4(0.0, 0.0, 0.0, 0.0);
    if (transform != 0u && id.x < triangles) {
        r0 = asfloat(tf.Load4(tbias));
        r1 = asfloat(tf.Load4(tbias + 16u));
        r2 = asfloat(tf.Load4(tbias + 32u));
    }
    uint area = 4u * (geometries + 2u);
    for (uint t = id.x; t < triangles; t += threads) {
        float3 p0 = placed(vertex(index_of(3u * t)), r0, r1, r2);
        float3 p1 = placed(vertex(index_of(3u * t + 1u)), r0, r1, r2);
        float3 p2 = placed(vertex(index_of(3u * t + 2u)), r0, r1, r2);
        uint at = area + 36u * (first + t);
        outb.Store3(at, asuint(p0));
        outb.Store3(at + 12u, asuint(p1));
        outb.Store3(at + 24u, asuint(p2));
    }
}
";

const TRIANGLES_HYBRID: &str = r"
cbuffer C : register(b0) {
    uint triangles; uint first; uint geometry; uint geometries;
    uint format; uint stride; uint vertices; uint vbias;
    uint index_size; uint ibias; uint transform; uint tbias;
    uint threads; uint unused0; uint unused1; uint unused2;
};
ByteAddressBuffer vb : register(t0);
ByteAddressBuffer ib : register(t1);
ByteAddressBuffer tf : register(t2);
RWByteAddressBuffer outb : register(u0);
uint byte_at(uint a) { return (vb.Load(a & ~3u) >> ((a & 3u) * 8u)) & 0xFFu; }
uint half_at(uint a) { return (vb.Load(a & ~3u) >> ((a & 2u) * 8u)) & 0xFFFFu; }
float unorm16(uint h) { return float(h) / 65535.0; }
float snorm16(uint h) { return max(float(asint(h << 16u) >> 16) / 32767.0, -1.0); }
float unorm8(uint b) { return float(b) / 255.0; }
float snorm8(uint b) { return max(float(asint(b << 24u) >> 24) / 127.0, -1.0); }
uint3 unpack_u16x3(uint2 w, uint a) {
    uint3 lo = uint3(w.x, w.x >> 16u, w.y);
    uint3 hi = uint3(w.x >> 16u, w.y, w.y >> 16u);
    return ((a & 2u) == 0u ? lo : hi) & 0xFFFFu;
}
float3 vertex(uint v) {
    uint a = vbias + stride * min(v, vertices - 1u);
    if (format == 6u) return asfloat(vb.Load3(a));
    else if (format == 10u || format == 13u || format == 11u) {
        uint2 w = uint2(vb.Load(a & ~3u), vb.Load((a + 4u) & ~3u));
        uint3 h = unpack_u16x3(w, a);
        if (format == 10u) return f16tof32(h);
        else if (format == 13u) return float3(snorm16(h.x), snorm16(h.y), snorm16(h.z));
        else return float3(unorm16(h.x), unorm16(h.y), unorm16(h.z));
    } else if (format == 34u || format == 37u || format == 35u) {
        uint2 h = uint2(half_at(a), half_at(a + 2u));
        if (format == 34u) return float3(f16tof32(h), 0.0);
        else if (format == 37u) return float3(snorm16(h.x), snorm16(h.y), 0.0);
        else return float3(unorm16(h.x), unorm16(h.y), 0.0);
    } else if (format == 24u) {
        uint w = vb.Load(a);
        return float3(float(w & 0x3FFu), float((w >> 10) & 0x3FFu), float((w >> 20) & 0x3FFu)) / 1023.0;
    } else if (format == 28u || format == 31u) {
        uint3 b = uint3(byte_at(a), byte_at(a + 1u), byte_at(a + 2u));
        if (format == 28u) return float3(unorm8(b.x), unorm8(b.y), unorm8(b.z));
        else return float3(snorm8(b.x), snorm8(b.y), snorm8(b.z));
    } else if (format == 49u || format == 51u) {
        uint2 b = uint2(byte_at(a), byte_at(a + 1u));
        if (format == 49u) return float3(unorm8(b.x), unorm8(b.y), 0.0);
        else return float3(snorm8(b.x), snorm8(b.y), 0.0);
    } else return float3(0.0, 0.0, 0.0);
}
uint index_of(uint k) {
    if (index_size == 0u) return k;
    if (index_size == 2u) {
        uint a = ibias + 2u * k;
        return (ib.Load(a & ~3u) >> ((a & 2u) * 8u)) & 0xFFFFu;
    }
    return ib.Load(ibias + 4u * k);
}
uint3 indices_of(uint t) {
    uint k = 3u * t;
    if (index_size == 0u) return uint3(k, k + 1u, k + 2u);
    else if (index_size == 2u) {
        uint a = ibias + 2u * k;
        return unpack_u16x3(ib.Load2(a & ~3u), a);
    }
    else return ib.Load3(ibias + 4u * k);
}
float3 placed(float3 p, float4 r0, float4 r1, float4 r2) {
    if (transform == 0u) return p;
    return float3(dot(r0.xyz, p) + r0.w, dot(r1.xyz, p) + r1.w, dot(r2.xyz, p) + r2.w);
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x == 0u) {
        if (geometry == 0u) outb.Store(0u, geometries);
        outb.Store(4u + 4u * geometry, first);
        if (geometry + 1u == geometries) outb.Store(8u + 4u * geometry, first + triangles);
    }
    if (id.x >= triangles) return;
    float4 r0 = float4(0.0, 0.0, 0.0, 0.0);
    float4 r1 = float4(0.0, 0.0, 0.0, 0.0);
    float4 r2 = float4(0.0, 0.0, 0.0, 0.0);
    if (transform != 0u) {
        r0 = asfloat(tf.Load4(tbias));
        r1 = asfloat(tf.Load4(tbias + 16u));
        r2 = asfloat(tf.Load4(tbias + 32u));
    }
    uint area = 4u * (geometries + 2u);
    for (uint t = id.x; t < triangles; t += threads) {
        float3 p0, p1, p2;
        if (transform != 0u) {
            p0 = placed(vertex(index_of(3u * t)), r0, r1, r2);
            p1 = placed(vertex(index_of(3u * t + 1u)), r0, r1, r2);
            p2 = placed(vertex(index_of(3u * t + 2u)), r0, r1, r2);
        } else {
            uint3 idx = indices_of(t);
            p0 = vertex(idx.x);
            p1 = vertex(idx.y);
            p2 = vertex(idx.z);
        }
        uint at = area + 36u * (first + t);
        outb.Store3(at, asuint(p0));
        outb.Store3(at + 12u, asuint(p1));
        outb.Store3(at + 24u, asuint(p2));
    }
}
";

fn triangles_source() -> &'static str {
    let amd = HOST_AMD.load(std::sync::atomic::Ordering::Relaxed);
    let hybrid = triangles_hybrid(std::env::var("LEILA_RT_TRIANGLES").ok().as_deref(), amd);
    tracing::info!(hybrid, amd, "host ray tracing: the triangle copy pass (LEILA_RT_TRIANGLES)");
    if hybrid { TRIANGLES_HYBRID } else { TRIANGLES }
}

static HOST_AMD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn note_vendor(vendor_id: u32) {
    HOST_AMD.store(vendor_id == 0x1002, std::sync::atomic::Ordering::Relaxed);
}

static HOST_RDNA4: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn note_device_id(vendor_id: u32, device_id: u32) {
    HOST_RDNA4.store(rdna4_card(vendor_id, device_id), std::sync::atomic::Ordering::Relaxed);
}

fn rdna4_card(vendor_id: u32, device_id: u32) -> bool {
    vendor_id == 0x1002 && (matches!(device_id, 0x7550..=0x755f) || matches!(device_id, 0x7590..=0x759f))
}

#[cfg(test)]
mod fast_trace_tests {
    use super::rdna4_card;

    #[test]
    fn rdna4_card_matches_rx9000_ids_only() {
        assert!(rdna4_card(0x1002, 0x7550) && rdna4_card(0x1002, 0x7590));
        assert!(!rdna4_card(0x1002, 0x747e));
        assert!(!rdna4_card(0x10de, 0x7550));
    }
}

#[cfg(test)]
mod drop_unbuilt_tests {
    use super::{drop_unbuilt_default, drop_unbuilt_for};

    #[test]
    fn drop_unbuilt_defaults_follow_amd_and_the_nvidia_bundle_with_explicit_override() {
        assert!(!drop_unbuilt_default(false, true, false));
        assert!(drop_unbuilt_default(true, true, false));
        assert!(drop_unbuilt_default(false, true, true));
        assert!(drop_unbuilt_default(true, true, true));
        assert!(drop_unbuilt_default(false, false, false));
        assert!(!drop_unbuilt_for(false, true, true, Some("0")));
        assert!(drop_unbuilt_for(false, true, false, Some("1")));
        assert!(drop_unbuilt_for(false, true, true, None));
        assert!(!drop_unbuilt_for(false, true, false, None));
    }
}

fn triangles_hybrid(env: Option<&str>, amd: bool) -> bool {
    match env.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("hybrid") => true,
        Some("p5" | "0" | "off") => false,
        _ => amd,
    }
}

#[cfg(test)]
mod triangles_default_tests {
    use super::triangles_hybrid;

    #[test]
    fn the_hybrid_is_amds_default_and_the_switch_wins() {
        assert!(triangles_hybrid(None, true));
        assert!(!triangles_hybrid(None, false));
        assert!(triangles_hybrid(Some(" Hybrid "), false));
        assert!(!triangles_hybrid(Some("p5"), true));
        assert!(!triangles_hybrid(Some("0"), true));
        assert!(triangles_hybrid(Some("other"), true));
    }
}

#[cfg(test)]
mod rt_switch_default_tests {
    use super::{drop_unbuilt_for, live_slab_for};

    #[test]
    fn drop_unbuilt_defaults_to_amd_hosts_only_and_the_switch_wins() {
        assert!(drop_unbuilt_for(true, true, false, None));
        assert!(!drop_unbuilt_for(false, true, false, None));
        assert!(drop_unbuilt_for(false, true, true, None), "LEILA_NVIDIA_AMD_PATHS bundle");
        assert!(!drop_unbuilt_for(false, true, false, Some("other")));
        assert!(drop_unbuilt_for(true, true, false, Some("other")));
        assert!(drop_unbuilt_for(false, false, false, None));
        assert!(drop_unbuilt_for(true, false, false, None));
        for on in ["1", "on", "ON", " true "] {
            assert!(drop_unbuilt_for(false, true, false, Some(on)), "{on:?}");
            assert!(drop_unbuilt_for(true, true, false, Some(on)), "{on:?}");
            assert!(drop_unbuilt_for(false, false, false, Some(on)), "{on:?}");
        }
        for off in ["0", "off", " Off ", "false", "FALSE"] {
            assert!(!drop_unbuilt_for(true, true, false, Some(off)), "{off:?}");
            assert!(!drop_unbuilt_for(false, true, true, Some(off)), "{off:?}");
            assert!(!drop_unbuilt_for(false, false, false, Some(off)), "{off:?}");
        }
    }

    #[test]
    fn live_slab_is_on_unless_switched_off() {
        for on in [None, Some(""), Some("1"), Some("on"), Some("true"), Some("other")] {
            assert!(live_slab_for(on), "{on:?}");
        }
        for off in ["0", "off", "false", "no", " OFF ", "False", "NO"] {
            assert!(!live_slab_for(Some(off)), "{off:?}");
        }
    }
}

const COPY: &str = r"
cbuffer C : register(b0) { uint source; uint dest; uint quads; uint threads; };
RWStructuredBuffer<uint> pool : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint s = source >> 2;
    uint d = dest >> 2;
    for (uint q = id.x; q < quads; q += threads) {
        uint off = 4u * q;
        pool[d + off]      = pool[s + off];
        pool[d + off + 1u] = pool[s + off + 1u];
        pool[d + off + 2u] = pool[s + off + 2u];
        pool[d + off + 3u] = pool[s + off + 3u];
    }
}
";

#[cfg(feature = "diagnostics")]
#[derive(Clone)]
struct Geometry {
    vertex_format: u32,
    stride: u64,
    vertices: u32,
    index_format: u32,
    indices: u32,
    transform: bool,
    packed: bool,
    quantised: bool,
    opaque: bool,
    source: Source,
}

#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Source {
    vertices_at: u64,
    indices_at: u64,
    transform_at: u64,
    stride: u64,
    vertex_format: u32,
    index_format: u32,
    swap: bool,
    vertices: u32,
    indices: u32,
}

#[cfg(feature = "diagnostics")]
struct Made {
    how: String,
    geometries: Vec<Geometry>,
}

#[cfg(feature = "diagnostics")]
static MADE: Mutex<Option<HashMap<u64, Made>>> = Mutex::new(None);
#[cfg(feature = "diagnostics")]
static ENDED: Mutex<Option<HashMap<u64, ()>>> = Mutex::new(None);
#[cfg(feature = "diagnostics")]
static TOPS: Mutex<Option<HashMap<u64, std::collections::VecDeque<Arc<Vec<[u32; 16]>>>>>> = Mutex::new(None);
#[cfg(feature = "diagnostics")]
const KEPT_BUILDS: usize = 192;
#[cfg(feature = "diagnostics")]
static BOUND_TOPS: Mutex<Option<HashMap<(usize, u32), u64>>> = Mutex::new(None);

#[cfg(feature = "diagnostics")]
const L_STRUCTURES: usize = 0;
#[cfg(feature = "diagnostics")]
const L_LEAVES: usize = 1;
#[cfg(feature = "diagnostics")]
const L_OPAQUE: usize = 2;
#[cfg(feature = "diagnostics")]
const L_LEAF_ONLY: usize = 3;
#[cfg(feature = "diagnostics")]
const L_GEOMETRY_ONLY: usize = 4;
#[cfg(feature = "diagnostics")]
const L_NO_GEOMETRY: usize = 5;
#[cfg(feature = "diagnostics")]
const L_UNREADABLE: usize = 6;
#[cfg(feature = "diagnostics")]
const L_TAKEN: usize = 7;
#[cfg(feature = "diagnostics")]
static LEAVES: [[AtomicU64; 8]; 2] = [const { [const { AtomicU64::new(0) }; 8] }; 2];
#[cfg(feature = "diagnostics")]
static MISMATCHED: Mutex<(Vec<String>, usize)> = Mutex::new((Vec::new(), 0));
#[cfg(feature = "diagnostics")]
const MISMATCHED_KEPT: usize = 8;
#[cfg(feature = "diagnostics")]
const MOST_LEAVES: u32 = 1 << 22;

#[cfg(feature = "diagnostics")]
fn leaf_flags(job: &Job, desc: u64, cpu: u64, i: u64) {
    let add = |k: usize, v: u64| {
        for c in &LEAVES {
            c[k].fetch_add(v, Ordering::Relaxed);
        }
    };
    let taken = |at: u64, len: usize| crate::regions::touches_taken(at as usize, len);
    let geometry_opaque: Vec<bool> = job.geometries.iter().map(|g| g.Flags.0 & 1 != 0).collect();
    let source = peek::<u64>(desc + 0x20).unwrap_or(0);
    let header = if cpu != 0 { peek::<u64>(cpu + 8 * i).unwrap_or(0) } else { source };
    if header != 0 && taken(header, 0x38) {
        add(L_TAKEN, 1);
        return;
    }
    let Some(h) = peek::<[u32; 14]>(header) else {
        add(L_UNREADABLE, 1);
        return;
    };
    let (leaves, base) = (h[3], h[13]);
    if source == 0 || leaves > MOST_LEAVES {
        add(L_UNREADABLE, 1);
        return;
    }
    let mut bytes = Vec::new();
    let (mut opaque, mut leaf_only, mut geometry_only, mut none) = (0u64, 0u64, 0u64, 0u64);
    for g in 0..leaves.div_ceil(2048) {
        let n = (leaves - g * 2048).min(2048) as usize;
        let at = source + u64::from(base) + u64::from(g) * 0x20000;
        if taken(at, 4 * n) {
            add(L_TAKEN, 1);
            return;
        }
        bytes.resize(4 * n, 0);
        if !crate::host::read_title(at as *const u8, &mut bytes) {
            add(L_UNREADABLE, 1);
            return;
        }
        for l in 0..n {
            let geometry = u32::from_le_bytes([bytes[3 * l], bytes[3 * l + 1], bytes[3 * l + 2], 0]);
            let leaf = bytes[3 * n + l] & 1 != 0;
            opaque += u64::from(leaf);
            match geometry_opaque.get(geometry as usize) {
                None => none += 1,
                Some(&g) if g != leaf => {
                    if leaf {
                        leaf_only += 1;
                    } else {
                        geometry_only += 1;
                    }
                }
                Some(_) => {}
            }
        }
    }
    add(L_STRUCTURES, 1);
    add(L_LEAVES, u64::from(leaves));
    add(L_OPAQUE, opaque);
    add(L_LEAF_ONLY, leaf_only);
    add(L_GEOMETRY_ONLY, geometry_only);
    add(L_NO_GEOMETRY, none);
    if leaf_only + geometry_only > 0 {
        let mut m = MISMATCHED.lock().unwrap_or_else(|e| e.into_inner());
        if m.0.len() < MISMATCHED_KEPT {
            m.0.push(format!(
                "    structure {:#x}: {} geometries ({} opaque), {leaves} leaves ({opaque} opaque), {} differ from their \
                 geometry's flag: {leaf_only} leaf opaque and geometry not, {geometry_only} geometry opaque and leaf \
                 not; {none} name no geometry",
                job.dest,
                geometry_opaque.len(),
                geometry_opaque.iter().filter(|&&o| o).count(),
                leaf_only + geometry_only,
            ));
        }
    }
}

#[cfg(feature = "diagnostics")]
fn with<K, V, R>(m: &Mutex<Option<HashMap<K, V>>>, f: impl FnOnce(&mut HashMap<K, V>) -> R) -> R {
    f(m.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new))
}

#[cfg(feature = "diagnostics")]
fn samples(counts: *mut u32, program: usize, hash: u64, n: usize, k: usize, label: &str) -> Vec<String> {
    use leila_shader::emit::sites::{SAMPLE_DWORDS, SAMPLE_SITES, SAMPLES_AT, SAMPLES_KEPT, SITE_SAMPLES};
    if n as u32 >= SAMPLE_SITES {
        return Vec::new();
    }
    let area = (SAMPLES_AT + n as u32 * SITE_SAMPLES) as usize;
    let dword = |i: usize| unsafe { counts.add(i).read_volatile() };
    let f = |w: u32| f32::from_bits(w);
    let bound = with(&BOUND_TOPS, |m| m.get(&(program, k as u32)).copied());
    let mut lines = Vec::new();
    let mut named: Vec<(Found, u32)> = Vec::new();
    let first = area + 1;
    let seen = dword(area);
    let records = seen.min(SAMPLES_KEPT) as usize;
    if seen > 0 {
        lines.push(format!("    {hash:016x} {label}, committed hit: {seen} lanes, the first {records}:"));
    }
    for r in 0..records {
        let w: Vec<u32> = (0..SAMPLE_DWORDS as usize).map(|i| dword(first + r * SAMPLE_DWORDS as usize + i)).collect();
        lines.push(format!(
            "      origin ({}, {}, {}) direction ({}, {}, {}) t min {} t max {}; query: t {} instance index {} ID {} \
             geometry {} primitive {} {} face",
            f(w[0]),
            f(w[1]),
            f(w[2]),
            f(w[3]),
            f(w[4]),
            f(w[5]),
            f(w[6]),
            f(w[7]),
            f(w[8]),
            w[9],
            w[10],
            w[11],
            w[12],
            if w[13] != 0 { "front" } else { "back" }
        ));
        let (index, id, geometry) = (w[9], w[10], w[11]);
        let Some(found) = find(bound, index, id) else {
            lines.push(format!("        instance index {index} ID {id}: no kept build of a top level has that ID at that index"));
            continue;
        };
        lines.push(format!("        instance index {index} ID {id}: {}; {}", found.at(), check(&found, &w)));
        if !named.iter().any(|(n, g)| n.top == found.top && n.back == found.back && n.index == index && *g == geometry) {
            named.push((found, geometry));
        }
    }
    unsafe { counts.add(area).write_volatile(0) };
    if named.is_empty() {
        return lines;
    }
    lines.push(match bound {
        Some(top) => format!("      top level last bound to this view: {top:#x}"),
        None => "      (no top level bound to this site's view is known)".to_owned(),
    });
    for (found, geometry) in named {
        let d = found.d;
        let bottom = u64::from(d[14]) | u64::from(d[15]) << 32;
        let rows: Vec<String> = (0..3)
            .map(|r| format!("({}, {}, {}, {})", f(d[4 * r]), f(d[4 * r + 1]), f(d[4 * r + 2]), f(d[4 * r + 3])))
            .collect();
        lines.push(format!(
            "      instance {} ({}): transform {}; ID {} mask {:#x} contribution {} flags {:#x}; bottom level {bottom:#x}",
            found.index,
            found.at(),
            rows.join(" "),
            d[12] & 0xFF_FFFF,
            d[12] >> 24,
            d[13] & 0xFF_FFFF,
            d[13] >> 24,
        ));
        let Some(m) = with(&MADE, |m| m.get(&bottom).map(|m| (m.how.clone(), m.geometries.clone()))) else {
            lines.push("        bottom level: no host structure is known at that address".to_owned());
            continue;
        };
        let m = Made { how: m.0, geometries: m.1 };
        let g = match m.geometries.get(geometry as usize) {
            Some(g) => format!(
                "geometry {geometry}: vertex format {}{} stride {} vertices {}, index format {}{} indices {}, {}, {}; in \
                 title memory: vertices at {:#x}, indices at {:#x} (format {}{}), transform {}",
                g.vertex_format,
                if g.quantised { " (decoded from the quantised format 16)" } else { "" },
                g.stride,
                g.vertices,
                g.index_format,
                if g.packed { " (decoded from the packed format)" } else { "" },
                g.indices,
                if g.transform { "a Transform3x4" } else { "no transform" },
                if g.opaque { "opaque" } else { "not opaque" },
                g.source.vertices_at,
                g.source.indices_at,
                g.source.index_format,
                if g.source.swap { ", corners 0 and 2 swapped" } else { "" },
                if g.source.transform_at != 0 { format!("at {:#x}", g.source.transform_at) } else { "none".to_owned() },
            ),
            None => format!("geometry {geometry}: not among them"),
        };
        lines.push(format!("        bottom level: {}, {} geometries; {g}", m.how, m.geometries.len()));
    }
    lines
}

#[cfg(feature = "diagnostics")]
struct Found {
    top: u64,
    back: usize,
    with_id: usize,
    alike: bool,
    kept: usize,
    index: u32,
    bound: bool,
    d: [u32; 16],
}

#[cfg(feature = "diagnostics")]
impl Found {
    fn at(&self) -> String {
        format!(
            "{} of top level {:#x}{} ({} of its {} kept builds have that ID there{})",
            if self.back == 0 { "the last build".to_owned() } else { format!("{} builds before the last", self.back) },
            self.top,
            if self.bound { "" } else { ", not the one last bound to this view" },
            self.with_id,
            self.kept,
            if self.with_id < 2 {
                ""
            } else if self.alike {
                ", all with the same description"
            } else {
                ", not all with the same description"
            },
        )
    }
}

#[cfg(feature = "diagnostics")]
fn find(bound: Option<u64>, index: u32, id: u32) -> Option<Found> {
    with(&TOPS, |m| {
        let mut others: Vec<u64> = m.keys().copied().filter(|&t| Some(t) != bound).collect();
        others.sort_unstable();
        bound.into_iter().chain(others).find_map(|top| {
            let builds = m.get(&top)?;
            let at = |b: &Arc<Vec<[u32; 16]>>| b.get(index as usize).filter(|d| d[12] & 0xFF_FFFF == id).copied();
            let (back, d) = builds.iter().enumerate().find_map(|(i, b)| at(b).map(|d| (i, d)))?;
            Some(Found {
                top,
                back,
                with_id: builds.iter().filter(|b| at(*b).is_some()).count(),
                alike: builds.iter().filter_map(at).all(|other| other == d),
                kept: builds.len(),
                index,
                bound: Some(top) == bound,
                d,
            })
        })
    })
}

#[cfg(feature = "diagnostics")]
fn check(found: &Found, w: &[u32]) -> String {
    let f = |i: usize| f64::from(f32::from_bits(w[i]));
    let (geometry, primitive) = (w[11], w[12]);
    let bottom = u64::from(found.d[14]) | u64::from(found.d[15]) << 32;
    let source = with(&MADE, |m| m.get(&bottom).map(|m| m.geometries.get(geometry as usize).map(|g| g.source)));
    let source = match source {
        None => return format!("triangle: no host structure is known at the bottom level's address {bottom:#x}"),
        Some(None) => return format!("triangle: geometry {geometry} is not among the bottom level's"),
        Some(Some(s)) => s,
    };
    let (indices, v) = match triangle(&source, primitive) {
        Ok(t) => t,
        Err(e) => return format!("triangle (geometry {geometry} primitive {primitive}): {e}"),
    };
    let instance: [f64; 12] = std::array::from_fn(|i| f64::from(f32::from_bits(found.d[i])));
    let world = v.map(|p| apply(&instance, p));
    let (o, d, t_min, t_max) = ([f(0), f(1), f(2)], [f(3), f(4), f(5)], f(6), f(7));
    let cpu = match intersect(o, d, world) {
        None => "no intersection".to_owned(),
        Some((t, b1, b2, clockwise)) => {
            let front = clockwise ^ (det3(&instance) < 0.0) ^ (found.d[13] >> 24 & 2 != 0);
            format!(
                "t {t:.6}{} (barycentrics {b1:.4}, {b2:.4}) {} face",
                if t < t_min || t > t_max { ", outside t min..t max" } else { "" },
                if front { "front" } else { "back" }
            )
        }
    };
    let p = |p: [f64; 3]| format!("({:.4}, {:.4}, {:.4})", p[0], p[1], p[2]);
    format!(
        "triangle (geometry {geometry} primitive {primitive}, indices {} {} {}; world-space vertices from title memory \
         as it holds them now) {} {} {}; CPU: {cpu}; query: t {} {} face",
        indices[0],
        indices[1],
        indices[2],
        p(world[0]),
        p(world[1]),
        p(world[2]),
        f32::from_bits(w[8]),
        if w[13] != 0 { "front" } else { "back" },
    )
}

#[cfg(feature = "diagnostics")]
fn peek<T: Copy + Default>(at: u64) -> Option<T> {
    if at == 0 {
        return None;
    }
    let mut v = T::default();
    let bytes = unsafe { std::slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    crate::host::read_title(at as *const u8, bytes).then_some(v)
}

#[cfg(feature = "diagnostics")]
fn triangle(s: &Source, p: u32) -> Result<([u32; 3], [[f64; 3]; 3]), String> {
    let triangles = if s.index_format == 0 { s.vertices / 3 } else { s.indices / 3 };
    if p >= triangles {
        return Err(format!("primitive {p} is past the geometry's {triangles} triangles"));
    }
    let unreadable = |at: u64| format!("indices at {at:#x} not readable");
    let i: [u32; 3] = match s.index_format {
        0 => [3 * p, 3 * p + 1, 3 * p + 2],
        57 => {
            let at = s.indices_at + 6 * u64::from(p);
            peek::<[u16; 3]>(at).ok_or_else(|| unreadable(at))?.map(u32::from)
        }
        42 => {
            let at = s.indices_at + 12 * u64::from(p);
            peek::<[u32; 3]>(at).ok_or_else(|| unreadable(at))?
        }
        53 => packed(s, p)?,
        other => return Err(format!("index format {other} not decoded")),
    };
    if component(s.vertex_format).is_none() {
        return Err(format!("vertex format {} not decoded", s.vertex_format));
    }
    let header = if s.vertex_format == 16 {
        let at = s.vertices_at.saturating_sub(HEADER);
        Some(peek::<[u32; 8]>(at).ok_or_else(|| format!("the format 16 header at {at:#x} not readable"))?)
    } else {
        None
    };
    let mut v = [[0.0; 3]; 3];
    for (c, &x) in i.iter().enumerate() {
        if x >= s.vertices {
            return Err(format!("indices {i:?}: {x} is past the geometry's {} vertices", s.vertices));
        }
        let at = s.vertices_at + s.stride * u64::from(x);
        let mut b = [0u8; 12];
        if at == 0 || !crate::host::read_title(at as *const u8, &mut b[..vertex_bytes(s.vertex_format) as usize]) {
            return Err(format!("indices {i:?}: vertex {x} at {at:#x} not readable"));
        }
        v[c] = match &header {
            Some(h) => {
                let d = |k: usize| u32::from_le_bytes([b[4 * k], b[4 * k + 1], b[4 * k + 2], b[4 * k + 3]]);
                quantised(h, d(0), d(1))
            }
            None => position(s.vertex_format, &b)
                .ok_or_else(|| format!("vertex format {} not decoded", s.vertex_format))?,
        };
    }
    if s.transform_at != 0 {
        let t = peek::<[f32; 12]>(s.transform_at)
            .ok_or_else(|| format!("the Transform3x4 at {:#x} not readable", s.transform_at))?;
        let m = t.map(f64::from);
        v = v.map(|x| apply(&m, x));
    }
    Ok((i, v))
}

#[cfg(feature = "diagnostics")]
fn packed(s: &Source, p: u32) -> Result<[u32; 3], String> {
    let ib = s.indices_at;
    let unreadable = |at: u64| format!("packed indices: {at:#x} not readable");
    let [head, words] = peek::<[u32; 2]>(ib).ok_or_else(|| unreadable(ib))?;
    if p >= words {
        return Err(format!(
            "primitive {p} is past the packed buffer's {words} triangle dwords (decoded as 0 0 0, an inactive triangle)"
        ));
    }
    let first = ib + 12 + 16 * u64::from(head & 0x1_FFFF);
    let tri_at = first + 4 * u64::from(p);
    let tri = peek::<u32>(tri_at).ok_or_else(|| unreadable(tri_at))?;
    let record_at = ib + 12 + 16 * u64::from(tri >> 21);
    let record = peek::<[u32; 2]>(record_at).ok_or_else(|| unreadable(record_at))?;
    let base = u64::from((((record[0] >> 14) & 1) << 16) | (record[1] & 0xFFFF));
    let at = first + 4 * u64::from(words);
    let mut c = [tri & 0x7F, (tri >> 7) & 0x7F, (tri >> 14) & 0x7F];
    if s.swap {
        c.swap(0, 2);
    }
    let mut i = [0u32; 3];
    for (k, corner) in c.into_iter().enumerate() {
        let a = at + 2 * (base + u64::from(corner));
        i[k] = u32::from(peek::<u16>(a).ok_or_else(|| unreadable(a))?);
    }
    Ok(i)
}

#[cfg(feature = "diagnostics")]
fn position(format: u32, b: &[u8; 12]) -> Option<[f64; 3]> {
    let u16at = |i: usize| u16::from_le_bytes([b[2 * i], b[2 * i + 1]]);
    let float = |i: usize| f64::from(f32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]));
    let float16 = |i: usize| half(u16at(i));
    let unorm16 = |i: usize| f64::from(u16at(i)) / 65535.0;
    let snorm16 = |i: usize| (f64::from(u16at(i) as i16) / 32767.0).max(-1.0);
    let unorm8 = |i: usize| f64::from(b[i]) / 255.0;
    let snorm8 = |i: usize| (f64::from(b[i] as i8) / 127.0).max(-1.0);
    let (n, c): (usize, &dyn Fn(usize) -> f64) = match format {
        6 => (3, &float),
        10 => (3, &float16),
        34 => (2, &float16),
        13 => (3, &snorm16),
        37 => (2, &snorm16),
        11 => (3, &unorm16),
        35 => (2, &unorm16),
        28 => (3, &unorm8),
        49 => (2, &unorm8),
        31 => (3, &snorm8),
        51 => (2, &snorm8),
        24 => {
            let w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            return Some([0, 10, 20].map(|s| f64::from((w >> s) & 0x3FF) / 1023.0));
        }
        _ => return None,
    };
    Some(std::array::from_fn(|i| if i < n { c(i) } else { 0.0 }))
}

#[cfg(feature = "diagnostics")]
fn half(h: u16) -> f64 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((h >> 10) & 0x1F);
    let mantissa = f64::from(h & 0x3FF);
    sign * match exponent {
        0 => mantissa * 2f64.powi(-24),
        31 if mantissa == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        e => (1.0 + mantissa / 1024.0) * 2f64.powi(e - 15),
    }
}

#[cfg(feature = "diagnostics")]
fn apply(m: &[f64; 12], p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[4 * r] * p[0] + m[4 * r + 1] * p[1] + m[4 * r + 2] * p[2] + m[4 * r + 3])
}

#[cfg(feature = "diagnostics")]
fn det3(m: &[f64; 12]) -> f64 {
    dot([m[0], m[1], m[2]], cross([m[4], m[5], m[6]], [m[8], m[9], m[10]]))
}

#[cfg(feature = "diagnostics")]
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[cfg(feature = "diagnostics")]
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[cfg(feature = "diagnostics")]
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

#[cfg(feature = "diagnostics")]
fn intersect(o: [f64; 3], d: [f64; 3], v: [[f64; 3]; 3]) -> Option<(f64, f64, f64, bool)> {
    let (e1, e2) = (sub(v[1], v[0]), sub(v[2], v[0]));
    let p = cross(d, e2);
    let det = dot(e1, p);
    if det == 0.0 {
        return None;
    }
    let s = sub(o, v[0]);
    let b1 = dot(s, p) / det;
    let q = cross(s, e1);
    let b2 = dot(d, q) / det;
    if !(0.0..=1.0).contains(&b1) || b2 < 0.0 || b1 + b2 > 1.0 {
        return None;
    }
    Some((dot(e2, q) / det, b1, b2, det > 0.0))
}

#[cfg(feature = "diagnostics")]
fn positions_report(frames: f64, delta: &[u32]) {
    let x: Vec<u64> = POS.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    let per = |i: usize| x[i] as f64 / frames;
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let Some((size, used, most, copies, copy_bytes, triangles, arrays, array_bytes)) = ranges()
        .as_ref()
        .map(|p| (p.size, p.used, p.most, p.copies, p.copy_bytes, p.triangles, p.arrays, p.array_bytes))
    else {
        return;
    };
    let d = |i: u32| delta.get((POSITION_COUNTS_AT + i) as usize).copied().unwrap_or(0);
    let blocks: Vec<String> = ["site 1", "sites 2 and 5", "site 3", "sites 4 and 6"]
        .iter()
        .enumerate()
        .map(|(b, name)| {
            let b = 3 * b as u32;
            format!(
                "{name}: lanes {:.0}, with positions {:.0}, normals of length 0 {:.0}",
                f64::from(d(b)) / frames,
                f64::from(d(b + 1)) / frames,
                f64::from(d(b + 2)) / frames
            )
        })
        .collect();
    tracing::debug!(
        "  host ray tracing, vertex positions: pool {:.0} MB, {:.1} MB in use, at most {:.1} \
         MB; copies alive {copies} ({:.1} MB, {triangles} triangles), instance arrays alive {arrays} ({:.2} MB); per \
         frame: copies written {:.2} (in their own range again {:.2}) with {:.0} triangles, copies of a copy {:.2}, \
         copies refused (no room) {:.2}, instance arrays written {:.2}, arrays refused (no room: no host top level) \
         {:.2}, arrays made anew at another place for a top level that had one {:.2} (must be 0); instances whose bottom level has a copy {:.1}, whose bottom level has a host structure without one \
         {:.1}; read by replacements, lanes per frame: {}; at the facing test {:.0}, passing it {:.0}",
        mb(size),
        mb(used),
        mb(most),
        mb(copy_bytes),
        mb(array_bytes),
        per(X_WRITTEN),
        per(X_IN_PLACE),
        per(X_TRIANGLES),
        per(X_COPIED),
        per(X_REFUSED),
        per(X_ARRAYS),
        per(X_ARRAYS_REFUSED),
        per(X_ARRAYS_MOVED),
        per(X_WITH),
        per(X_WITHOUT),
        blocks.join("; "),
        f64::from(d(12)) / frames,
        f64::from(d(13)) / frames,
    );
}

#[cfg(feature = "diagnostics")]
static LAST: Mutex<Vec<u32>> = Mutex::new(Vec::new());

#[cfg(feature = "diagnostics")]
static FAILURES_SEEN: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let c: Vec<u64> = C.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    let pc: Vec<Vec<u64>> = P.iter().map(|p| p.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect()).collect();
    let declared = std::mem::take(&mut *DECLARED.lock().unwrap_or_else(|e| e.into_inner()));
    let per = |i: usize| c[i] as f64 / frames;
    let tier = TIER.load(Ordering::Relaxed);
    let Some(ready) = made() else {
        tracing::debug!(
            "  host ray tracing: not running (builder hooked {}, tier {}.{}); prebuilds answered by the console \
             library per frame {:.2}",
            crate::bvh::hooked(),
            tier / 10,
            tier % 10,
            per(C_PREBUILD_CONSOLE),
        );
        return;
    };
    let (alive, bytes, tops) = map_read().as_ref().map_or((0, 0, 0), |m| {
        (m.len(), m.values().map(|s| s.size).sum::<u64>(), m.values().filter(|s| s.top).count())
    });
    let refused: Vec<String> = Refusal::ALL
        .iter()
        .enumerate()
        .filter(|(i, _)| c[C_REFUSED + i] > 0)
        .map(|(i, r)| format!("{} {:.2}", r.name(), per(C_REFUSED + i)))
        .collect();
    let now: Vec<u32> = unsafe {
        std::slice::from_raw_parts(ready.counts_data as *const u32, COUNTS_DWORDS as usize).to_vec()
    };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.len() != now.len() {
        *last = vec![0; now.len()];
    }
    let delta: Vec<u32> = now.iter().zip(last.iter()).map(|(n, l)| n.wrapping_sub(*l)).collect();
    *last = now;
    let misses = delta[leila_shader::emit::sites::RT_COUNTS as usize];
    let leaves: Vec<u64> = LEAVES[0].iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    let all: Vec<u64> = LEAVES[1].iter().map(|v| v.load(Ordering::Relaxed)).collect();
    let lp = |k: usize| format!("{:.1} ({})", leaves[k] as f64 / frames, all[k]);
    tracing::debug!(
        "  host ray tracing (tier {}.{}), per frame: builds {:.2}, updates {:.2}, top-level builds \
         {:.2} (the table of the bottom levels made again {:.2} times), rehydrates {:.2}, copies {:.2}, rehydrates in the range of the structure they replace {:.2}, packed index buffers decoded {:.2} (taken from their full build by updates {:.2}), quantised \
         (format 16) geometries decoded {:.2} with {:.0} vertices; updates without a structure (full builds) {:.2}, \
         updates given no compacted size (not compacted again, not asked) {:.2}, \
         copies without a source {:.2}; refused: {}; instances naming no host structure {:.1}; structures alive \
         {alive} ({tops} top levels), {:.1} MB; the layer's scratch (rehydrates) at most {:.1} MB a call; frees {:.2} of a structure, {:.2} \
         of other memory; no buffer {:.2}, not one of our lists {:.2}; rehydrated leaves' opaque bit against \
         their geometry's flag, per frame (since the start): structures read {}, leaves {}, opaque {}, differing \
         {} of which leaf opaque and geometry not {} and geometry opaque and leaf not {}, naming no geometry {}; \
         structures not read: unreadable {}, in a buffer the card owns {}",
        tier / 10,
        tier % 10,
        per(C_BUILDS),
        per(C_UPDATES),
        per(C_TOPS),
        TABLES.swap(0, Ordering::Relaxed) as f64 / frames,
        per(C_REHYDRATES),
        per(C_COPIES),
        per(C_IN_PLACE),
        per(C_DECODED),
        per(C_DECODES_KEPT),
        per(C_POSITIONS),
        per(C_POSITION_VERTICES),
        per(C_UPDATE_WITHOUT),
        per(C_UPDATE_UNSIZED),
        per(C_COPY_WITHOUT),
        if refused.is_empty() { "none".to_owned() } else { refused.join(", ") },
        f64::from(misses) / frames,
        bytes as f64 / (1 << 20) as f64,
        SCRATCH_MOST.load(Ordering::Relaxed) as f64 / (1 << 20) as f64,
        per(C_FREED),
        per(C_FREED_OTHER),
        per(C_NO_MEMORY),
        per(C_NO_LIST),
        lp(L_STRUCTURES),
        lp(L_LEAVES),
        lp(L_OPAQUE),
        format!(
            "{:.1} ({})",
            (leaves[L_LEAF_ONLY] + leaves[L_GEOMETRY_ONLY]) as f64 / frames,
            all[L_LEAF_ONLY] + all[L_GEOMETRY_ONLY]
        ),
        lp(L_LEAF_ONLY),
        lp(L_GEOMETRY_ONLY),
        lp(L_NO_GEOMETRY),
        lp(L_UNREADABLE),
        lp(L_TAKEN),
    );
    {
        let (leases, leased, slabs, slab_bytes, own) = slab_counts();
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, prebuilt structures (rehydrated, ended with their memory): ranges held {leases} ({:.1} MB) \
             in {slabs} buffers of the layer's ({:.1} MB; of them {own} of one structure); per frame: buffers made \
             {:.2}, released {:.2}; structures ended with their memory {:.2} (of them in no such buffer {:.2}); \
             rehydrates at an address where a structure stands {:.2}; instances of top-level builds naming a \
             structure ended with its memory {:.2} (must be 0)",
            mb(leased),
            mb(slab_bytes),
            per(C_SLABS_MADE),
            per(C_SLABS_RELEASED),
            per(C_ENDED_WITH_MEMORY),
            per(C_ENDED_UNLEASED),
            per(C_REHYDRATE_OVER),
            per(C_NAMED_ENDED),
        );
    }
    {
        let t: [u64; 3] = std::array::from_fn(|i| TRANSFORM_CHECK[i].swap(0, Ordering::Relaxed));
        let check = format!(
            "checked at the list's submission: the same as at the call {:.1}, changed since the call {:.1} (must be \
             0), not readable {:.1}",
            t[T_SAME] as f64 / frames,
            t[T_CHANGED] as f64 / frames,
            t[T_UNREADABLE] as f64 / frames
        );
        tracing::debug!(
            "  host ray tracing, geometry transforms per frame: {:.1} put in the lists' upload memory as the title's \
             bytes at its build and rehydrate calls ({:.1} KB); {check}",
            per(C_TRANSFORMS),
            per(C_TRANSFORMS) * 48.0 / 1024.0,
        );
    }
    let [host_slots, empty_slots, retired, run, unready, dispatches, none_shown] = heap_counts();
    tracing::debug!(
        "  host ray tracing: structures in view-heap slots (since the start): slots showing a host top level \
         {host_slots}, the empty one {empty_slots}; made while the host side was not ready {unready}; remakes after \
         a build retired {retired}, run {run}; dispatches of programs that pick structures from the heap \
         {dispatches}, with no slot showing one {none_shown}"
    );
    {
        let mut unbuilt = std::mem::take(&mut *UNBUILT.lock().unwrap_or_else(|e| e.into_inner()));
        unbuilt.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let walks = {
            let text: Vec<String> = unbuilt.iter().map(|u| format!("{} {:.2}", u.0, u.1 as f64 / frames)).collect();
            if text.is_empty() { "none".to_owned() } else { text.join(", ") }
        };
        let mb = |i: usize| c[i] as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, the title's calls per frame: builds {:.2}, rehydrates {:.2}, copies {:.2}; \
             compaction copies {:.2} \
             ({:.2} MB compacted to {:.2} MB over these frames), compaction copies made as clones: source without \
             ALLOW_COMPACTION {:.2}, its compacted size not read back yet {:.2}; updates of a structure whose update \
             before left another compacted size than its build's {:.2} (taken to be 0); copies of another mode {:.2}; the \
             title's asks for a compacted size {:.2}, given (copied into its readback) {:.2}, not given: structure \
             without ALLOW_COMPACTION {:.2}, no post-build buffer {:.2}, destination with no copy the title reads \
             {:.2}, the rest (no host structure built) {:.2}; asks of another type {:.2}; dispatches of programs \
             that walk the console's structures, which nothing builds: {}",
            per(C_CALL_BUILDS),
            per(C_CALL_REHYDRATES),
            per(C_CALL_COPIES),
            per(C_COMPACTED),
            mb(C_COMPACTED_FROM),
            mb(C_COMPACTED_TO),
            per(C_COMPACT_UNFLAGGED),
            per(C_COMPACT_UNREAD),
            per(C_UPDATE_RESIZED),
            per(C_COPY_OTHER_MODE),
            per(C_POST_ASKED),
            per(C_POST_GIVEN),
            per(C_POST_UNFLAGGED),
            per(C_POST_NO_BUFFER),
            per(C_POST_NO_COPY),
            c[C_POST_ASKED]
                .saturating_sub(c[C_POST_GIVEN] + c[C_POST_UNFLAGGED] + c[C_POST_NO_BUFFER] + c[C_POST_NO_COPY])
                as f64
                / frames,
            per(C_POST_OTHER_TYPE),
            walks,
        );
    }
    {
        let zero: Vec<String> = Refusal::ALL
            .iter()
            .enumerate()
            .filter(|(i, _)| c[C_PREBUILD_ZERO + i] > 0)
            .map(|(i, r)| format!("{} {:.2}", r.name(), per(C_PREBUILD_ZERO + i)))
            .collect();
        tracing::debug!(
            "  host ray tracing, the title's prebuilds per frame: answered with the host's sizes, bottom levels \
             {:.2}, top levels {:.2}; answered 0 (the title allocates and builds nothing): {}; by the console \
             library {:.2}; with a stream description {:.2}",
            per(C_PREBUILD_BOTTOM),
            per(C_PREBUILD_TOP),
            if zero.is_empty() { "none".to_owned() } else { zero.join(", ") },
            per(C_PREBUILD_CONSOLE),
            per(C_PREBUILD_STREAM),
        );
    }
    {
        let (arena, arena_bytes, other, other_bytes) = block_counts();
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        let failed = crate::bvh::alloc_failures();
        let failed_delta = failed.map(|n| n.saturating_sub(FAILURES_SEEN.swap(n, Ordering::Relaxed)));
        tracing::debug!(
            "  host ray tracing, the title's structure memory (host buffers named by their card address): blocks \
             alive, the arena's {arena} ({:.1} MB), the others' (top levels, cube, quad) {other} ({:.1} MB); per \
             frame: blocks made {:.2}, released {:.2}, made by the title's function for want of a buffer {:.2}; \
             builds and copies refused: the host's size larger than the range the title gave {:.2} (must be 0), at an \
             address in no range the title handed out {:.2}; frees of an address neither a range of the arena nor \
             a block {:.2}; structure buffers kept aside for meeting streamed memory's range {:.2}, met it when it \
             was reserved {} (must be 0); the title's failed allocations {}; builds refused for their scratch in \
             the title's buffer: none named {:.2}, not memory the card owns {:.2}, smaller than the host's need \
             {:.2}, a host address not on 256 bytes {:.2} (all must be 0)",
            mb(arena_bytes),
            mb(other_bytes),
            per(C_BLOCKS_MADE),
            per(C_BLOCKS_RELEASED),
            per(C_BLOCKS_TITLE),
            per(C_LARGER),
            per(C_UNPLACED),
            per(C_FREED_NEITHER),
            per(C_ASIDE),
            MET_AT_OPEN.load(Ordering::Relaxed),
            match (failed, failed_delta) {
                (Some(n), Some(d)) => format!("{:.2} per frame ({n} since the start)", d as f64 / frames),
                _ => "not known for this build".to_owned(),
            },
            per(C_SCRATCH_NONE),
            per(C_SCRATCH_NOT_OWNED),
            per(C_SCRATCH_SHORT),
            per(C_SCRATCH_UNALIGNED),
        );
    }
    for (class, what) in [(Class::Positions, "the positions' pool"), (Class::Structures, "blocks of the title's structure memory")] {
        let n = crate::sparse::counts(class);
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, {what} as reserved buffers mapped where they are used (tiled resources tier {}): \
             reserved buffers alive {} ({:.1} MB reserved, {:.1} MB with memory, {} chunks mapped); per frame: \
             chunks mapped {:.2}, unmapped {:.2}; since the start: spans refused for want of heap memory {} (must \
             be 0), buffers made whole in place of reserved ones {}",
            n.tier,
            n.buffers,
            mb(n.reserved),
            mb(n.held),
            n.mapped,
            n.maps as f64 / frames,
            n.unmaps as f64 / frames,
            n.refused,
            n.whole,
        );
    }
    positions_report(frames, &delta);
    {
        let mut m = MISMATCHED.lock().unwrap_or_else(|e| e.into_inner());
        let said = m.1;
        if m.0.len() > said {
            tracing::debug!(
                "  host ray tracing, rehydrated structures whose leaves' opaque bit differs from their geometry's \
                 flag (the first {MISMATCHED_KEPT}):\n{}",
                m.0[said..].join("\n")
            );
            m.1 = m.0.len();
        }
    }
    let mut programs = Vec::new();
    let mut examples: Vec<String> = Vec::new();
    for (k, n) in pc.iter().enumerate() {
        let Some(hash) = leila_shader::emit::sites::program_hash(k) else { break };
        let mut sites = Vec::new();
        for s in 0..leila_shader::emit::sites::sites_listed() {
            let Some((h, site, of, entry)) = leila_shader::emit::sites::counter_site(s) else { break };
            if h != hash {
                continue;
            }
            let label = format!("site {} of {of} (E {entry:#x})", site + 1);
            let cell = |i: usize| delta.get(4 * s + i).copied().unwrap_or(0);
            if !leila_shader::emit::sites::has_body(s) {
                continue;
            }
            let view = leila_shader::emit::sites::view_slot(s as u32).unwrap_or(0) as usize;
            let lanes = cell(0);
            if lanes == 0 {
                continue;
            }
            let per = |i: usize| f64::from(cell(i)) / f64::from(lanes);
            sites.push(format!(
                "{label} (candidate body): {lanes} lanes traced, {} candidates ({:.2} per lane), {} commits ({:.2} per lane), committed hits {:.2}%",
                cell(1),
                per(1),
                cell(2),
                per(2),
                100.0 * per(3)
            ));
            examples.extend(samples(ready.counts_data as *mut u32, k, hash, s, view, &label));
        }
        if n.iter().all(|&v| v == 0) && sites.is_empty() {
            continue;
        }
        let per = |i: usize| n[i] as f64 / frames;
        programs.push(format!(
            "{hash:016x}: structure views bound to a host top level {:.2}, to the empty one {:.2}, dispatches \
             dropped before the host side was ready {:.2}, bound with its walks {:.2}; sites with a candidate \
             body (lanes over these frames): {}",
            per(P_BOUND_HOST),
            per(P_BOUND_EMPTY),
            per(P_DROPPED),
            per(P_WALKS_BOUND),
            if sites.is_empty() { "none".to_owned() } else { sites.join("; ") }
        ));
    }
    for (hash, n) in &declared {
        let per = |i: usize| n[i] as f64 / frames;
        programs.push(format!(
            "{hash}: (a replacement with declared structure views) structure views bound to a host top level \
             {:.2}, to the empty one {:.2}, dispatches dropped before the host side was ready {:.2}",
            per(P_BOUND_HOST),
            per(P_BOUND_EMPTY),
            per(P_DROPPED),
        ));
    }
    tracing::debug!(
        "  host ray tracing, query programs per frame: {}",
        if programs.is_empty() { "none".to_owned() } else { programs.join(" | ") }
    );
    if !examples.is_empty() {
        tracing::debug!("  host ray tracing, committed hits' samples (lanes since the last report):\n{}", examples.join("\n"));
    }
}

#[cfg(test)]
mod meshlet_bounds_tests {
    #[test]
    fn decode_positions_and_instances_shaders_compile() {
        use super::{D3DCompile, DECODE, ID3DBlob, INSTANCES, PCSTR, POSITIONS, s};

        for (name, src) in [
            ("DECODE", DECODE),
            ("POSITIONS", POSITIONS),
            ("INSTANCES", INSTANCES),
        ] {
            let mut code: Option<ID3DBlob> = None;
            let mut errors: Option<ID3DBlob> = None;
            let res = unsafe {
                D3DCompile(
                    src.as_ptr().cast(),
                    src.len(),
                    PCSTR::null(),
                    None,
                    None,
                    s!("main"),
                    s!("cs_5_1"),
                    0,
                    0,
                    &mut code,
                    Some(&mut errors),
                )
            };
            assert!(res.is_ok(), "{name} shader failed to compile: {res:?}");
            let blob = code.expect("compiled DXBC blob");
            assert!(unsafe { blob.GetBufferSize() } > 0);
        }
    }

    #[test]
    fn instance_search_keeps_the_first_matching_pair_across_dword_boundaries() {
        let keys = [1u64, 3, 3, u32::MAX as u64, 1 << 32, (1 << 32) + 2, 1 << 63, u64::MAX];
        let table: Vec<_> = keys
            .iter()
            .enumerate()
            .map(|(i, &key)| [key as u32, (key >> 32) as u32, i as u32, !(i as u32)])
            .collect();
        for n in 0..=table.len() {
            for target in keys.into_iter().flat_map(|k| [k.wrapping_sub(1), k, k.wrapping_add(1)]) {
                let (x, y) = (target as u32, (target >> 32) as u32);
                let (mut lo, mut hi) = (0, n);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    let [a, b, _, _] = table[mid];
                    let less = if b == y { a < x } else { b < y };
                    lo = if less { mid + 1 } else { lo };
                    hi = if less { hi } else { mid };
                }
                let actual = table[..n].get(lo).and_then(|&[a, b, c, d]| {
                    (a == x && b == y).then_some((lo, [c, d]))
                });
                let expected = keys[..n]
                    .iter()
                    .position(|&k| k == target)
                    .map(|i| (i, [i as u32, !(i as u32)]));
                assert_eq!(actual, expected);
            }
        }
        assert!(super::INSTANCES.contains("uint4 candidate = table.Load4(16u * lo)"));
    }

    #[test]
    fn packed_index_capacity_matches_the_aligned_dword_guard() {
        for index in 0..=0x1ffffu32 + 0x7f {
            let at = (index * 2) & !3;
            for bytes in [0, 3, at, at + 2, at + 3, at + 4, at + 5, u32::MAX] {
                let fits = bytes >= 4 && at <= bytes - 4;
                assert_eq!(fits, index < (bytes >> 2) * 2);
            }
        }
    }

    #[test]
    fn packed_index_vectors_match_scalar_corners_and_swaps() {
        let word = |a: u32| a.wrapping_mul(0x9e37_79b9) ^ 0xcafe_beef;
        for i in 0..4096u32 {
            let tri = word(i);
            let rec = [word(i + 1), word(i + 2)];
            let stream = 4 * (i % 4) + 32;
            let base = ((rec[0] >> 14 & 1) << 16) | (rec[1] & 0xffff);
            let old = [0, 7, 14].map(|shift| {
                let a = stream + 2 * (base + ((tri >> shift) & 127));
                (word(a & !3) >> ((a & 2) * 8)) & 0xffff
            });
            let base = ((rec[0] & 0x4000) << 2) | (rec[1] & 0xffff);
            let addr = [tri, tri >> 7, tri >> 14].map(|c| stream + 2 * (base + (c & 127)));
            let v = addr.map(|a| (word(a & !3) >> ((a & 2) * 8)) & 0xffff);
            for swap in [false, true] {
                let mut expected = old;
                if swap {
                    expected.swap(0, 2);
                }
                let actual = if swap { [v[2], v[1], v[0]] } else { v };
                for vertices in [1, old[0], old[1] + 1, 65536] {
                    assert_eq!(
                        if expected.iter().any(|&x| x >= vertices) { [0; 3] } else { expected },
                        if v[0].max(v[1]).max(v[2]) < vertices { actual } else { [0; 3] }
                    );
                }
            }
        }
    }

    #[test]
    fn decode_and_positions_enforce_bounds_and_nan_sanitize_on_gpu() {
        use super::{DECODE, DECODE_ROOT, POSITIONS, POSITIONS_ROOT, Pass, pass};
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no host GPU here");
            return;
        };
        let decode = pass(&host.device, "test decode", DECODE, &DECODE_ROOT)
            .expect("DECODE PSO");
        let positions = pass(&host.device, "test positions", POSITIONS, &POSITIONS_ROOT)
            .expect("POSITIONS PSO");

        let queue_desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        };
        let (queue, alloc, list, fence): (
            ID3D12CommandQueue,
            ID3D12CommandAllocator,
            ID3D12GraphicsCommandList,
            ID3D12Fence,
        ) = unsafe {
            let q = host.device.CreateCommandQueue(&queue_desc).unwrap();
            let a = host
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let l: ID3D12GraphicsCommandList = host
                .device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None)
                .unwrap();
            l.Close().unwrap();
            let f = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            (q, a, l, f)
        };

        let make_buf = |heap_type: D3D12_HEAP_TYPE,
                        size: u64,
                        flags: D3D12_RESOURCE_FLAGS,
                        state: D3D12_RESOURCE_STATES|
         -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: size,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            unsafe {
                host.device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out)
                    .unwrap();
            }
            out.unwrap()
        };

        let mut fence_val = 0u64;
        let mut run_pass = |p: &Pass, input: &[u8], constants: &[u32], out_len: usize| -> Vec<u8> {
            let in_size = input.len().max(256) as u64;
            let out_size = out_len.max(256) as u64;
            let upload = make_buf(
                D3D12_HEAP_TYPE_UPLOAD,
                in_size,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            let poison = make_buf(
                D3D12_HEAP_TYPE_UPLOAD,
                out_size,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            let output = make_buf(
                D3D12_HEAP_TYPE_DEFAULT,
                out_size,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let readback = make_buf(
                D3D12_HEAP_TYPE_READBACK,
                out_size,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            unsafe {
                let mut ptr = std::ptr::null_mut();
                upload.Map(0, None, Some(&mut ptr)).unwrap();
                std::ptr::write_bytes(ptr.cast::<u8>(), 0, in_size as usize);
                std::ptr::copy_nonoverlapping(input.as_ptr(), ptr.cast::<u8>(), input.len());
                upload.Unmap(0, None);

                let mut pptr = std::ptr::null_mut();
                poison.Map(0, None, Some(&mut pptr)).unwrap();
                std::ptr::write_bytes(pptr.cast::<u8>(), 0xEE, out_size as usize);
                poison.Unmap(0, None);

                alloc.Reset().unwrap();
                list.Reset(&alloc, Some(&p.pso)).unwrap();
                list.CopyBufferRegion(&output, 0, &poison, 0, out_size);
                list.ResourceBarrier(&[crate::host::transition(
                    &output,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                list.SetComputeRootSignature(&p.root);
                list.SetComputeRoot32BitConstants(
                    0,
                    constants.len() as u32,
                    constants.as_ptr().cast(),
                    0,
                );
                list.SetComputeRootShaderResourceView(1, upload.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(2, output.GetGPUVirtualAddress());
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[crate::host::transition(
                    &output,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(&readback, 0, &output, 0, out_size);
                list.Close().unwrap();

                let cmd: ID3D12CommandList = windows::core::Interface::cast(&list).unwrap();
                queue.ExecuteCommandLists(&[Some(cmd)]);
                fence_val += 1;
                queue.Signal(&fence, fence_val).unwrap();
                while fence.GetCompletedValue() < fence_val {
                    std::thread::yield_now();
                }

                let mut rptr = std::ptr::null_mut();
                readback.Map(0, None, Some(&mut rptr)).unwrap();
                let mut res = vec![0u8; out_len];
                std::ptr::copy_nonoverlapping(rptr.cast::<u8>(), res.as_mut_ptr(), out_len);
                readback.Unmap(0, None);
                res
            }
        };

        let run_decode = |run: &mut dyn FnMut(&Pass, &[u8], &[u32], usize) -> Vec<u8>,
                          ib: &[u8],
                          ib_bytes: u32,
                          bias: u32,
                          triangles: u32,
                          swap: bool,
                          vertex_count: u32|
         -> Vec<u16> {
            let bytes = run(
                &decode,
                ib,
                &[triangles, u32::from(swap), bias, vertex_count, ib_bytes],
                12,
            );
            bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect()
        };

        let pack_tri = |block: u32, c0: u32, c1: u32, c2: u32| -> u32 {
            (block << 21) | (c2 << 14) | (c1 << 7) | c0
        };
        let build_meshlet = |bias: usize,
                             blocks: u32,
                             words: u32,
                             base: u32,
                             tris: &[u32],
                             indices: &[u16]|
         -> (Vec<u8>, u32) {
            let mut buf = vec![0u8; bias];
            buf.extend_from_slice(&blocks.to_le_bytes());
            buf.extend_from_slice(&words.to_le_bytes());
            buf.extend_from_slice(&0u32.to_le_bytes());
            let r0 = ((base >> 16) & 1) << 14;
            let r1 = base & 0xFFFF;
            buf.extend_from_slice(&r0.to_le_bytes());
            buf.extend_from_slice(&r1.to_le_bytes());
            buf.extend_from_slice(&0u64.to_le_bytes());
            for &t in tris {
                buf.extend_from_slice(&t.to_le_bytes());
            }
            for &idx in indices {
                buf.extend_from_slice(&idx.to_le_bytes());
            }
            while buf.len() % 4 != 0 {
                buf.push(0);
            }
            let ib_bytes = (buf.len() - bias) as u32;
            for sentinel in 1u16..=64 {
                buf.extend_from_slice(&sentinel.to_le_bytes());
            }
            (buf, ib_bytes)
        };

        let tris = [pack_tri(0, 0, 1, 2), pack_tri(0, 1, 2, 3)];
        let (valid_buf, valid_len) = build_meshlet(4, 1, 2, 0, &tris, &[10, 20, 30, 40]);
        assert_eq!(
            run_decode(&mut run_pass, &valid_buf, valid_len, 4, 2, false, 50),
            vec![10, 20, 30, 20, 30, 40]
        );
        assert_eq!(
            run_decode(&mut run_pass, &valid_buf, valid_len, 4, 2, true, 50),
            vec![30, 20, 10, 40, 30, 20]
        );

        let (hostile_blocks, hb_len) = build_meshlet(0, 1000, 2, 0, &tris, &[10, 20, 30, 40]);
        assert_eq!(
            run_decode(&mut run_pass, &hostile_blocks, hb_len, 0, 2, false, 50),
            vec![0; 6]
        );

        let (hostile_overflow, ho_len) =
            build_meshlet(0, 1, u32::MAX, 0, &tris, &[10, 20, 30, 40]);
        assert_eq!(
            run_decode(&mut run_pass, &hostile_overflow, ho_len, 0, 2, false, 50),
            vec![0; 6]
        );

        let (hostile_words, hw_len) = build_meshlet(0, 1, 64, 0, &tris, &[10, 20, 30, 40]);
        assert_eq!(
            run_decode(&mut run_pass, &hostile_words, hw_len, 0, 2, false, 50),
            vec![0; 6]
        );

        let (hostile_base, base_len) = build_meshlet(0, 1, 2, 16, &tris, &[10, 20, 30, 40]);
        assert_eq!(
            run_decode(&mut run_pass, &hostile_base, base_len, 0, 2, false, 50),
            vec![0; 6]
        );

        let bad_id_tris = [pack_tri(1, 0, 1, 2), pack_tri(0, 1, 2, 3)];
        let (bad_id_buf, bad_id_len) = build_meshlet(0, 1, 2, 0, &bad_id_tris, &[10, 20, 30, 40]);
        assert_eq!(
            run_decode(&mut run_pass, &bad_id_buf, bad_id_len, 0, 2, false, 50),
            vec![0, 0, 0, 20, 30, 40]
        );

        assert_eq!(
            run_decode(&mut run_pass, &valid_buf, valid_len, 4, 2, false, 35),
            vec![10, 20, 30, 0, 0, 0]
        );
        assert_eq!(
            run_decode(&mut run_pass, &valid_buf, valid_len, 4, 2, false, 0),
            vec![0; 6]
        );

        assert_eq!(
            run_decode(&mut run_pass, &valid_buf, 8, 4, 2, false, 50),
            vec![0; 6]
        );

        let build_pos = |offset: [f32; 3], scale: [f32; 3]| -> Vec<u8> {
            let mut b = Vec::with_capacity(40);
            for f in offset {
                b.extend_from_slice(&f.to_le_bytes());
            }
            b.extend_from_slice(&2u32.to_le_bytes());
            for f in scale {
                b.extend_from_slice(&f.to_le_bytes());
            }
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&((1u32 << 8) | 1u32).to_le_bytes());
            b.extend_from_slice(&(1u32 << 16).to_le_bytes());
            b
        };
        let to_u32s = |bytes: Vec<u8>| -> Vec<u32> {
            bytes
                .chunks_exact(4)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect()
        };
        let ok_pos = to_u32s(run_pass(
            &positions,
            &build_pos([1.0, 2.0, 3.0], [0.5, 0.5, 0.5]),
            &[1, 8, 0, 0],
            12,
        ));
        assert_eq!(
            ok_pos,
            vec![1.5f32.to_bits(), 2.5f32.to_bits(), 3.5f32.to_bits()]
        );
        for bad_offset in [
            [f32::NAN, 0.0, 0.0],
            [0.0, f32::INFINITY, 0.0],
            [0.0, 0.0, -2.0e10],
        ] {
            let out = to_u32s(run_pass(
                &positions,
                &build_pos(bad_offset, [1.0, 1.0, 1.0]),
                &[1, 8, 0, 0],
                12,
            ));
            assert_eq!(out, vec![0x7FC0_0000; 3], "failed to sanitize {bad_offset:?}");
        }
    }
}

#[cfg(test)]
mod descriptor_read_tests {
    use super::{
        Described, Refusal, ordered_scratch_addresses, parse_described, parse_header, scratch_range,
    };
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RAYTRACING_GEOMETRY_FLAGS, D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
    };

    fn header_words(kind: u32, flags: u32, count: u32, layout: u32, descs: u64) -> [u32; 6] {
        [kind, flags, count, layout, descs as u32, (descs >> 32) as u32]
    }

    #[test]
    fn batched_header_parse_matches_the_field_reads() {
        for &(kind, flags, count, layout, descs) in &[
            (0u32, 0u32, 0u32, 0u32, 0u64),
            (0, 0x3F | 0xC0, 7, 0, 0x1234_5678_9ABC_DEF0),
            (1, 0x21, 3, 0, u64::MAX),
            (2, 0xFF, 1, 1, 42),
            (4, 0x05, 0, 9, 0),
        ] {
            let parsed = parse_header(header_words(kind, flags, count, layout, descs));
            if count > 0 && layout != 0 {
                assert!(matches!(parsed, Err(Refusal::Layout)));
                continue;
            }
            let parsed = parsed.unwrap();
            assert_eq!(parsed.top, kind == 0);
            assert_eq!(parsed.flags, flags & 0x3F);
            assert_eq!(parsed.count, count);
            assert_eq!(parsed.descs, descs);
        }
        assert!(matches!(
            parse_header(header_words(0, 0, 1, 2, 0)),
            Err(Refusal::Layout)
        ));
    }

    fn described_words(
        kind: u32,
        flags: u32,
        transform: u64,
        index_format: u32,
        vertex_format: u32,
        indices: u32,
        vertices: u32,
        ib: u64,
        vb: u64,
        stride_word: u64,
    ) -> [u32; 14] {
        [
            kind,
            flags,
            transform as u32,
            (transform >> 32) as u32,
            index_format,
            vertex_format,
            indices,
            vertices,
            ib as u32,
            (ib >> 32) as u32,
            vb as u32,
            (vb >> 32) as u32,
            stride_word as u32,
            (stride_word >> 32) as u32,
        ]
    }

    fn check_described(
        words: [u32; 14],
        stand_in: u64,
    ) -> Result<Described, Refusal> {
        parse_described(words, stand_in)
    }

    #[test]
    fn batched_describe_parse_matches_the_field_reads() {
        const STAND_IN: u64 = 0xDEAD_BEEF_0000_0000;
        let cases = [
            (0u32, 6u32, 0u32, 9u32, 12u64, false, 0u64),
            (57, 10, 30, 100, 8, true, 0x1111_2222_3333_4444),
            (42, 11, 15, 10, 6, false, 0),
            (42, 13, 15, 10, 8, true, 1),
            (53, 16, 20, 7, 4, false, 0xFFFF_FFFF_FFFF_FFFF),
            (53, 24, 21, 4, 4, true, 0),
            (57, 34, 9, 5, 4, false, 0),
            (0, 28, 3, 3, 3, false, 0),
            (0, 31, 3, 3, 2, false, 0),
            (0, 49, 3, 3, 4, true, 0),
            (0, 51, 0, 0, 0, false, 0),
            (0, 35, 6, 4, 10, false, 0),
            (0, 37, 6, 4, 4, false, 0),
            (0, 16, 9, 9, 0, false, 0),
        ];
        for &(index_format, vertex_format, indices, vertices, stride, swap, transform) in &cases {
            for flags in [0u32, 1, 2, 3, 0xFC] {
                let ib = 0x1122_3344_5566_7788u64 ^ u64::from(indices);
                let vb = 0x8877_6655_4433_2211u64 ^ u64::from(vertices);
                let stride_word = stride | if swap { 0x8000 } else { 0 };
                let words = described_words(
                    0,
                    flags,
                    transform,
                    index_format,
                    vertex_format,
                    indices,
                    vertices,
                    ib,
                    vb,
                    stride_word,
                );
                let d = check_described(words, STAND_IN).expect("a described geometry");
                assert_eq!(d.index_format, index_format);
                assert_eq!(d.vertex_format, vertex_format);
                assert_eq!(d.transform, transform);
                assert_eq!(d.indices, indices);
                assert_eq!(d.vertices, vertices);
                assert_eq!(d.ib, ib);
                assert_eq!(d.vb, vb);
                assert_eq!(d.stride, stride_word & 0x7FFF);
                assert_eq!(d.swap, swap);
                let t = unsafe { d.desc.Anonymous.Triangles };
                assert_eq!(d.desc.Type.0, D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES.0);
                assert_eq!(d.desc.Flags.0, D3D12_RAYTRACING_GEOMETRY_FLAGS(flags as i32 & 3).0);
                assert_eq!(t.Transform3x4, if transform != 0 { STAND_IN } else { 0 });
                assert_eq!(t.IndexBuffer, if index_format != 0 { STAND_IN } else { 0 });
                assert_eq!(t.VertexBuffer.StartAddress, if vertices > 0 { STAND_IN } else { 0 });
                let want_stride = if vertex_format == 16 { 12 } else { stride_word & 0x7FFF };
                assert_eq!(t.VertexBuffer.StrideInBytes, want_stride);
                assert_eq!(t.VertexCount, vertices);
                let want_index_count = if index_format == 53 { indices / 3 * 3 } else { indices };
                assert_eq!(t.IndexCount, want_index_count);
                let want_index_host = match index_format {
                    0 => 0,
                    53 => 57,
                    f => f as i32,
                };
                assert_eq!(t.IndexFormat.0, want_index_host);
                let want_vertex_host = if vertex_format == 16 { 6 } else { vertex_format as i32 };
                assert_eq!(t.VertexFormat.0, want_vertex_host);
            }
        }
        let base = described_words(1, 1, 0, 57, 6, 3, 3, 0, 0, 12);
        assert!(matches!(check_described(base, STAND_IN), Err(Refusal::Procedural)));
        let bad_index = described_words(0, 0, 0, 99, 6, 3, 3, 0, 0, 12);
        assert!(matches!(check_described(bad_index, STAND_IN), Err(Refusal::IndexFormat)));
        let bad_vertex = described_words(0, 0, 0, 0, 99, 3, 3, 0, 0, 12);
        assert!(matches!(check_described(bad_vertex, STAND_IN), Err(Refusal::VertexFormat)));
        let misaligned = described_words(0, 0, 0, 0, 6, 3, 3, 0, 0, 13);
        assert!(matches!(check_described(misaligned, STAND_IN), Err(Refusal::Alignment)));
        let zero_vertices = described_words(0, 0, 0, 0, 6, 3, 0, 0, 0, 13);
        assert!(check_described(zero_vertices, STAND_IN).is_ok());
    }

    #[test]
    fn scratch_range_is_the_nearest_higher_scratch_of_the_sorted_call() {
        let tables: [&[u64]; 5] = [
            &[],
            &[0],
            &[0, 0, 256, 512],
            &[100, 200, 300, 65536],
            &[u64::MAX - 1],
        ];
        for table in tables {
            let ordered = ordered_scratch_addresses(table);
            assert!(ordered.windows(2).all(|w| w[0] <= w[1]));
            let expected_sorted = {
                let mut v = table.to_vec();
                v.sort_unstable();
                v
            };
            assert_eq!(ordered.as_ref(), expected_sorted.as_slice());
            let probes = [0u64, 1, 100, 128, 200, 256, 512, 65536, 70000, u64::MAX];
            for &at in &probes {
                for left in [0u64, 16, 64, 1024, u64::MAX] {
                    let linear = table
                        .iter()
                        .filter(|&&s| s > at)
                        .min()
                        .map_or(left, |&next| (next - at).min(left));
                    assert_eq!(scratch_range(&ordered, at, left), linear, "{table:?} at {at} left {left}");
                }
            }
        }
    }
}

#[cfg(test)]
mod array_end_tests {
    use super::{Range, arrays, arrays_end};
    use std::sync::Arc;

    #[test]
    fn arrays_end_removes_arrays_by_title_address_range() {
        let r = Arc::new(Range { at: 16, len: 16, triangles: 0, array: true, span: None });
        let _ = arrays().insert(0x1000, r.clone());
        let _ = arrays().insert(0x2000, r);
        arrays_end(0x1800, 0x1000);
        assert!(!arrays().contains_key(&0x2000));
        assert!(arrays().contains_key(&0x1000));
        arrays_end(0x1000, 1);
        assert!(!arrays().contains_key(&0x1000));
    }
}

#[cfg(test)]
mod pool_budget_tests {
    use super::{WHOLE_POOL_MIN, pool_budget_for, whole_pool_bytes};

    #[test]
    fn pool_budget_switch_defaults_off_and_takes_the_on_words() {
        assert!(!pool_budget_for(None));
        assert!(!pool_budget_for(Some("0")));
        assert!(!pool_budget_for(Some("off")));
        assert!(!pool_budget_for(Some("other")));
        for on in ["1", " ON ", "true", "yes"] {
            assert!(pool_budget_for(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn whole_pool_bytes_caps_by_the_card_budget_on_whole_mib() {
        let mb = 1u64 << 20;
        let requested = 512 * mb;
        assert_eq!(whole_pool_bytes(requested, None), requested);
        assert_eq!(whole_pool_bytes(requested, Some(0)), requested);
        assert_eq!(whole_pool_bytes(requested, Some(16 * 1024 * mb)), requested);
        assert_eq!(whole_pool_bytes(requested, Some(4 * 1024 * mb)), 256 * mb);
        assert_eq!(whole_pool_bytes(requested, Some(6 * 1024 * mb)), 384 * mb);
        assert_eq!(whole_pool_bytes(requested, Some(100 * mb)), WHOLE_POOL_MIN);
        assert_eq!(whole_pool_bytes(requested, Some(1)), WHOLE_POOL_MIN);
        assert_eq!(whole_pool_bytes(32 * mb, Some(4 * 1024 * mb)), 32 * mb);
        assert_eq!(whole_pool_bytes(mb, Some(1)), mb);
        assert_eq!(whole_pool_bytes(requested, Some(4095 * mb)) % mb, 0);
    }
}

#[cfg(test)]
mod copy_overlap_tests {
    use super::{copy_disjoint_for, overlaps};

    #[test]
    fn overlapping_ranges_are_detected_on_half_open_intervals() {
        assert!(!overlaps(0, 0, 0, 100));
        assert!(!overlaps(0, 100, 100, 100));
        assert!(!overlaps(100, 100, 0, 100));
        assert!(!overlaps(0, 100, 101, 100));
        assert!(overlaps(0, 100, 0, 100));
        assert!(overlaps(0, 100, 1, 2));
        assert!(overlaps(0, 100, 99, 100));
        assert!(overlaps(99, 100, 0, 100));
        assert!(overlaps(u64::MAX - 10, 100, u64::MAX - 5, 2));
        assert!(overlaps(u64::MAX - 3, 1, u64::MAX - 5, 10));
        assert!(!overlaps(10, 20, u64::MAX - 5, 5));
        assert!(!overlaps(u64::MAX, 1, 0, 1));
    }

    #[test]
    fn copy_disjoint_defaults_on_and_the_switch_off_words_turn_it_off() {
        assert!(copy_disjoint_for(None));
        assert!(copy_disjoint_for(Some("1")));
        assert!(copy_disjoint_for(Some("on")));
        assert!(copy_disjoint_for(Some("other")));
        for off in ["0", " OFF ", "false", "no", "0\n"] {
            assert!(!copy_disjoint_for(Some(off)), "{off:?}");
        }
    }
}

#[cfg(test)]
mod structure_hold_tests {
    use super::{Range, keep_once};

    #[test]
    fn shared_range_arcs_are_held_once_per_list() {
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        let range = std::sync::Arc::new(Range { at: 0, len: 16, triangles: 0, array: true, span: None });
        let ranges = std::sync::Arc::new(vec![range.clone()]);
        keep_once(&list, &ranges);
        keep_once(&list, &ranges);
        keep_once(&list, &range);
        keep_once(&list, &range);
        assert_eq!(list.held_count_for_test(), 2);
    }
}

#[cfg(test)]
mod live_parts_tests {
    use super::live_parts;

    #[test]
    fn live_parts_keeps_entry_arrays_aligned_and_filters_optional_holds() {
        let buffers = [1u8, 2, 3, 4];
        let leases = [10u8];
        let spans = [20u8];
        let ranges = [30u8, 40];
        let items = [
            (
                true,
                0x01,
                0x101,
                99,
                &buffers[0],
                Some(&leases[0]),
                Some(&spans[0]),
                Some(&ranges[0]),
            ),
            (false, 0x10, 0x110, 1, &buffers[1], None, None, None),
            (
                false,
                0x20,
                0x220,
                2,
                &buffers[2],
                Some(&leases[0]),
                None,
                Some(&ranges[0]),
            ),
            (
                false,
                0x30,
                0x330,
                3,
                &buffers[3],
                None,
                Some(&spans[0]),
                Some(&ranges[1]),
            ),
        ];
        let (table, offsets, buffers, leases, spans, ranges) = live_parts(items, 3, |b: &u8| usize::from(*b));
        assert_eq!(table, [0x10, 0x110, 0x20, 0x220, 0x30, 0x330]);
        assert_eq!(offsets, [1, 2, 3]);
        assert_eq!(buffers, [2, 3, 4]);
        assert_eq!(leases, [10]);
        assert_eq!(spans, [20]);
        assert_eq!(ranges, [30, 40]);
    }

    #[test]
    fn live_parts_clones_each_shared_buffer_once_by_its_key() {
        use std::cell::Cell;
        use std::rc::Rc;

        #[derive(Debug)]
        struct Buf {
            key: usize,
            clones: Rc<Cell<usize>>,
        }
        impl Clone for Buf {
            fn clone(&self) -> Buf {
                self.clones.set(self.clones.get() + 1);
                Buf { key: self.key, clones: Rc::clone(&self.clones) }
            }
        }
        let clones = Rc::new(Cell::new(0));
        let bufs: Vec<Buf> = [7usize, 7, 8, 7, 8]
            .into_iter()
            .map(|key| Buf { key, clones: Rc::clone(&clones) })
            .collect();
        let items: Vec<_> = bufs
            .iter()
            .enumerate()
            .map(|(i, b)| (false, i as u64, (i * 16) as u64, i as u32, b, None::<&u8>, None::<&u8>, None::<&u8>))
            .collect();
        let (table, offsets, buffers, _, _, _) = super::live_parts(items, 5, |b: &Buf| b.key);
        assert_eq!(buffers.iter().map(|b| b.key).collect::<Vec<_>>(), [7, 8]);
        assert_eq!(clones.get(), 2);
        assert_eq!(table.len(), 10);
        assert_eq!(offsets.len(), 5);
    }

    #[test]
    fn counts_buffer_uses_device_local_vram_without_diagnostics_and_covers_all_slots() {
        use super::{
            COUNT_DWORDS, COUNTS_BYTES, COUNTS_DWORDS, CountsHeap, POSITION_COUNTS, POSITION_COUNTS_AT,
            counts_heap_for,
        };

        assert_eq!(counts_heap_for(false), CountsHeap::DeviceLocal);
        assert_eq!(counts_heap_for(true), CountsHeap::CpuShared);
        #[cfg(not(feature = "diagnostics"))]
        assert_eq!(counts_heap_for(cfg!(feature = "diagnostics")), CountsHeap::DeviceLocal);
        #[cfg(feature = "diagnostics")]
        assert_eq!(counts_heap_for(cfg!(feature = "diagnostics")), CountsHeap::CpuShared);

        assert_eq!(COUNTS_BYTES, u64::from(COUNTS_DWORDS) * 4);
        assert!(COUNTS_BYTES >= u64::from(COUNT_DWORDS) * 4);
        assert!(COUNTS_BYTES >= 34000 + u64::from(POSITION_COUNTS) * 4);
        assert_eq!(POSITION_COUNTS_AT * 4, 34000);
    }

    #[test]
    fn triangles_shader_hoists_transform_loads_and_compiles() {
        use super::{D3DCompile, ID3DBlob, PCSTR, TRIANGLES, TRIANGLES_HYBRID, s};

        let loop_pos = TRIANGLES.find("for (uint t = id.x;").expect("triangle loop present");
        let (before_loop, in_loop) = TRIANGLES.split_at(loop_pos);
        assert!(before_loop.contains("if (transform != 0u && id.x < triangles)"));
        assert_eq!(before_loop.matches("tf.Load4(").count(), 3);
        assert_eq!(in_loop.matches("tf.Load4(").count(), 0);

        for source in [TRIANGLES, TRIANGLES_HYBRID] {
            let mut code: Option<ID3DBlob> = None;
            let mut errors: Option<ID3DBlob> = None;
            let res = unsafe {
                D3DCompile(
                    source.as_ptr().cast(),
                    source.len(),
                    PCSTR::null(),
                    None,
                    None,
                    s!("main"),
                    s!("cs_5_1"),
                    0,
                    0,
                    &mut code,
                    Some(&mut errors),
                )
            };
            assert!(res.is_ok(), "TRIANGLES shader failed to compile: {res:?}");
            let blob = code.expect("compiled DXBC blob");
            assert!(unsafe { blob.GetBufferSize() } > 0);
        }
    }

    #[test]
    fn copy_shader_uses_structured_uav_and_compiles() {
        use super::{COPY, D3DCompile, ID3DBlob, PCSTR, s};

        assert!(COPY.contains("RWStructuredBuffer<uint>"));
        assert!(!COPY.contains("RWByteAddressBuffer"));
        assert!(!COPY.contains(".Load4("));

        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let res = unsafe {
            D3DCompile(
                COPY.as_ptr().cast(),
                COPY.len(),
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        assert!(res.is_ok(), "COPY shader failed to compile: {res:?}");
        let blob = code.expect("compiled DXBC blob");
        assert!(unsafe { blob.GetBufferSize() } > 0);
    }

    #[test]
    fn update_preserves_allow_compaction_and_skips_only_wine_post_build_query() {
        use super::{ALLOW_COMPACTION, emit_post_build_query, normalize_update_flags};

        let source_flags = ALLOW_COMPACTION | 0x1;
        let update_req = source_flags | 0x20;

        let (norm_flags, updating, fell_back) = normalize_update_flags(update_req, true);
        assert!(updating);
        assert!(!fell_back);
        assert_eq!(norm_flags & !0x20, source_flags);
        assert_ne!(norm_flags & ALLOW_COMPACTION, 0);

        let (fb_flags, fb_updating, fb_flag) = normalize_update_flags(update_req, false);
        assert!(!fb_updating);
        assert!(fb_flag);
        assert_eq!(fb_flags, source_flags);

        assert!(!emit_post_build_query(true, true, true));
        assert!(emit_post_build_query(true, false, true));
        assert!(emit_post_build_query(true, true, false));
        assert!(!emit_post_build_query(false, false, true));
        assert!(!emit_post_build_query(false, true, false));
    }
}

#[cfg(test)]
mod rt_barrier_and_update_tests {
    use super::{BuildBatch, build_room, geom_signature, pre_copy_uav_targets, update_compatible};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    #[test]
    fn builds_share_an_end_barrier_until_result_scratch_or_level_changes() {
        let mut batch = BuildBatch::default();
        assert!(!batch.push(false, 0x1000, 0x100, 0x8000, 0x100));
        assert!(!batch.push(false, 0x1100, 0x100, 0x8100, 0x100));
        assert!(batch.push(false, 0x1200, 0x100, 0x8180, 0x100));
        assert!(!batch.push(false, 0x1000, 0x100, 0x8000, 0x100));
        assert!(batch.push(false, 0x1000, 0x100, 0x9000, 0x100));
        assert!(batch.push(true, 0x2000, 0x100, 0xA000, 0x100));
        assert!(!batch.push(true, 0x2100, 0x100, 0xA100, 0x100));
        assert!(batch.push(false, 0x3000, 0x100, 0xB000, 0x100));
    }

    #[test]
    fn build_room_takes_the_smaller_of_span_and_title_range() {
        assert_eq!(build_room(Some(64), Some(128)), 64);
        assert_eq!(build_room(Some(128), Some(64)), 64);
        assert_eq!(build_room(Some(64), None), 64);
        assert_eq!(build_room(None, Some(64)), 64);
        assert_eq!(build_room(None, None), u64::MAX);
    }

    #[test]
    fn update_compatible_rejects_flag_and_geometry_mismatches() {
        let make_tri = |vcount, icount, ifmt, transform, flags| D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: flags,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: transform,
                    IndexFormat: ifmt,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: icount,
                    VertexCount: vcount,
                    IndexBuffer: 0,
                    VertexBuffer: Default::default(),
                },
            },
        };

        let base_geom = [make_tri(100, 300, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let sig_base =
            geom_signature(false, 1, &base_geom, |g| unsafe { base_geom[g].Anonymous.Triangles.Transform3x4 != 0 });
        let existing = (false, true, 0x05, sig_base);

        assert!(update_compatible(existing, false, 0x25, sig_base));
        assert!(update_compatible((false, true, 0x07, sig_base), false, 0x25, sig_base));
        assert!(!update_compatible(existing, false, 0x29, sig_base));
        assert!(!update_compatible(existing, true, 0x25, sig_base));
        assert!(!update_compatible((false, false, 0x05, sig_base), false, 0x25, sig_base));

        let diff_vcount = [make_tri(101, 300, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let diff_icount = [make_tri(100, 303, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let diff_ifmt = [make_tri(100, 300, DXGI_FORMAT_R32_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let diff_xform = [make_tri(100, 300, DXGI_FORMAT_R16_UINT, 0x1000, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE)];
        let diff_gflag = [make_tri(100, 300, DXGI_FORMAT_R16_UINT, 0, D3D12_RAYTRACING_GEOMETRY_FLAG_NONE)];
        for alt in [&diff_vcount, &diff_icount, &diff_ifmt, &diff_xform, &diff_gflag] {
            let sig = geom_signature(false, 1, alt, |g| unsafe { alt[g].Anonymous.Triangles.Transform3x4 != 0 });
            assert!(!update_compatible(existing, false, 0x25, sig));
        }

        assert_ne!(sig_base, geom_signature(false, 1, &base_geom, |_| true));

        let tlas_sig_10 = geom_signature(true, 10, &[], |_| false);
        let tlas_sig_11 = geom_signature(true, 11, &[], |_| false);
        assert!(update_compatible((true, true, 0x01, tlas_sig_10), true, 0x21, tlas_sig_10));
        assert!(!update_compatible((true, true, 0x01, tlas_sig_10), true, 0x21, tlas_sig_11));
    }

    #[test]
    fn pre_copy_uav_targets_includes_dest_and_positions_pool_without_duplicates() {
        let (targets, len) = pre_copy_uav_targets(1u32, 2, Some(3));
        assert_eq!(&targets[..len], &[1, 2, 3]);
        let (targets, len) = pre_copy_uav_targets(1u32, 2, None);
        assert_eq!(&targets[..len], &[1, 2]);
        let (targets, len) = pre_copy_uav_targets(1u32, 1, Some(3));
        assert_eq!(&targets[..len], &[1, 3]);
        let (targets, len) = pre_copy_uav_targets(1u32, 1, None);
        assert_eq!(&targets[..len], &[1]);
    }
}

#[cfg(test)]
mod triangles_ab_tests {
    use super::{Pass, TRIANGLES, TRIANGLES_HYBRID, TRIANGLES_ROOT, pass};
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    use windows::Win32::Graphics::Dxgi::*;

    fn nvidia() -> Vec<(String, ID3D12Device)> {
        let mut devices = Vec::new();
        unsafe {
            let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            let mut i = 0;
            while let Ok(adapter) =
                factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
            {
                i += 1;
                let d = adapter.GetDesc1().unwrap();
                if d.VendorId != 0x10de {
                    continue;
                }
                let end = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                let mut dev: Option<ID3D12Device> = None;
                if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut dev).is_ok() {
                    devices.push((String::from_utf16_lossy(&d.Description[..end]), dev.unwrap()));
                }
            }
        }
        if devices.is_empty() {
            eprintln!("skipped: no NVIDIA GPU here");
        }
        devices
    }

    struct Gpu {
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        alloc: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        waited: u64,
    }

    impl Gpu {
        fn new(device: &ID3D12Device) -> Gpu {
            unsafe {
                let queue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                    .unwrap();
                let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
                list.Close().unwrap();
                let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                Gpu { device: device.clone(), queue, alloc, list, fence, waited: 0 }
            }
        }

        fn buffer(&self, heap: D3D12_HEAP_TYPE, size: u64, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
            let flags = if heap == D3D12_HEAP_TYPE_DEFAULT {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: size,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            unsafe {
                let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
                self.device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out).unwrap();
            }
            out.unwrap()
        }

        fn upload(&self, bytes: &[u8]) -> ID3D12Resource {
            let b = self.buffer(D3D12_HEAP_TYPE_UPLOAD, bytes.len() as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            unsafe {
                b.Map(0, None, Some(&mut p)).unwrap();
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
                b.Unmap(0, None);
            }
            b
        }

        fn begin(&self) {
            unsafe {
                self.alloc.Reset().unwrap();
                self.list.Reset(&self.alloc, None).unwrap();
            }
        }

        fn run(&mut self) {
            unsafe {
                self.list.Close().unwrap();
                let cmd: ID3D12CommandList = windows::core::Interface::cast(&self.list).unwrap();
                self.queue.ExecuteCommandLists(&[Some(cmd)]);
                self.waited += 1;
                self.queue.Signal(&self.fence, self.waited).unwrap();
                while self.fence.GetCompletedValue() < self.waited {
                    std::thread::yield_now();
                }
            }
        }

        fn read(b: &ID3D12Resource, len: usize) -> Vec<u8> {
            let mut r = std::ptr::null_mut();
            let mut out = vec![0u8; len];
            unsafe {
                b.Map(0, None, Some(&mut r)).unwrap();
                std::ptr::copy_nonoverlapping(r.cast::<u8>(), out.as_mut_ptr(), len);
                b.Unmap(0, None);
            }
            out
        }

        fn dispatch(&self, shader: &Pass, constants: &[u32; 16], vb: u64, ib: u64, tf: u64, out: u64) {
            unsafe {
                self.list.SetComputeRootSignature(&shader.root);
                self.list.SetPipelineState(&shader.pso);
                self.list.SetComputeRoot32BitConstants(0, 16, constants.as_ptr().cast(), 0);
                self.list.SetComputeRootShaderResourceView(1, vb);
                self.list.SetComputeRootShaderResourceView(2, ib);
                self.list.SetComputeRootShaderResourceView(3, tf);
                self.list.SetComputeRootUnorderedAccessView(4, out);
                self.list.Dispatch(constants[12] / 64, 1, 1);
            }
        }
    }

    fn xorshift(mut seed: u64) -> impl FnMut() -> u32 {
        move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 16) as u32
        }
    }

    fn words(b: &[u8]) -> Vec<u32> {
        b.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
    }

    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn triangles_hybrid_matches_p5_bits_on_gpu() {
        let time_seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64 | 1;
        for (name, device) in &nvidia() {
            let p5 = pass(device, "ab p5", TRIANGLES, &TRIANGLES_ROOT).expect("P5 PSO");
            let hybrid = pass(device, "ab hybrid", TRIANGLES_HYBRID, &TRIANGLES_ROOT).expect("hybrid PSO");
            let mut gpu = Gpu::new(device);
            for seed in [0x9E37_79B9_7F4A_7C15u64, time_seed] {
                let mut rnd = xorshift(seed);
                const VB: u64 = 0;
                const IB16: u64 = 256 << 10;
                const IB32: u64 = IB16 + (8 << 10);
                const TF: u64 = IB32 + (16 << 10);
                const IN: u64 = TF + 1024;
                const VERTICES: u32 = 2000;
                let mut input = vec![0u8; IN as usize];
                let mut put = |at: u64, w: u32| input[at as usize..at as usize + 4].copy_from_slice(&w.to_le_bytes());
                for i in (VB..IB16).step_by(4) {
                    let r = rnd();
                    let w = match r % 4 {
                        0 | 1 => rnd(),
                        2 => ((rnd() as f32 / 4294967296.0) * 200.0 - 100.0).to_bits(),
                        _ => [0x8000_0000, 0x0000_0001, 0x7fc0_0001, 0xff80_0000, 0x8000_7c01, 0x0001_8000, 0x3c00_bc00, 0x7bff_fbff]
                            [(r >> 8) as usize % 8],
                    };
                    put(i, w);
                }
                let index = |r: u32, x: u32| if r % 16 == 0 { x } else { x % (VERTICES + 8) };
                for i in (IB16..IB32).step_by(4) {
                    let lo = index(rnd(), rnd()) & 0xffff;
                    let hi = index(rnd(), rnd()) & 0xffff;
                    put(i, lo | hi << 16);
                }
                for i in (IB32..TF).step_by(4) {
                    let r = rnd();
                    put(i, index(r, rnd()));
                }
                for j in 0..3u64 {
                    for c in 0..12u64 {
                        let w = match j {
                            0 => ((rnd() as f32 / 4294967296.0) * 4.0 - 2.0).to_bits(),
                            1 => rnd(),
                            _ => [
                                0x8000_0000u32, 0x0000_0001, 0x7fc0_0000, 0x7f80_0000, 0x7f7f_ffff, 0x3f80_0000, 0xbf80_0001,
                                0x0080_0000, 0xff80_0000, 0x3eaa_aaab, 0x8000_0001, 0x4b00_0001,
                            ][c as usize],
                        };
                        put(TF + 64 * j + 4 * c, w);
                    }
                }

                let formats = [6u32, 10, 11, 13, 24, 28, 31, 34, 35, 37, 49, 51, 2];
                let indices = [(0u32, 0u32), (2, 0), (2, 2), (2, 6), (2, 14), (2, 1), (4, 0), (4, 4), (4, 12)];
                let layouts = [(0u32, 12u32), (2, 8), (3, 7), (6, 6), (13, 24), (5, 0)];
                let mut configs = Vec::new();
                for &format in &formats {
                    for &(isz, ibias) in &indices {
                        for &(vbias, stride) in &layouts {
                            for transform in 0..4u32 {
                                let n = configs.len() as u32;
                                let triangles = 150 + n % 70;
                                let groups = if n % 5 == 0 { 1 } else { triangles.div_ceil(64) };
                                configs.push((format, isz, ibias, vbias, stride, transform, VERTICES, triangles, groups));
                            }
                        }
                    }
                    configs.push((format, 0, 0, 3, 12, 1, 0, 100, 2));
                    configs.push((format, 2, 2, 0, 12, 0, VERTICES, 0, 1));
                }
                let region = |t: u32| (12 + 36 * (t as u64 + 2)).next_multiple_of(256);
                let mut at = Vec::new();
                let mut total = 0u64;
                for c in &configs {
                    at.push(total);
                    total += region(c.7);
                }

                let upload = gpu.upload(&input);
                let poison = gpu.upload(&vec![0xEE; total as usize]);
                let base = unsafe { upload.GetGPUVirtualAddress() };
                let mut outputs = Vec::new();
                for shader in [&p5, &hybrid] {
                    let output = gpu.buffer(D3D12_HEAP_TYPE_DEFAULT, total, D3D12_RESOURCE_STATE_COPY_DEST);
                    let readback = gpu.buffer(D3D12_HEAP_TYPE_READBACK, total, D3D12_RESOURCE_STATE_COPY_DEST);
                    gpu.begin();
                    unsafe {
                        gpu.list.CopyBufferRegion(&output, 0, &poison, 0, total);
                        gpu.list.ResourceBarrier(&[crate::host::transition(
                            &output,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        )]);
                    }
                    let out = unsafe { output.GetGPUVirtualAddress() };
                    for (k, &(format, isz, ibias, vbias, stride, transform, vertices, triangles, groups)) in
                        configs.iter().enumerate()
                    {
                        let first = k as u32 % 3;
                        let ib = if isz == 4 { IB32 } else { IB16 };
                        let constants = [
                            triangles,
                            first,
                            0,
                            1,
                            format,
                            stride,
                            vertices,
                            vbias,
                            isz,
                            ibias,
                            u32::from(transform != 0),
                            0,
                            groups * 64,
                            0,
                            0,
                            0,
                        ];
                        let tf = base + TF + 64 * u64::from(transform.max(1) - 1);
                        gpu.dispatch(shader, &constants, base + VB, base + ib, tf, out + at[k]);
                    }
                    unsafe {
                        gpu.list.ResourceBarrier(&[crate::host::transition(
                            &output,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                        )]);
                        gpu.list.CopyBufferRegion(&readback, 0, &output, 0, total);
                    }
                    gpu.run();
                    outputs.push(Gpu::read(&readback, total as usize));
                }
                let mut checked = 0u64;
                for (k, c) in configs.iter().enumerate() {
                    let first = k as u64 % 3;
                    let len = 12 + 36 * (first + u64::from(c.7));
                    let span = at[k] as usize..(at[k] + len) as usize;
                    let (o, n) = (words(&outputs[0][span.clone()]), words(&outputs[1][span]));
                    assert_eq!(o[0], 1, "config {k} {c:?}: header not written");
                    assert!(c.7 == 0 || o[o.len() - 1] != 0xEEEE_EEEE, "config {k} {c:?}: last triangle not written");
                    if let Some(i) = (0..o.len()).find(|&i| o[i] != n[i]) {
                        panic!("{name}, seed {seed:#x}, config {k} {c:?}: dword {i} P5 {:#010x}, hybrid {:#010x}", o[i], n[i]);
                    }
                    checked += len / 4;
                }
                eprintln!(
                    "triangles A/B on {name}, seed {seed:#x}: {} configurations, {checked} dwords bit-identical",
                    configs.len()
                );
            }
        }
    }

    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn triangles_hybrid_timing_on_gpu() {
        const TRIANGLES_N: u32 = 1 << 20;
        const VERTICES: u32 = 65536;
        const REPS: usize = 25;
        const WARM: usize = 200;
        const VB: u64 = 0;
        const IB: u64 = 1 << 20;
        const TF: u64 = IB + 6 * (1 << 20);
        const IN: u64 = TF + 256;
        let mut rnd = xorshift(0x2545_F491_4F6C_DD1D);
        let mut input = vec![0u8; IN as usize];
        for i in (VB..IB).step_by(4) {
            let w = ((rnd() as f32 / 4294967296.0) * 2.0 - 1.0).to_bits();
            let h = |x: u32| (x & 0x83ff) | 0x3800;
            let w = if (i / 4) % 2 == 0 { w } else { h(rnd()) | h(rnd()) << 16 };
            input[i as usize..i as usize + 4].copy_from_slice(&w.to_le_bytes());
        }
        for k in 0..3 * TRIANGLES_N as u64 {
            let v = ((k / 2) as u32 + rnd() % 64) % VERTICES;
            input[(IB + 2 * k) as usize..(IB + 2 * k + 2) as usize].copy_from_slice(&(v as u16).to_le_bytes());
        }
        for (c, x) in [0.9f32, 0.1, -0.2, 5.0, -0.1, 1.1, 0.3, -2.0, 0.2, -0.3, 0.8, 7.5].iter().enumerate() {
            input[(TF + 4 * c as u64) as usize..(TF + 4 * c as u64 + 4) as usize].copy_from_slice(&x.to_bits().to_le_bytes());
        }
        let total = (12 + 36 * u64::from(TRIANGLES_N)).next_multiple_of(256);
        let cases = [(6u32, 12u32), (10, 8), (13, 8)];
        for (name, device) in &nvidia() {
            let shaders = [
                pass(device, "timing p5", TRIANGLES, &TRIANGLES_ROOT).expect("P5 PSO"),
                pass(device, "timing hybrid", TRIANGLES_HYBRID, &TRIANGLES_ROOT).expect("hybrid PSO"),
            ];
            let mut gpu = Gpu::new(device);
            let upload = gpu.upload(&input);
            let inputs = gpu.buffer(D3D12_HEAP_TYPE_DEFAULT, IN, D3D12_RESOURCE_STATE_COPY_DEST);
            gpu.begin();
            unsafe {
                gpu.list.CopyBufferRegion(&inputs, 0, &upload, 0, IN);
                gpu.list.ResourceBarrier(&[crate::host::transition(
                    &inputs,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
            }
            gpu.run();
            let base = unsafe { inputs.GetGPUVirtualAddress() };
            let outputs = [0, 1].map(|_| gpu.buffer(D3D12_HEAP_TYPE_DEFAULT, total, D3D12_RESOURCE_STATE_COMMON));
            let readbacks = [0, 1].map(|_| gpu.buffer(D3D12_HEAP_TYPE_READBACK, total, D3D12_RESOURCE_STATE_COPY_DEST));
            let queries = 2 * 2 * (REPS + WARM);
            let stamps = gpu.buffer(D3D12_HEAP_TYPE_READBACK, 8 * queries as u64, D3D12_RESOURCE_STATE_COPY_DEST);
            let (heap, frequency) = unsafe {
                let mut heap: Option<ID3D12QueryHeap> = None;
                gpu.device
                    .CreateQueryHeap(
                        &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: queries as u32, NodeMask: 0 },
                        &mut heap,
                    )
                    .unwrap();
                (heap.unwrap(), gpu.queue.GetTimestampFrequency().unwrap() as f64)
            };
            for &(format, stride) in &cases {
                for transform in [0u32, 1] {
                    let constants = [
                        TRIANGLES_N,
                        0,
                        0,
                        1,
                        format,
                        stride,
                        VERTICES,
                        0,
                        2,
                        0,
                        transform,
                        0,
                        TRIANGLES_N.div_ceil(64) * 64,
                        0,
                        0,
                        0,
                    ];
                    gpu.begin();
                    unsafe {
                        for o in &outputs {
                            gpu.list.ResourceBarrier(&[crate::host::transition(
                                o,
                                D3D12_RESOURCE_STATE_COMMON,
                                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                            )]);
                        }
                        for rep in 0..REPS + WARM {
                            for s in [rep % 2, 1 - rep % 2] {
                                let q = (2 * (2 * rep + s)) as u32;
                                gpu.list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, q);
                                let out = outputs[s].GetGPUVirtualAddress();
                                gpu.dispatch(&shaders[s], &constants, base + VB, base + IB, base + TF, out);
                                gpu.list.ResourceBarrier(&[super::uav_barrier()]);
                                gpu.list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, q + 1);
                            }
                        }
                        gpu.list.ResolveQueryData(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, queries as u32, &stamps, 0);
                        for (o, r) in outputs.iter().zip(&readbacks) {
                            gpu.list.ResourceBarrier(&[crate::host::transition(
                                o,
                                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                D3D12_RESOURCE_STATE_COPY_SOURCE,
                            )]);
                            gpu.list.CopyBufferRegion(r, 0, o, 0, total);
                            gpu.list.ResourceBarrier(&[crate::host::transition(
                                o,
                                D3D12_RESOURCE_STATE_COPY_SOURCE,
                                D3D12_RESOURCE_STATE_COMMON,
                            )]);
                        }
                    }
                    gpu.run();
                    let t: Vec<u64> =
                        Gpu::read(&stamps, 8 * queries).chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
                    let median = |s: usize| {
                        let mut us: Vec<f64> = (WARM..REPS + WARM)
                            .map(|rep| {
                                let q = 2 * (2 * rep + s);
                                (t[q + 1] - t[q]) as f64 * 1e6 / frequency
                            })
                            .collect();
                        us.sort_by(f64::total_cmp);
                        (us[REPS / 2], us[0])
                    };
                    let ((p5, p5_min), (hy, hy_min)) = (median(0), median(1));
                    let same = Gpu::read(&readbacks[0], total as usize) == Gpu::read(&readbacks[1], total as usize);
                    eprintln!(
                        "triangles timing on {name}: format {format}, transform {transform}: P5 {p5:.1} us (min {p5_min:.1}), \
                         hybrid {hy:.1} us (min {hy_min:.1}), hybrid/P5 {:.3}, outputs identical {same}",
                        hy / p5
                    );
                    assert!(same, "{name}: format {format}, transform {transform}: the outputs differ");
                }
            }
        }
    }
}

#[cfg(test)]
mod give_sizes_barrier_tests {
    use super::PostCopyBarriers;

    #[test]
    fn empty_targets_produce_no_barriers() {
        let barriers = PostCopyBarriers::new(|| 0usize);
        assert!(barriers.as_slice().is_empty());
    }

    #[test]
    fn duplicate_keys_within_inline_capacity_preserve_order_and_evaluate_once() {
        let mut barriers = PostCopyBarriers::new(|| 0usize);
        let mut calls = 0usize;
        for key in [7usize, 3, 7, 9, 3, 7] {
            barriers.push(
                key,
                || {
                    calls += 1;
                    key * 10
                },
                || 0usize,
            );
        }
        assert_eq!(calls, 3);
        assert_eq!(barriers.as_slice(), [70, 30, 90]);
    }

    #[test]
    fn overflow_past_inline_capacity_deduplicates_preserving_order() {
        let mut barriers = PostCopyBarriers::new(|| 0usize);
        let mut calls = 0usize;
        for key in (0usize..256).chain((0usize..256).rev()) {
            barriers.push(
                key,
                || {
                    calls += 1;
                    key * 10
                },
                || 0usize,
            );
        }
        assert_eq!(calls, 256);
        let expected: Vec<usize> = (0..256).map(|k| k * 10).collect();
        assert_eq!(barriers.as_slice(), expected.as_slice());
    }
}
