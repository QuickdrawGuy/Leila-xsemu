use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{VIEW_TAG, View, view_at};
use crate::host::host;

mod bundles;
pub(crate) use bundles::{BundleRefs, ListBundles, Source, bind_or_wait, bundle_ready};
mod stripes;
use stripes::Stripes;

#[repr(align(64))]
struct MadeStripe(Mutex<()>);

const NULL_KIND_OTHER: u8 = 0;
const NULL_KIND_CBV: u8 = 1;
const NULL_KIND_BUF_SRV: u8 = 2;
const NULL_KIND_BUF_UAV: u8 = 3;
const NULL_KIND_DEFAULT_SRV: u8 = 4;
const NULL_KIND_BUF_UAV_RAW: u8 = 5;
const NULL_KIND_BUF_UAV_FLOAT: u8 = 6;

fn null_kind_for(view: &View) -> u8 {
    let is_buffer = |r: &usize| crate::resource::buffer_bytes(*r as crate::object::This).is_some();
    match view {
        View::Constant(..) => NULL_KIND_CBV,
        View::Placed(false, resource, _) if resource[0] == 1 => NULL_KIND_BUF_SRV,
        View::Shader(r, desc) if is_buffer(r) || desc.is_some_and(|d| d[1] == 1) => NULL_KIND_BUF_SRV,
        View::Placed(true, resource, _) if resource[0] == 1 => null_kind_buf_uav(view),
        View::Unordered(r, _, desc) if is_buffer(r) || desc.is_some_and(|d| d[1] == 1) => null_kind_buf_uav(view),
        _ => NULL_KIND_OTHER,
    }
}

fn null_kind_buf_uav(view: &View) -> u8 {
    if null_uav_buffer_raw(view) {
        NULL_KIND_BUF_UAV_RAW
    } else if null_uav_format(unordered_format(view)) == DXGI_FORMAT_R32_FLOAT {
        NULL_KIND_BUF_UAV_FLOAT
    } else {
        NULL_KIND_BUF_UAV
    }
}

pub(crate) struct HostHeap {
    pub(crate) heap: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    count: u32,
    dynamic: u32,
    dynamic_base: u32,
    pub(crate) copies: Option<std::sync::Arc<CopySource>>,
    sampler: bool,
    heap_view: ([std::sync::atomic::AtomicU64; 2], Mutex<bool>),
    pub(crate) root_heap: std::sync::OnceLock<crate::root_srv::Raw>,
    stripes: Stripes,
    made_locks: Box<[MadeStripe]>,
    made: Box<[std::sync::atomic::AtomicU64]>,
    ready: Box<[std::sync::atomic::AtomicU64]>,
    null_kind: Box<[std::sync::atomic::AtomicU8]>,
    kept: Vec<Mutex<Option<ID3D12Resource>>>,
    next: Mutex<(u32, Taken)>,
    free: std::sync::atomic::AtomicU32,
    too_long: std::sync::atomic::AtomicU32,
    strides: Option<(ID3D12Resource, u64, usize)>,
    strides_held: Box<[std::sync::atomic::AtomicU32]>,
    shifts: Option<(ID3D12Resource, u64, std::sync::Arc<Shifts>)>,
    strides_up: Option<std::sync::Arc<crate::cardtable::CardTable>>,
    _small_bar: Vec<crate::nvapi::SmallBarBytes>,
    buffers: Mutex<std::collections::BTreeSet<u32>>,
    is_buffer: Box<[std::sync::atomic::AtomicU64]>,
    buffer_held: Box<[std::sync::atomic::AtomicU64]>,
    changed: Mutex<std::collections::HashSet<u32>>,
    #[cfg(feature = "diagnostics")]
    null_why: Vec<std::sync::atomic::AtomicU8>,
}

const REMADE_AWAY: u64 = u32::MAX as u64;

fn stable_ready_key(view: &View, key: u64) -> u64 {
    match view {
        View::Sampler(_) | View::ConsoleSampler(_) | View::Shader(0, _) | View::Unordered(0, 0, _) => key,
        _ => 0,
    }
}

pub(crate) fn view_ready() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_VIEW_READY");
        tracing::info!(on, "views: ready keys for stable slots and shared locks for kept views (LEILA_VIEW_READY)");
        on
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum By {
    Write,
    Draw,
    Drain,
}

pub(crate) fn is_texture_view(view: &View) -> bool {
    match view {
        View::Placed(false, resource, _) => resource[0] != 1,
        View::Shader(r, _) => crate::resource::buffer_bytes(*r as crate::object::This).is_none(),
        _ => false,
    }
}

pub(crate) static REFUSED_VIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn device_removed() -> Option<String> {
    let host = host()?;
    let reason = unsafe { host.device.GetDeviceRemovedReason() };
    reason.err().map(|e| e.to_string())
}

pub(crate) static PLACED_TEXTURE_SLOTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static OBJECT_TEXTURE_SLOTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) static FREED_SLOTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[inline(always)]
fn count_texture_slot(view: Option<&View>) {
    #[cfg(feature = "diagnostics")]
    match view {
        Some(View::Placed(false, resource, _)) if resource[0] != 1 => {
            PLACED_TEXTURE_SLOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Some(View::Shader(r, _)) if crate::resource::buffer_bytes(*r as crate::object::This).is_none() => {
            OBJECT_TEXTURE_SLOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        _ => {}
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = view;
}

#[inline(always)]
fn count_freed_slot(freed: &[std::sync::atomic::AtomicU64; 2], held_buffer_view: bool) {
    #[cfg(feature = "diagnostics")]
    {
        freed[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if held_buffer_view {
            freed[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (freed, held_buffer_view);
}

#[inline(always)]
fn count_refused_view(refused: &std::sync::atomic::AtomicU64) {
    #[cfg(feature = "diagnostics")]
    refused.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = refused;
}

fn view_stride(view: &View) -> Option<u32> {
    let (stride, raw, format) = view_elements(view)?;
    Some(if stride > 0 {
        stride
    } else if raw {
        1
    } else {
        crate::resource::element(format).map_or(0, |(bytes, _)| bytes as u32)
    })
}

fn view_kind(view: &View) -> u32 {
    use leila_shader::emit::{VIEW_INTEGER, VIEW_SIGNED};
    match view_elements(view) {
        Some((0, false, 3 | 7 | 12 | 17 | 25 | 30 | 36 | 42 | 50 | 57 | 62)) => VIEW_INTEGER,
        Some((0, false, 4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64)) => VIEW_INTEGER | VIEW_SIGNED,
        _ => 0,
    }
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

fn portable_views_requested(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

fn large_view_heap_allowed(amd: bool, portable_switch: Option<&str>, missing_wide_variants: usize) -> bool {
    missing_wide_variants == 0 && !(amd && portable_views_requested(portable_switch))
}

pub(crate) fn probe_view_limit() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Some(host) = host() else { return };
        let fits = |count: u32| {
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
        let missing_wide_variants = crate::shader_replace::missing_wide_variants();
        let portable_switch = std::env::var("LEILA_AMD_PORTABLE_VIEWS").ok();
        let allow_large = large_view_heap_allowed(host.is_amd(), portable_switch.as_deref(), missing_wide_variants);
        let views = if allow_large && fits(UNCAPPED_VIEWS) {
            UNCAPPED_VIEWS
        } else {
            PORTABLE_VIEWS
        };
        tracing::info!(
            views,
            missing_wide_variants,
            "host view heaps: hold {views} views, view indices are clamped to the null slot at the end from the first \
             shader on"
        );
        leila_shader::emit::set_view_heap_limit(views - 1);
        let end = title_end(views);
        tracing::debug!(
            title_slots = end,
            "descriptor tables as lists of view slots: the title's slots end at {end}, a null slot; {SINGLES} single \
             slots and {STAGED} staged views follow"
        );
        leila_shader::emit::set_view_title_limit(end);
    });
}

const SINGLES: u32 = 1 << 17;

const STAGED: u32 = 1 << 18;

fn visible_slot(slot: u32, count: u32, dynamic_base: u32) -> bool {
    slot < count || (dynamic_base..dynamic_base + SINGLES + STAGED).contains(&slot)
}

#[test]
fn direct_missing_and_out_of_heap_slots_fall_back() {
    assert!(visible_slot(7, 8, 16));
    for slot in [8, 15, 16 + SINGLES + STAGED, u32::MAX] {
        assert!(!visible_slot(slot, 8, 16));
    }
    for slot in [16, 16 + SINGLES, 15 + SINGLES + STAGED] {
        assert!(visible_slot(slot, 8, 16));
    }
}

pub(super) fn title_end(size: u32) -> u32 {
    size.saturating_sub(2 + SINGLES + STAGED)
}

#[cfg(feature = "diagnostics")]
pub(crate) static DEVICE_WRITES: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

const SAMPLERS: u32 = 2048;

fn fill_block(sampler: bool) -> u32 {
    if sampler { SAMPLERS } else { 1 << 16 }
}

pub(crate) struct CopySource {
    contents: Box<[Mutex<Option<Source>>]>,
    ring: std::sync::Arc<Mutex<bundles::Ring>>,
    _heap: ID3D12DescriptorHeap,
    start: usize,
    base: u32,
    step: u32,
}

impl CopySource {
    fn new(base: u32, step: u32, size: u32) -> Option<std::sync::Arc<Self>> {
        let host = host()?;
        let first = base + 1 + SINGLES + bundles::STAGING;
        let ring = bundles::Ring::new(first, size.checked_sub(1 + first)?);
        let count = first - base;
        let heap: ID3D12DescriptorHeap = unsafe {
            host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: count,
                ..Default::default()
            }).ok()?
        };
        let start = unsafe { heap.GetCPUDescriptorHandleForHeapStart() }.ptr;
        let source = Self {
            _heap: heap, start, base, step,
            contents: (0..count).map(|_| Default::default()).collect(),
            ring,
        };
        null_view(source.at(base)?);
        *source.contents[0].lock().unwrap() = Some(Source::NullTexture);
        Some(std::sync::Arc::new(source))
    }

    pub(super) fn at(&self, slot: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        let i = slot.checked_sub(self.base)?;
        ((i as usize) < self.contents.len()).then(|| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.start + i as usize * self.step as usize,
        })
    }

    pub(super) fn publish(&self, slot: u32, dest: D3D12_CPU_DESCRIPTOR_HANDLE, content: Option<Source>) {
        self.copy(slot, dest);
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let key = content.unwrap_or_else(|| Source::Publication(NEXT.fetch_add(1, Relaxed)));
        *self.contents[(slot - self.base) as usize].lock().unwrap_or_else(|e| e.into_inner()) = Some(key);
    }

    fn copy(&self, slot: u32, dest: D3D12_CPU_DESCRIPTOR_HANDLE) {
        let src = self.at(slot).expect("retained view descriptor");
        unsafe {
            host().expect("live heap").device.CopyDescriptorsSimple(
                1, dest, src, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            );
        }
    }
}

impl HostHeap {
    fn writing(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        self.copies.as_ref().and_then(|c| c.at(index)).unwrap_or_else(|| self.cpu(index))
    }

    fn publish(&self, index: u32, content: Option<Source>) {
        if let Some(c) = &self.copies && c.at(index).is_some() {
            c.publish(index, self.cpu(index), content);
        }
    }

    pub(crate) fn new(sampler: bool, count: u32) -> Option<Self> {
        let host = host()?;
        let kind = if sampler {
            D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER
        } else {
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV
        };
        let make = |count: u32| -> windows::core::Result<ID3D12DescriptorHeap> {
            if !sampler {
                host.log_video_memory(&format!("right before a view heap of {count} is made"));
            }
            let heap = unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: kind,
                        NumDescriptors: count,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
            };
            if !sampler {
                host.log_video_memory("right after that view heap is made");
            }
            heap
        };
        let extra = if sampler { 0 } else { 1 + SINGLES + STAGED };
        if !sampler {
            probe_view_limit();
        }
        let null = if sampler {
            0
        } else {
            leila_shader::emit::view_heap_limit()
        };
        let (heap, count, size) = if sampler {
            let size = count.max(SAMPLERS);
            match make(size) {
                Ok(heap) => (heap, count, size),
                Err(e) => {
                    tracing::warn!(error = %e, count, sampler, "host descriptor heap: not made");
                    return None;
                }
            }
        } else if null == 0 {
            match make(count + extra) {
                Ok(heap) => (heap, count, count + extra),
                Err(e) => {
                    tracing::warn!(error = %e, count, sampler, "host descriptor heap: not made");
                    return None;
                }
            }
        } else {
            let size = null + 1;
            let end = title_end(size);
            if count > end {
                tracing::warn!(count, end, "host view heap: title slots past {end} read a null slot");
            }
            let fitted = count.min(end);
            match make(size) {
                Ok(heap) => (heap, fitted, size),
                Err(e) => {
                    tracing::warn!(error = %e, count, size, "host view heap: not made");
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
        tracing::debug!(count, sampler, "host descriptor heap: made");
        let gpu = unsafe { heap.GetGPUDescriptorHandleForHeapStart().ptr };
        GPU_RANGES.lock().unwrap_or_else(|e| e.into_inner()).push((
            gpu,
            u64::from(size) * u64::from(step),
            u64::from(step),
            sampler,
        ));
        let beside = (!sampler && null != 0)
            .then(|| {
                crate::cardwindow::reserve(host);
                crate::cardrest::tables(host, size)
            })
            .flatten();
        let mut small_bar = Vec::new();
        let mut table = |what: &'static str| {
            (!sampler)
                .then(|| {
                    let bytes = u64::from(leila_shader::emit::SLOT_STRIDES_COUNT) * 4;
                    let made = host.card_mapped_buffer(crate::hostmem::Pool::Bind, bytes);
                    let (buffer, data) = match made {
                        Some(made) => {
                            if host.card_maps_small() {
                                small_bar.push(crate::nvapi::SmallBarBytes(bytes));
                            }
                            made
                        }
                        None => host.upload_buffer(crate::hostmem::Pool::Bind, bytes)?,
                    };
                    let gpu = unsafe {
                        std::ptr::write_bytes(data, 0, bytes as usize);
                        buffer.GetGPUVirtualAddress()
                    };
                    crate::host::name(&buffer, || what.to_owned());
                    Some((buffer, gpu, data as usize))
                })
                .flatten()
        };
        let apart = beside.is_none();
        let (strides, shifts) = match beside {
            Some([strides, shifts]) => (Some(strides), Some(shifts)),
            None => (table("element strides by view heap slot"), table("raw view shifts by view heap slot")),
        };
        let up = |table: &Option<(ID3D12Resource, u64, usize)>, what: &str| {
            let bytes = u64::from(leila_shader::emit::SLOT_STRIDES_COUNT) * 4;
            table.as_ref().filter(|_| apart).and_then(|(source, ..)| crate::cardtable::make(host, source, bytes, what))
        };
        let strides_up = up(&strides, "element strides by view heap slot");
        let shifts_up = up(&shifts, "raw view shifts by view heap slot");
        let shifts = shifts.map(|(buffer, gpu, data)| {
            let slots = if apart { leila_shader::emit::SLOT_STRIDES_COUNT } else { size };
            let mut shifts = Shifts::new(data as *mut u32, slots);
            shifts.up = shifts_up;
            (buffer, gpu, std::sync::Arc::new(shifts))
        });
        let (dynamic, dynamic_base) = if sampler {
            (0, count)
        } else {
            let end = if null == 0 { count } else { title_end(size) };
            (SINGLES, end + 1)
        };
        let slots_end = if sampler { count } else { dynamic_base + SINGLES + STAGED };
        let fixed = if cfg!(feature = "diagnostics") && leila_shader::emit::loop_report() { 2 } else { 1 };
        let mode = std::env::var("LEILA_DESCRIPTOR_STRIPES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let stripes = Stripes::new(count as usize, mode);
        let h = HostHeap {
            heap,
            cpu,
            gpu,
            step,
            count,
            dynamic,
            dynamic_base,
            copies: if !sampler && leila_shader::emit::promote::bundle_enabled() {
                CopySource::new(dynamic_base - 1, step, size)
            } else { None },
            sampler,
            heap_view: Default::default(),
            root_heap: Default::default(),
            made_locks: (0..stripes.len()).map(|_| MadeStripe(Mutex::new(()))).collect(),
            stripes,
            made: (0..count as usize)
                .map(|_| std::sync::atomic::AtomicU64::new(0))
                .collect(),
            ready: (0..count as usize)
                .map(|_| std::sync::atomic::AtomicU64::new(0))
                .collect(),
            null_kind: (0..count as usize)
                .map(|_| std::sync::atomic::AtomicU8::new(if sampler { NULL_KIND_OTHER } else { NULL_KIND_DEFAULT_SRV }))
                .collect(),
            kept: (0..slots_end).map(|_| Mutex::new(None)).collect(),
            next: Mutex::new((0, Taken::new(dynamic, fixed))),
            free: std::sync::atomic::AtomicU32::new(dynamic.saturating_sub(fixed)),
            too_long: std::sync::atomic::AtomicU32::new(u32::MAX),
            strides_held: if strides.is_some() && crate::perf_flags::opt_view_mirror() {
                let len = (count as usize).min(leila_shader::emit::SLOT_STRIDES_COUNT as usize);
                (0..len).map(|_| std::sync::atomic::AtomicU32::new(0)).collect()
            } else {
                Box::new([])
            },
            strides,
            shifts,
            strides_up,
            _small_bar: small_bar,
            buffers: Mutex::default(),
            is_buffer: (0..(count as usize).div_ceil(64))
                .map(|_| std::sync::atomic::AtomicU64::new(0))
                .collect(),
            buffer_held: (0..if sampler { 0 } else { (count as usize).div_ceil(64) })
                .map(|_| std::sync::atomic::AtomicU64::new(0))
                .collect(),
            changed: Mutex::default(),
            #[cfg(feature = "diagnostics")]
            null_why: (0..if sampler { 0 } else { slots_end })
                .map(|_| std::sync::atomic::AtomicU8::new(0))
                .collect(),
        };
        let started = std::time::Instant::now();
        if let Err(e) = h.fill_null(kind, null_fill_count(sampler, count, size)) {
            tracing::warn!(error = %e, "host descriptor heap: its slots not made null");
        }
        tracing::debug!(ms = started.elapsed().as_millis(), "host descriptor heap: its slots made null");
        if !sampler {
            let shifts = h.shifts.as_ref().map(|s| s.2.clone());
            let staging = if h.copies.is_some() { bundles::STAGING } else { STAGED };
            super::stage::use_region(&h.heap, h.cpu, h.step, dynamic_base + SINGLES, staging, shifts, h.copies.clone());
            #[cfg(feature = "diagnostics")]
            crate::shows::heap(h.cpu, h.step, [dynamic_base, dynamic_base + SINGLES, slots_end]);
            #[cfg(feature = "diagnostics")]
            crate::loopreport::show(&h, dynamic_base);
        }
        Some(h)
    }

    fn fill_null(&self, kind: D3D12_DESCRIPTOR_HEAP_TYPE, total: u32) -> windows::core::Result<()> {
        let block_size = fill_block(self.sampler).min(null_fill_block_size(total));
        if block_size == 0 {
            return Ok(());
        }
        let Some(host) = host() else { return Ok(()) };
        unsafe {
            let block_heap: ID3D12DescriptorHeap =
                host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: block_size,
                    ..Default::default()
                })?;
            let start = block_heap.GetCPUDescriptorHandleForHeapStart();
            let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: start.ptr + (i * self.step) as usize,
            };
            if self.sampler {
                null_sampler(start);
            } else {
                null_view(start);
            }
            let mut filled = 1;
            while filled < block_size {
                let n = filled.min(block_size - filled);
                host.device.CopyDescriptorsSimple(n, at(filled), start, kind);
                filled += n;
            }
            let mut done = 0;
            while done < total {
                let n = block_size.min(total - done);
                host.device.CopyDescriptorsSimple(n, self.cpu(done), start, kind);
                done += n;
            }
        }
        Ok(())
    }

    fn null_sampler(&self, index: u32) {
        null_sampler(self.cpu(index));
    }
}

fn null_fill_count(sampler: bool, count: u32, size: u32) -> u32 {
    if sampler { count.min(size) } else { size }
}

fn null_fill_block_size(total: u32) -> u32 {
    total.min(1 << 16)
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

#[cfg(feature = "diagnostics")]
pub(crate) mod drawstat {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    pub(crate) const TABLES: usize = 0;
    pub(crate) const TABLES_T: usize = 1;
    pub(crate) const LOOKED: usize = 2;
    pub(crate) const MADE: usize = 3;
    pub(crate) const MADE_BUFFERS: usize = 4;
    pub(crate) const MADE_T: usize = 5;
    pub(crate) const LOCK_WAITS: usize = 6;
    pub(crate) const LOCK_T: usize = 7;
    pub(crate) const READABLE: usize = 8;
    pub(crate) const READABLE_T: usize = 9;
    pub(crate) const BUFFER_OWNED: usize = 10;
    pub(crate) const BUFFER_REFRESH: usize = 11;
    pub(crate) const BUFFER_NONE: usize = 12;
    pub(crate) const TEXTURE: usize = 13;
    pub(crate) const TEXTURE_UNORDERED: usize = 15;
    pub(crate) const OTHER: usize = 16;
    pub(crate) const FIND_ROOT_SRV: usize = 17;
    pub(crate) const SLOTS_ROOT_UAVS: usize = 18;
    pub(crate) const LIST_BINDS: usize = 19;
    pub(crate) const LIST_T: usize = 20;
    pub(crate) const LIST_NONE: usize = 21;
    pub(crate) const LIST_DROPPED: usize = 22;
    pub(crate) const LIST_TABLES: usize = 23;
    pub(crate) const LIST_STAGED: usize = 24;
    pub(crate) const LIST_CONSTANT: usize = 25;
    pub(crate) const LIST_SINGLE: usize = 26;
    pub(crate) const LIST_NULL: usize = 27;
    pub(crate) const LIST_ELSEWHERE: usize = 28;
    pub(crate) const LIST_SINGLES: usize = 29;
    pub(crate) const FINDS: usize = 30;
    pub(crate) const FIND_KINDS: usize = 8;
    pub(crate) const RESOLVED_STAGED: usize = 38;
    pub(crate) const RESOLVED_MEMO: usize = 39;
    pub(crate) const CHECK_COMPARED: usize = 40;
    pub(crate) const CHECK_DIFFERENT: usize = 41;
    pub(crate) const CHECK_DIFFERENT_TOLD: usize = 42;
    pub(crate) const TEXTURE_RESOLVED: usize = 43;
    pub(crate) const TEXTURE_CHECK_COMPARED: usize = 44;
    pub(crate) const TEXTURE_CHECK_DIFFERENT: usize = 45;
    pub(crate) const TARGETS_NOTED: usize = 46;
    pub(crate) const TARGETS_SKIPPED: usize = 47;
    pub(crate) const TARGETS_COMPARED: usize = 48;
    pub(crate) const TARGETS_DIFFERENT: usize = 49;
    pub(crate) const REFRESHES: usize = 53;
    pub(crate) const COPIES_HELD: usize = 54;
    pub(crate) const COPIES_HELD_AGAIN: usize = 55;
    pub(crate) const REPEAT_COMPARED: usize = 56;
    pub(crate) const REPEAT_DIFFERENT: usize = 57;
    pub(crate) const SIGHTS: usize = 58;
    pub(crate) const CONSTANTS_OFF_256: usize = 64;
    pub(crate) const CONSTANTS_NOT_VIEWED: usize = 65;
    pub(crate) const CONSTANTS_FILLED: usize = 66;
    pub(crate) const CONSTANTS_MADE: usize = 67;
    pub(crate) const CONSTANTS_OTHER_RECORD: usize = 68;
    pub(crate) const CONSTANTS_OTHER_KIND: usize = 69;
    pub(crate) const CONSTANTS_NULL: usize = 70;
    pub(crate) const OWNED_FIRST: usize = 71;
    pub(crate) const OWNED_AGAIN: usize = 72;
    pub(crate) const OWNED_OBJECT: usize = 73;
    pub(crate) const UNORDERED_DECLARED: usize = 74;
    pub(crate) const RESOLVED_FED: usize = 75;
    pub(crate) const TEXTURE_KEPT: usize = 76;
    const N: usize = 77;

    static TOTAL: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
    static FEWEST_FREE: AtomicU64 = AtomicU64::new(u64::MAX);
    thread_local! {
        static LOCAL: [Cell<u64>; N] = const { [const { Cell::new(0) }; N] };
    }
    static BASE: std::sync::OnceLock<(std::time::Instant, u64)> = std::sync::OnceLock::new();

    pub(crate) fn ticks() -> u64 {
        #[allow(unused_unsafe)]
        unsafe {
            core::arch::x86_64::_rdtsc()
        }
    }

    pub(crate) fn add(what: usize, n: u64) {
        LOCAL.with(|l| l[what].set(l[what].get() + n));
    }

    pub(crate) fn free_left(free: u32) {
        FEWEST_FREE.fetch_min(u64::from(free), Relaxed);
    }

    pub(crate) struct Span(usize, usize, u64);

    pub(crate) fn span(count: usize, time: usize) -> Span {
        Span(count, time, ticks())
    }

    impl Drop for Span {
        fn drop(&mut self) {
            let t = ticks().wrapping_sub(self.2);
            add(self.0, 1);
            add(self.1, t);
            if self.0 == TABLES && LOCAL.with(|l| l[TABLES].get()) >= 256 {
                flush();
            }
        }
    }

    fn flush() {
        BASE.get_or_init(|| (std::time::Instant::now(), ticks()));
        LOCAL.with(|l| {
            for (cell, total) in l.iter().zip(&TOTAL) {
                let n = cell.replace(0);
                if n != 0 {
                    total.fetch_add(n, Relaxed);
                }
            }
        });
    }

    pub(crate) fn line(frames: f64) {
        let v: Vec<f64> = TOTAL.iter().map(|c| c.swap(0, Relaxed) as f64 / frames).collect();
        let per_tick = BASE.get().map_or(0.0, |(at, t)| {
            let ticks = ticks().wrapping_sub(*t).max(1) as f64;
            at.elapsed().as_secs_f64() * 1e3 / ticks
        });
        let ms = |i: usize| v[i] * per_tick;
        tracing::debug!(
            "  views for draws per frame, all recording threads: {:.0} binds' tables {:.1} ms; {:.0} entries looked at in the title's slots, {:.0} of them made anew ({:.0} buffer views, {:.1} ms), {:.0} waits for the heap's lock {:.1} ms; {:.0} asks that a view's memory be readable {:.1} ms: buffer views of memory the layer owns {:.0}, with a refresh step {:.0}, with no host copy {:.0}, texture views {:.0}, unordered texture views {:.0}, others {:.0}",
            v[TABLES],
            ms(TABLES_T),
            v[LOOKED],
            v[MADE],
            v[MADE_BUFFERS],
            ms(MADE_T),
            v[LOCK_WAITS],
            ms(LOCK_T),
            v[READABLE],
            ms(READABLE_T),
            v[BUFFER_OWNED],
            v[BUFFER_REFRESH],
            v[BUFFER_NONE],
            v[TEXTURE],
            v[TEXTURE_UNORDERED],
            v[OTHER],
        );
        tracing::debug!(
            "  texture reads on the bind path per frame: {:.0} with their host side found; {:.0} asks answered by a \
             staged view's kept texture; check: {:.0} kept textures \
             compared with what a use finds now, {:.1} different; targets noted as used at {:.0} draws, not at {:.0} \
             (their list's last uses unchanged); check: {:.0} compared, {:.1} different",
            v[TEXTURE_RESOLVED],
            v[TEXTURE_KEPT],
            v[TEXTURE_CHECK_COMPARED],
            v[TEXTURE_CHECK_DIFFERENT],
            v[TARGETS_NOTED],
            v[TARGETS_SKIPPED],
            v[TARGETS_COMPARED],
            v[TARGETS_DIFFERENT],
        );
        let fewest = match FEWEST_FREE.swap(u64::MAX, Relaxed) {
            u64::MAX => "none were taken".to_owned(),
            free => format!("the fewest free were {free}"),
        };
        tracing::debug!(
            "  dynamic slots taken per frame: {:.0} by the one-view tables of root UAVs; since the last report {fewest}",
            v[SLOTS_ROOT_UAVS],
        );
        tracing::debug!(
            "  descriptor tables as lists of view slots per frame: {:.0} stage binds through lists {:.1} ms, {:.0} binds of \
             stages that name table entries and read none through lists, {:.0} binds dropped (a table nothing described, \
             no scratch memory or single slot); {:.0} view tables bound at them; entries built or walked again: {:.0} \
             staged views, {:.0} constant views, {:.0} other single slots, {:.0} null ({:.0} staged views of a view heap \
             without the staged region); {:.0} single slots taken",
            v[LIST_BINDS],
            ms(LIST_T),
            v[LIST_NONE],
            v[LIST_DROPPED],
            v[LIST_TABLES],
            v[LIST_STAGED],
            v[LIST_CONSTANT],
            v[LIST_SINGLE],
            v[LIST_NULL],
            v[LIST_ELSEWHERE],
            v[LIST_SINGLES],
        );
        crate::tablefill::line(frames);
        tracing::debug!(
            "  tables' constant views per frame: {:.0} entries built or walked again; {:.0} with no address or no bytes, read as zeros; \
             {:.0} read by a raw view made at a single slot ({:.0} of them filled into scratch memory at submission, the \
             rest read in a copy on the card), the others in the heap view by offset, {:.0} of those not on 256 bytes; \
             {:.0} in the fed heap that the heap view does not show or off 16 bytes; entries named as constants with \
             another view's record {:.1}, constant views in the heap view named as another kind {:.1}",
            v[LIST_CONSTANT],
            v[CONSTANTS_NULL],
            v[CONSTANTS_MADE],
            v[CONSTANTS_FILLED],
            v[CONSTANTS_OFF_256],
            v[CONSTANTS_NOT_VIEWED],
            v[CONSTANTS_OTHER_RECORD],
            v[CONSTANTS_OTHER_KIND],
        );
        let finds = &v[FINDS..FINDS + FIND_KINDS];
        tracing::debug!(
            "  host copies by address on the bind path per frame: {:.0} answered by a staged view's resolved copy, {:.0} by \
             a draw state's memo, {:.0} by the fed heap's one copy; {:.0} asked of the copies' table (vertex buffers {:.0}, index \
             buffers {:.0}, root constant views {:.0}, root shader resource views {:.0}, root view biases {:.0}, tables' \
             constant views {:.0}, indirect \
             arguments and counts {:.0}, tables' buffer views resolved again {:.0} and buffer views staged {:.0}, one to \
             three finds each); check: {:.0} compared, {:.1} different with no change told \
             since the answer's stamp that meets it, {:.1} different after such a change",
            v[RESOLVED_STAGED],
            v[RESOLVED_MEMO],
            v[RESOLVED_FED],
            finds.iter().sum::<f64>() + v[FIND_ROOT_SRV],
            finds[0],
            finds[1],
            finds[2],
            v[FIND_ROOT_SRV],
            finds[3],
            finds[4],
            finds[5],
            finds[6],
            finds[7],
            v[CHECK_COMPARED],
            v[CHECK_DIFFERENT],
            v[CHECK_DIFFERENT_TOLD],
        );
        let sights = &v[SIGHTS..SIGHTS + 6];
        tracing::debug!(
            "  views at a bind per frame (staged entries of tables' lists): {:.0} answered by the kept views' table, {:.0} \
             by the slot their record carried, {:.0} by the fallback (the thread's views of per-frame memory made at a \
             bind, views of placed memory kept by address), {:.0} made now; {:.0} first sights in their list, {:.0} \
             repeat sights; refresh steps asked {:.0} (asked again after the list's refreshes are emptied); asks for a \
             buffer view of \
             memory the layer owns (a table's entry once per list and view) {:.0} with the list's hold of their copy \
             new, {:.0} with it held already, {:.0} of them reads of a buffer object's copy (a table's entry again \
             after a write lock on an object opens); {:.0} unordered views through a copy whose writes do not stay \
             (asked at every use); host copies held by lists (every asker) {:.0} first, \
             {:.0} again; check: {:.0} entries named with no more work compared, {:.1} \
             whose refresh, copy hold or open-lock note the list did not have",
            sights[0],
            sights[1],
            sights[2],
            sights[3],
            sights[4],
            sights[5],
            v[REFRESHES],
            v[OWNED_FIRST],
            v[OWNED_AGAIN],
            v[OWNED_OBJECT],
            v[UNORDERED_DECLARED],
            v[COPIES_HELD],
            v[COPIES_HELD_AGAIN],
            v[REPEAT_COMPARED],
            v[REPEAT_DIFFERENT],
        );
        let [highest, past] = super::DEVICE_WRITES.each_ref().map(|c| c.load(Relaxed));
        tracing::debug!(
            "  title slots device calls wrote, since the start: the highest {} (the host's title slots end at {}), {past} writes at or past that end",
            highest.saturating_sub(1),
            leila_shader::emit::view_title_limit(),
        );
    }
}

struct Taken {
    words: Box<[u64]>,
    len: usize,
}

impl Taken {
    fn new(len: u32, taken: u32) -> Self {
        let len = len as usize;
        let mut words = vec![0u64; len.div_ceil(64)].into_boxed_slice();
        let taken = (taken as usize).min(len);
        for at in 0..taken {
            words[at >> 6] |= 1u64 << (at & 63);
        }
        if len % 64 != 0
            && let Some(last) = words.last_mut()
        {
            *last |= !0u64 << (len % 64);
        }
        Self { words, len }
    }

    #[inline]
    fn is_taken(&self, at: usize) -> bool {
        at < self.len && (self.words[at >> 6] >> (at & 63)) & 1 != 0
    }

    #[inline]
    fn set_taken(&mut self, at: usize, taken: bool) {
        if at >= self.len {
            return;
        }
        let word = &mut self.words[at >> 6];
        let bit = 1u64 << (at & 63);
        if taken {
            *word |= bit;
        } else {
            *word &= !bit;
        }
    }

    fn take(&mut self, first: usize, n: usize) {
        for at in first..first + n {
            self.set_taken(at, true);
        }
    }

    fn free_run(&self, next: usize, n: usize) -> Option<usize> {
        let len = self.len;
        if n == 0 || n > len {
            return None;
        }
        let next = next.min(len);
        if let Some(first) = self.fit(next, len, n) {
            return Some(first);
        }
        if next == 0 {
            return None;
        }
        let back = (next + n - 1).min(len);
        self.fit(0, back, n)
    }

    fn fit(&self, start: usize, end: usize, n: usize) -> Option<usize> {
        if end < start || end - start < n {
            return None;
        }
        let mut pos = start;
        let mut run = 0usize;
        while pos < end {
            let word_at = pos >> 6;
            let bit = pos & 63;
            let take = (64 - bit).min(end - pos);
            let mask = if take == 64 { u64::MAX } else { (1u64 << take) - 1 };
            let mut word = (self.words[word_at] >> bit) & mask;
            let mut off = 0usize;
            while off < take {
                if word == 0 {
                    let free = take - off;
                    if run + free >= n {
                        return Some(pos + off - run);
                    }
                    run += free;
                    break;
                }
                let free = word.trailing_zeros() as usize;
                if free > 0 {
                    if run + free >= n {
                        return Some(pos + off - run);
                    }
                    off += free;
                    word >>= free;
                }
                let taken = word.trailing_ones() as usize;
                run = 0;
                off += taken;
                if taken == 64 {
                    break;
                }
                word >>= taken;
            }
            pos += take;
        }
        None
    }
}

impl HostHeap {
    pub(crate) fn dynamic(&self, n: u32) -> Option<u32> {
        let _zone = leila_tracy::zone_fine!("tables: take dynamic slots");
        if self.sampler || n == 0 || n > self.dynamic {
            return None;
        }
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::DynamicAsked, 1);
        let mut guard = self.next.lock().unwrap_or_else(|e| e.into_inner());
        let (next, taken) = &mut *guard;
        let enough = self.free.load(std::sync::atomic::Ordering::Relaxed) >= n
            && n < self.too_long.load(std::sync::atomic::Ordering::Relaxed);
        let n = n as usize;
        let found = if enough { taken.free_run(*next as usize, n) } else { None };
        let Some(first) = found else {
            if enough {
                self.too_long.fetch_min(n as u32, std::sync::atomic::Ordering::Relaxed);
            }
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(n, "dynamic descriptor slots: no free run, what asked for it is not made"));
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                add(C::DynamicRefused, 1);
                add(C::DynamicNs, started.elapsed().as_nanos() as u64);
            }
            return None;
        };
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::DynamicNs, started.elapsed().as_nanos() as u64);
        taken.take(first, n);
        self.free.fetch_sub(n as u32, std::sync::atomic::Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        drawstat::free_left(self.free.load(std::sync::atomic::Ordering::Relaxed));
        *next = ((first + n) % self.dynamic as usize) as u32;
        Some(self.dynamic_base + first as u32)
    }

    pub(crate) fn heap_view(&self, address: u64, size: u32) -> Option<u32> {
        use std::sync::atomic::Ordering::{Acquire, Release};
        let (range, tried) = &self.heap_view;
        let within = |start: u64, end: u64| {
            (address >= start && address + u64::from(size) <= end && (address - start).is_multiple_of(16))
                .then(|| ((address - start) / 16) as u32)
        };
        let end = range[1].load(Acquire);
        let start = range[0].load(Acquire);
        if end != 0 {
            return within(start, end);
        }
        if start == u64::MAX {
            return None;
        }
        if self.sampler || self.dynamic == 0 {
            return None;
        }
        if self.dynamic_base != leila_shader::emit::heap_view_slot() {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::warn!(
                    "heap view: none in a view heap whose first dynamic slot {} is not the slot shaders read it at ({}), \
                     its tables' constants are read through views made at each bind",
                    self.dynamic_base,
                    leila_shader::emit::heap_view_slot()
                );
            });
            return None;
        }
        let mut tried = tried.lock().unwrap_or_else(|e| e.into_inner());
        if *tried {
            let (end, start) = (range[1].load(Acquire), range[0].load(Acquire));
            return if end != 0 { within(start, end) } else { None };
        }
        let Some((buffer, from, len)) = crate::heapfeed::card_buffer() else {
            return None;
        };
        *tried = true;
        let len = len.min(leila_shader::emit::CONSTANTS_REACH);
        if let Some(raw) = self.raw_at(self.dynamic_base, &buffer, 0, len) {
            let _ = self.root_heap.set(raw);
        }
        tracing::debug!(
            "heap view: a raw view of {from:#x}+{len:#x} of the title's graphics heap fed in the card's memory at \
             view heap slot {}; tables' constants there are read through it by offset",
            self.dynamic_base
        );
        range[0].store(from, Release);
        range[1].store(from + len, Release);
        within(from, from + len)
    }

    pub(crate) fn title_null(&self) -> u32 {
        self.dynamic_base - 1
    }

    pub(crate) fn count(&self) -> u32 {
        self.count
    }

    #[cfg(test)]
    pub(crate) fn test_store(&self, which: usize, value: u32) -> u32 {
        let strides = self.strides.as_ref().expect("a table").2 as *mut u32;
        let table = [strides, self.shifts.as_ref().expect("a table").2.card][which];
        let last = leila_shader::emit::view_heap_limit();
        for slot in [0, 777, last] {
            unsafe { table.add(slot as usize).write_volatile(value + which as u32) };
        }
        last
    }

    pub(crate) fn strides_gpu(&self) -> Option<u64> {
        self.strides_up.as_ref().map(|t| unsafe { t.card.GetGPUVirtualAddress() }).or(self.strides.as_ref().map(|s| s.1))
    }

    pub(crate) fn shifts_gpu(&self) -> Option<u64> {
        let up = self.shifts.as_ref().and_then(|s| s.2.up.as_ref());
        up.map(|t| unsafe { t.card.GetGPUVirtualAddress() }).or(self.shifts.as_ref().map(|s| s.1))
    }

    pub(crate) fn shifts_buffer(&self) -> Option<&ID3D12Resource> {
        self.shifts.as_ref().map(|s| s.2.up.as_ref().map_or(&s.0, |t| &t.card))
    }

    pub(crate) fn set_shift(&self, index: u32, shift: u32) {
        write_shift(self.shifts.as_ref().map(|s| &*s.2), index, shift);
    }

    pub(crate) fn shift_held(&self, index: u32) -> u32 {
        self.shifts.as_ref().and_then(|s| s.2.held.get(index as usize))
            .map_or(0, |held| u32::from(held.load(std::sync::atomic::Ordering::Relaxed)))
    }

    pub(crate) fn strides_buffer(&self) -> Option<&ID3D12Resource> {
        self.strides_up.as_ref().map(|t| &t.card).or(self.strides.as_ref().map(|s| &s.0))
    }

    pub(crate) fn cbv_write_fast(&self, index: u32, handle: u64, view: &View, write: impl FnOnce()) -> bool {
        use std::sync::atomic::Ordering::{Acquire, Relaxed};
        if cfg!(feature = "diagnostics")
            || index >= self.count
            || self.sampler
            || !crate::perf_flags::opt_desc_cbv()
            || !crate::perf_flags::opt_view_mirror()
        {
            return false;
        }
        let _stripe = self.made_locks[self.stripes.at(index)].0.lock().unwrap_or_else(|e| e.into_inner());
        let word = (index as usize) >> 6;
        let bit = 1u64 << (index & 63);
        let ok = cbv_fast_state(
            self.made[index as usize].load(Relaxed),
            self.ready[index as usize].load(Acquire),
            self.null_kind[index as usize].load(Relaxed),
            self.is_buffer.get(word).map(|w| w.load(Relaxed)),
            bit,
            self.strides_held.get(index as usize).map(|v| v.load(Relaxed)),
            self.shifts.as_ref().and_then(|s| s.2.held.get(index as usize)).map(|v| u32::from(v.load(Relaxed))),
        );
        if !ok {
            return false;
        }
        write();
        crate::texevents::freed_held(handle, Some(view), false);
        crate::texevents::not_held(handle);
        true
    }

    pub(crate) fn unmake_shown(&self, index: u32, handle: u64, texture: &ID3D12Resource) -> bool {
        use windows::core::Interface;
        let _stripe = self.made_locks[self.stripes.at(index)]
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let shows = self.kept.get(index as usize).is_some_and(|k| {
            k.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|kept| kept.as_raw() == texture.as_raw())
        });
        if !shows {
            return false;
        }
        if !crate::texevents::linger_over(handle) {
            #[cfg(feature = "diagnostics")]
            super::RECORDS[super::LINGER_REFUSED].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return false;
        }
        #[cfg(feature = "diagnostics")]
        {
            let [tag, i, generation] = super::read_record::<3>(handle);
            crate::texevents::nulled_naming((tag == VIEW_TAG).then(|| view_at(i, generation)).flatten().as_ref());
        }
        self.unmake(index);
        true
    }

    pub(crate) fn let_go_ended(&self, ended: &dyn Fn(&ID3D12Resource) -> bool) -> Vec<u32> {
        use windows::core::Interface;
        let title = (self.count as usize).min(self.kept.len()).min(self.dynamic_base as usize);
        let kept = |index: usize| self.kept[index].lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut gone = Vec::new();
        for index in 0..title {
            let Some(shown) = kept(index).filter(|t| ended(t)) else { continue };
            let slot = index as u32;
            let _stripe = self.made_locks[self.stripes.at(slot)].0.lock().unwrap_or_else(|e| e.into_inner());
            if kept(index).is_none_or(|t| t.as_raw() != shown.as_raw()) {
                continue;
            }
            self.unmake(slot);
            if self.keeps(slot) {
                null_view(self.cpu(slot));
                self.null_kind[index].store(NULL_KIND_DEFAULT_SRV, std::sync::atomic::Ordering::Relaxed);
                self.keep(slot, None);
            }
            gone.push(slot);
        }
        gone
    }

    pub(crate) fn keeps(&self, index: u32) -> bool {
        self.kept.get(index as usize).is_some_and(|k| k.lock().unwrap_or_else(|e| e.into_inner()).is_some())
    }

    pub(crate) fn apart<R>(&self, index: u32, f: impl FnOnce() -> R) -> R {
        let lock = &self.made_locks[self.stripes.at(index)].0;
        let _made = match lock.try_lock() {
            Ok(made) => made,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                #[cfg(feature = "diagnostics")]
                super::RECORDS[super::EVENT_WRITES_WAITED].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                lock.lock().unwrap_or_else(|e| e.into_inner())
            }
        };
        f()
    }

    fn unmake(&self, index: u32) {
        let Some(slot) = self.made.get(index as usize) else {
            return;
        };
        self.ready[index as usize].store(0, std::sync::atomic::Ordering::Release);
        let key = slot.swap(0, std::sync::atomic::Ordering::Relaxed);
        if key == 0 {
            return;
        }
        match view_at(key as u32, (key >> 32) as u32) {
            Some(view) => {
                null_for(&view, self.cpu(index));
                self.null_kind[index as usize]
                    .store(null_kind_for(&view), std::sync::atomic::Ordering::Relaxed);
            }
            None => {
                null_view(self.cpu(index));
                self.null_kind[index as usize]
                    .store(NULL_KIND_DEFAULT_SRV, std::sync::atomic::Ordering::Relaxed);
            }
        }
        self.keep(index, None);
    }

    pub(crate) fn buffer_slots(&self) -> Vec<u32> {
        let buffers = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
        buffers.iter().copied().collect()
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn buffer_slots_from(&self, from: u32, most: usize) -> Vec<u32> {
        let buffers = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
        buffers.range(from..).take(most).copied().collect()
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn buffer_slot_count(&self) -> usize {
        self.buffers.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub(crate) fn buffer_changes(&self) -> Vec<u32> {
        let mut changed = self.changed.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *changed).into_iter().collect()
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn buffer_changed(&self, index: u32) -> bool {
        self.changed.lock().unwrap_or_else(|e| e.into_inner()).contains(&index)
    }

    fn is_buffer_bit(&self, index: u32) -> bool {
        let bit = 1u64 << (index & 63);
        self.is_buffer
            .get((index as usize) >> 6)
            .is_some_and(|w| w.load(std::sync::atomic::Ordering::Acquire) & bit != 0)
    }

    pub(crate) fn buffer_slot_freed(&self, index: u32) {
        if !self.is_buffer_bit(index) {
            count_freed_slot(&FREED_SLOTS, false);
            return;
        }
        let held_buffer_view = self.buffers.lock().unwrap_or_else(|e| e.into_inner()).contains(&index);
        count_freed_slot(&FREED_SLOTS, held_buffer_view);
        if held_buffer_view && !self.buffer_slot_held(index) {
            self.changed.lock().unwrap_or_else(|e| e.into_inner()).insert(index);
        }
    }

    pub(crate) fn buffer_slot_held(&self, index: u32) -> bool {
        let bit = 1u64 << (index & 63);
        self.buffer_held
            .get((index as usize) >> 6)
            .is_some_and(|w| w.load(std::sync::atomic::Ordering::Acquire) & bit != 0)
    }

    fn set_buffer_held(&self, index: u32, held: bool) -> bool {
        use std::sync::atomic::Ordering::AcqRel;
        let bit = 1u64 << (index & 63);
        let Some(w) = self.buffer_held.get((index as usize) >> 6) else {
            return false;
        };
        let was = if held { w.fetch_or(bit, AcqRel) } else { w.fetch_and(!bit, AcqRel) };
        was & bit != 0
    }

    pub(crate) fn buffer_slot_freeing(&self, index: u32) {
        if index >= self.count {
            return;
        }
        let _stripe = self.made_locks[self.stripes.at(index)]
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.is_buffer_bit(index) {
            self.set_buffer_held(index, true);
        }
    }

    pub(crate) fn buffer_slot_returning(&self, index: u32) {
        let was_held = self.set_buffer_held(index, false);
        let is_buffer = self.is_buffer_bit(index);
        if was_held || is_buffer {
            self.changed.lock().unwrap_or_else(|e| e.into_inner()).insert(index);
        }
    }

    fn note_buffer(&self, index: u32, view: Option<&View>) {
        if self.sampler {
            return;
        }
        count_texture_slot(view);
        let opt = crate::perf_flags::opt_view_mirror();
        let stride = view.and_then(view_stride);
        let kind = view.map_or(0, view_kind);
        let stride_val = stride.unwrap_or(0) | kind;
        if let Some((_, _, data)) = &self.strides
            && index < leila_shader::emit::SLOT_STRIDES_COUNT
        {
            let write_wc = if opt
                && let Some(held) = self.strides_held.get(index as usize)
            {
                held.swap(stride_val, std::sync::atomic::Ordering::Relaxed) != stride_val
            } else {
                true
            };
            if write_wc {
                unsafe { (*data as *mut u32).add(index as usize).write_volatile(stride_val) };
                if let Some(up) = &self.strides_up {
                    up.changed(index);
                }
            }
        }
        let word = (index as usize) >> 6;
        let bit = 1u64 << (index & 63);
        if opt
            && stride.is_none()
            && self
                .is_buffer
                .get(word)
                .is_some_and(|w| w.load(std::sync::atomic::Ordering::Relaxed) & bit == 0)
        {
            return;
        }
        let mut buffers = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
        let was = if stride.is_some() {
            if let Some(w) = self.is_buffer.get(word) {
                w.fetch_or(bit, std::sync::atomic::Ordering::Release);
            }
            buffers.insert(index);
            true
        } else {
            if let Some(w) = self.is_buffer.get(word) {
                w.fetch_and(!bit, std::sync::atomic::Ordering::Release);
            }
            buffers.remove(&index)
        };
        if was && !(in_heap_pass() && !pass_echo()) {
            self.changed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(index);
        }
    }

    pub(crate) fn release(&self, first: u32, n: u32) {
        let Some(at) = first.checked_sub(self.dynamic_base) else {
            return;
        };
        let old = give_back(&self.next, &self.kept, self.dynamic_base, self.dynamic, at, n, |given| {
            self.free.fetch_add(given, std::sync::atomic::Ordering::Relaxed);
            self.too_long.store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
        });
        for old in old {
            crate::host::retire(old);
        }
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn null_why(&self, index: u32) -> u8 {
        self.null_why.get(index as usize).map_or(0, |w| w.load(std::sync::atomic::Ordering::Relaxed))
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn set_null_why(&self, index: u32, why: u8) {
        if let Some(w) = self.null_why.get(index as usize) {
            w.store(why, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub(crate) fn make_null(&self, index: u32) {
        if self.sampler {
            self.null_sampler(index);
        } else {
            null_view(self.writing(index));
        }
        self.publish(index, Some(Source::NullTexture));
        self.set_shift(index, 0);
        #[cfg(feature = "diagnostics")]
        self.set_null_why(index, 0);
        if !self.held_by_lists(index) {
            self.keep(index, None);
        }
    }

    fn held_by_lists(&self, index: u32) -> bool {
        index >= self.count
    }

    pub(crate) fn make_held(&self, index: u32, view: &View) -> Option<ID3D12Resource> {
        #[cfg(feature = "diagnostics")]
        {
            crate::nullviews::clear();
            crate::nullviews::path(crate::nullviews::PATH_LIST);
        }
        let mut content = None;
        let kept = if !self.sampler && sampler_in_views(view, "a slot made for a list") {
            None
        } else {
            make(view, self.writing(index), &mut content)
        };
        if kept.is_none() {
            null_for(view, self.writing(index));
        }
        self.publish(index, content);
        self.set_shift(index, kept.as_ref().map_or(0, |k| k.1));
        let kept = kept.map(|k| k.0);
        #[cfg(feature = "diagnostics")]
        self.set_null_why(index, crate::nullviews::last());
        #[cfg(feature = "diagnostics")]
        if let Some(Some(resource)) = &kept {
            crate::host::shown_after_let_go(resource, index, "held by a list");
        }
        kept.flatten()
    }

    pub(crate) fn make_null_for(&self, index: u32, view: &View) {
        null_for(view, self.writing(index));
        self.publish(index, None);
        self.set_shift(index, 0);
    }

    fn keep(&self, index: u32, resource: Option<ID3D12Resource>) {
        #[cfg(feature = "diagnostics")]
        if let Some(resource) = &resource {
            crate::host::shown_after_let_go(resource, index, "kept by the slot");
        }
        if let Some(slot) = self.kept.get(index as usize) {
            let old = std::mem::replace(&mut *slot.lock().unwrap_or_else(|e| e.into_inner()), resource);
            if let Some(old) = old {
                crate::host::retire(old);
            }
        }
    }

    fn keep_shown(&self, index: u32, resource: &ID3D12Resource) {
        use windows::core::Interface;
        #[cfg(feature = "diagnostics")]
        crate::host::shown_after_let_go(resource, index, "kept by the slot");
        if let Some(slot) = self.kept.get(index as usize) {
            let mut kept = slot.lock().unwrap_or_else(|e| e.into_inner());
            if kept.as_ref().is_some_and(|k| k.as_raw() == resource.as_raw()) {
                return;
            }
            let old = kept.replace(resource.clone());
            drop(kept);
            if let Some(old) = old {
                crate::host::retire(old);
            }
        }
    }

    pub(crate) fn raw_at(&self, index: u32, buffer: &ID3D12Resource, offset: u64, len: u64) -> Option<crate::root_srv::Raw> {
        let host = host()?;
        let elements = (len / 4).clamp(1, u64::from(u32::MAX)) as u32;
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: offset / 4,
                    NumElements: elements,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        let made = crate::byteviews::srv(&host.device, buffer, &desc, 4, self.writing(index));
        self.publish(index, made.then(|| Source::Buffer(windows::core::Interface::as_raw(buffer) as usize,
            desc.Format.0, offset / 4, elements, 0, D3D12_BUFFER_SRV_FLAG_RAW.0)));
        self.set_shift(index, 0);
        self.keep_shown(index, buffer);
        if !made || !crate::root_srv::track_views() {
            return None;
        }
        let (gpu, width) = unsafe { (buffer.GetGPUVirtualAddress(), buffer.GetDesc().Width) };
        crate::root_srv::Raw::new(gpu, width, offset, u64::from(elements) * 4)
    }

    pub(crate) fn null_raw_at(&self, index: u32) {
        null_buffer_view(self.writing(index));
        self.publish(index, Some(Source::NullRaw));
        self.set_shift(index, 0);
        self.keep(index, None);
    }

    pub(crate) fn raw_uav_at(&self, index: u32, buffer: &ID3D12Resource, offset: u64, len: u64) {
        let Some(host) = host() else { return };
        let elements = (len / 4).clamp(1, u64::from(u32::MAX)) as u32;
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: offset / 4,
                    NumElements: elements,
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
                self.writing(index),
            );
            self.publish(index, Some(Source::BufferUav(windows::core::Interface::as_raw(buffer) as usize,
                desc.Format.0, offset / 4, elements, 0, 0, D3D12_BUFFER_UAV_FLAG_RAW.0)));
            crate::shows::wrote(self.cpu(index), Some(buffer), "as a root view's raw buffer view")
        };
        self.set_shift(index, 0);
        self.keep_shown(index, buffer);
    }

    pub(crate) fn null_raw_uav_at(&self, index: u32) {
        self.keep(index, None);
        self.set_shift(index, 0);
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
                self.writing(index),
            )
        };
        self.publish(index, Some(Source::NullRawUav));
        crate::shows::wrote(self.cpu(index), None, "null");
    }

    pub(crate) fn direct_handle(&self, word: u32, raw: bool) -> Option<u64> {
        use leila_shader::emit::{CONSTANTS_IN_HEAP, heap_view_slot};
        let slot = if word & CONSTANTS_IN_HEAP != 0 {
            if !raw || self.dynamic_base != heap_view_slot()
                || self.heap_view.0[1].load(std::sync::atomic::Ordering::Acquire) == 0
            {
                return None;
            }
            self.dynamic_base
        } else {
            word
        };
        if self.gpu == 0 || self.sampler || !visible_slot(slot, self.count, self.dynamic_base) {
            return None;
        }
        Some(self.gpu_handle(slot).ptr)
    }

    pub(crate) fn null_handle(&self, word: u32) -> Option<u64> {
        (self.gpu != 0 && !self.sampler && word == self.title_null()).then(|| self.gpu_handle(word).ptr)
    }

    pub(crate) fn gpu_handle(&self, index: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: self.gpu + u64::from(index) * u64::from(self.step),
        }
    }

    pub(crate) fn cpu(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu + index as usize * self.step as usize,
        }
    }

    pub(crate) fn remake(&self, index: u32, handle: u64, by: By) {
        #[cfg(feature = "diagnostics")]
        super::RECORDS[super::REMADE].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = self.make_from(index, handle, by, true, false);
    }

    pub(crate) fn mirror(&self, index: u32, handle: u64, for_draw: bool) -> Option<View> {
        self.mirror_by(index, handle, if for_draw { By::Draw } else { By::Write })
    }

    pub(crate) fn mirror_by(&self, index: u32, handle: u64, by: By) -> Option<View> {
        self.make_from(index, handle, by, false, true)
    }

    pub(crate) fn mirror_by_discard(&self, index: u32, handle: u64, by: By) {
        let _ = self.make_from(index, handle, by, false, false);
    }

    fn make_from(&self, index: u32, handle: u64, by: By, again: bool, need_view: bool) -> Option<View> {
        let _zone = leila_tracy::zone_fine!("views: mirror a title slot");
        let for_draw = by == By::Draw;
        #[cfg(feature = "diagnostics")]
        if !for_draw {
            use std::sync::atomic::Ordering::Relaxed;
            DEVICE_WRITES[0].fetch_max(u64::from(index) + 1, Relaxed);
            if index >= self.count {
                DEVICE_WRITES[1].fetch_add(1, Relaxed);
            }
        }
        if index >= self.count {
            static HIGHEST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if HIGHEST.fetch_max(index, std::sync::atomic::Ordering::Relaxed) < index {
                tracing::warn!(
                    index,
                    count = self.count,
                    for_draw,
                    "host view heap: a title slot past its end, not made"
                );
            }
            return None;
        }
        #[cfg(not(feature = "diagnostics"))]
        if for_draw && !again && view_ready() {
            let [tag, i, generation] = super::read_record::<3>(handle);
            let key = u64::from(generation) << 32 | u64::from(i);
            if tag == VIEW_TAG
                && key != 0
                && self.ready[index as usize].load(std::sync::atomic::Ordering::Acquire) == key
                && let Some(view) = view_at(i, generation)
            {
                return Some(view);
            }
        }
        let stripe = &self.made_locks[self.stripes.at(index)].0;
        #[cfg(not(feature = "diagnostics"))]
        let _made_guard = stripe.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let _made_guard = {
            let free = if for_draw {
                drawstat::add(drawstat::LOOKED, 1);
                stripe.try_lock().ok()
            } else {
                None
            };
            free.unwrap_or_else(|| {
                let _blocked = for_draw.then(|| drawstat::span(drawstat::LOCK_WAITS, drawstat::LOCK_T));
                stripe.lock().unwrap_or_else(|e| e.into_inner())
            })
        };
        let prev_made = self.made[index as usize].load(std::sync::atomic::Ordering::Relaxed);
        let [tag, i, generation] = super::read_record::<3>(handle);
        let key = u64::from(generation) << 32 | u64::from(i);
        if !need_view
            && !again
            && tag == VIEW_TAG
            && key != 0
            && prev_made == key
            && super::view_alive(i, generation)
        {
            if !for_draw {
                crate::texevents::record_as_made(handle);
            }
            return None;
        }
        let view = (tag == VIEW_TAG).then(|| view_at(i, generation)).flatten();
        let current = if view.is_some() { key } else { 0 };
        if view.is_none() && self.buffer_slot_held(index) {
            return None;
        }
        if (again || prev_made != current) && crate::texevents::freed_held(handle, view.as_ref(), for_draw) {
            return view;
        }
        let Some(view) = view else {
            if prev_made != 0 {
                #[cfg(feature = "diagnostics")]
                {
                    let buffer = self.buffers.lock().unwrap_or_else(|e| e.into_inner()).contains(&index);
                    let was = prev_made;
                    let what = || match view_at(was as u32, (was >> 32) as u32) {
                        _ if was == REMADE_AWAY => "a record that named another texture since".to_string(),
                        Some(View::Shader(0, _)) | Some(View::Unordered(0, _, _)) => {
                            "a view of no resource (a null view of the title's)".to_string()
                        }
                        Some(View::Shader(r, _)) | Some(View::Unordered(r, _, _)) => {
                            format!("a view of an object, {}", crate::resource::shape(r as crate::object::This))
                        }
                        Some(View::Placed(_, resource, _)) => format!(
                            "a placed view: resource dimension {} {}x{} format {}",
                            resource[0], resource[4], resource[6], resource[8]
                        ),
                        Some(_) => "a view of another kind".to_string(),
                        None => "a view that has ended".to_string(),
                    };
                    let showed = crate::slotfree::nulled(handle, buffer, what, || {
                        let kept =
                            self.kept.get(index as usize).is_some_and(|k| k.lock().unwrap_or_else(|e| e.into_inner()).is_some());
                        let from = match view_at(was as u32, (was >> 32) as u32) {
                            _ if was == REMADE_AWAY => "a record that named another texture since".to_string(),
                            Some(View::Placed(buffer, resource, desc)) => {
                                let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                                format!(
                                    "a placed view (buffer {buffer}, resource dimension {}, view dimension {}) at {at:#x}, \
                                     a mip handle {}",
                                    resource[0],
                                    desc[1],
                                    crate::mips::is_handle(at)
                                )
                            }
                            Some(View::Shader(_, desc)) => {
                                format!("a view of an object, view dimension {:?}", desc.map(|d| d[1]))
                            }
                            Some(_) => "a view of another kind".to_string(),
                            None => "a view that has ended".to_string(),
                        };
                        format!(
                            "by {by:?}{}, made from {from}; a host resource kept {kept}; its null reason before {}",
                            if again { " (made again)" } else { "" },
                            self.null_why(index)
                        )
                    });
                    let kept = self
                        .kept
                        .get(index as usize)
                        .and_then(|k| k.lock().unwrap_or_else(|e| e.into_inner()).clone());
                    if let (Some(showed), Some(texture)) = (showed, kept) {
                        crate::host::let_go_at_null(&texture, index, handle, &showed, || {
                            use windows::core::Interface;
                            let mut first = Vec::new();
                            let mut n = 0;
                            for (i, k) in self.kept.iter().enumerate() {
                                if i != index as usize
                                    && k.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|k| k.as_raw() == texture.as_raw())
                                {
                                    n += 1;
                                    if first.len() < 8 {
                                        first.push(i as u32);
                                    }
                                }
                            }
                            (n, first)
                        });
                    }
                }
                self.ready[index as usize].store(0, std::sync::atomic::Ordering::Release);
                self.made[index as usize].store(0, std::sync::atomic::Ordering::Relaxed);
                self.null_kind[index as usize].store(
                    if self.sampler { NULL_KIND_OTHER } else { NULL_KIND_DEFAULT_SRV },
                    std::sync::atomic::Ordering::Relaxed,
                );
                self.make_null(index);
                self.note_buffer(index, None);
                crate::texevents::not_shown(handle);
            } else if for_draw {
                self.note_buffer(index, None);
            } else {
                crate::texevents::not_held(handle);
            }
            return None;
        };
        if !again && prev_made == key {
            if !for_draw {
                crate::texevents::record_as_made(handle);
            }
        } else {
            self.ready[index as usize].store(0, std::sync::atomic::Ordering::Release);
            let event = crate::texevents::takes(&view);
            let mut making = None;
            let mut judged = None;
            if event {
                match crate::texevents::hold(handle, key, &view, for_draw) {
                    crate::texevents::Hold::Keep => {
                        if again && prev_made == key {
                            self.made[index as usize].store(REMADE_AWAY, std::sync::atomic::Ordering::Relaxed);
                            #[cfg(feature = "diagnostics")]
                            super::RECORDS[super::REMADE_KEPT].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        return Some(view);
                    }
                    crate::texevents::Hold::Make(m, found) => (making, judged) = (m, Some(found)),
                }
            } else {
                if view.is_buffer() && prev_made == 0 {
                    crate::texevents::not_held(handle);
                } else {
                    crate::texevents::not_shown(handle);
                }
            }
            self.note_buffer(index, Some(&view));
            let waiting = if for_draw { None } else { view.waiting_texture() };
            let waiting = waiting.filter(|&texture| {
                let object = texture as crate::object::This;
                if !crate::resource::title_fills(object) || !crate::texevents::object_told(object) {
                    return true;
                }
                if by == By::Drain {
                    super::stated_late(texture);
                }
                #[cfg(feature = "diagnostics")]
                super::MAKINGS[if by == By::Drain { super::COPY_LEFT_BY_DRAIN } else { super::COPY_AT_WRITE }]
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                by == By::Drain
            });
            if let Some(texture) = waiting {
                super::wait_for(texture, handle);
                let object = texture as crate::object::This;
                if by != By::Drain && crate::resource::title_fills(object) && crate::texevents::object_told(object) {
                    super::stated_late(texture);
                }
            }
            let later = !for_draw && (view.is_buffer() || waiting.is_some());
            self.made[index as usize].store(if later { 0 } else { key }, std::sync::atomic::Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            let _making = for_draw.then(|| {
                drawstat::add(drawstat::MADE_BUFFERS, u64::from(view.is_buffer()));
                drawstat::span(drawstat::MADE, drawstat::MADE_T)
            });
            #[cfg(feature = "diagnostics")]
            {
                use crate::nullviews as n;
                n::clear();
                n::path(if for_draw { n::PATH_DRAW } else { n::PATH_WRITTEN });
            }
            let kept = if later {
                None
            } else if let Some(title) = super::structure_address(&view) {
                crate::rt::show(handle, title, self.cpu(index))
                    .map(|k| (Some(k), leila_shader::emit::SHIFT_STRUCTURE))
            } else if let Some(found) = judged {
                let event = make_event_found(self.cpu(index), found.take(), &mut None);
                match (&event, making) {
                    (None, _) => {
                        self.made[index as usize].store(0, std::sync::atomic::Ordering::Relaxed);
                        crate::texevents::unshown(handle);
                    }
                    (Some(_), Some(m)) => crate::texevents::slot_made(m),
                    (Some(_), None) => {}
                }
                event.map(|(kept, _)| (kept, 0))
            } else if !self.sampler && sampler_in_views(&view, "a title slot mirrored") {
                None
            } else {
                make(&view, self.cpu(index), &mut None)
            };
            let mut skip_keep_none = false;
            if kept.is_none() && !self.sampler {
                let wanted = null_kind_for(&view);
                if crate::perf_flags::opt_view_mirror()
                    && prev_made == 0
                    && wanted != NULL_KIND_OTHER
                    && self.null_kind[index as usize].load(std::sync::atomic::Ordering::Relaxed) == wanted
                {
                    skip_keep_none = true;
                } else {
                    null_for(&view, self.cpu(index));
                    self.null_kind[index as usize].store(wanted, std::sync::atomic::Ordering::Relaxed);
                }
            } else if kept.is_some() {
                self.null_kind[index as usize].store(NULL_KIND_OTHER, std::sync::atomic::Ordering::Relaxed);
            }
            #[cfg(feature = "diagnostics")]
            if by == By::Write && !event && matches!(&view, View::Placed(false, resource, _) if resource[0] != 1) {
                use std::sync::atomic::Ordering::Relaxed;
                super::MAKINGS[super::PLACED_AT_WRITE].fetch_add(1, Relaxed);
                if kept.is_none() {
                    super::MAKINGS[super::PLACED_AT_WRITE_NULL].fetch_add(1, Relaxed);
                }
            }
            self.set_shift(index, kept.as_ref().map_or(0, |k| k.1));
            let kept = kept.map(|k| k.0);
            #[cfg(feature = "diagnostics")]
            self.set_null_why(index, Some(crate::nullviews::last()).filter(|&w| w != crate::nullviews::NOT_FILLED).unwrap_or(0));
            if !skip_keep_none {
                self.keep(index, kept.flatten());
            }
        }
        if view_ready() && self.made[index as usize].load(std::sync::atomic::Ordering::Relaxed) == key {
            self.ready[index as usize].store(stable_ready_key(&view, key), std::sync::atomic::Ordering::Release);
        }
        Some(view)
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn shows(&self, index: u32, buffer: &ID3D12Resource) -> Option<bool> {
        let kept = self.kept.get(index as usize)?.lock().unwrap_or_else(|e| e.into_inner());
        let shown = kept.as_ref()?;
        Some(windows::core::Interface::as_raw(shown) == windows::core::Interface::as_raw(buffer))
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn describe_slot(&self, index: u32) -> Option<String> {
        let _stripe = self.made_locks[self.stripes.at(index)]
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let key = self.made.get(index as usize)?.load(std::sync::atomic::Ordering::Relaxed);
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

    #[cfg(feature = "diagnostics")]
    pub(crate) fn pick_key(&self, index: u32, handle: Option<u64>) -> (u64, usize, u64, u8) {
        let end = leila_shader::emit::view_title_limit();
        if self.sampler || index >= self.count || (end != 0 && index >= end) {
            return (0, 0, 0, 4);
        }
        let made = {
            let _stripe = self.made_locks[self.stripes.at(index)]
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.made
                .get(index as usize)
                .map_or(0, |a| a.load(std::sync::atomic::Ordering::Relaxed))
        };
        let kept = self
            .kept
            .get(index as usize)
            .and_then(|k| k.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|r| windows::core::Interface::as_raw(r) as usize))
            .unwrap_or(0);
        let title = handle.filter(|&h| h != 0).map_or(0, |h| {
            let [tag, i, generation] = super::read_record::<3>(h);
            if tag == VIEW_TAG { u64::from(generation) << 32 | u64::from(i) } else { 0 }
        });
        let ready = match view_at(title as u32, (title >> 32) as u32).filter(crate::texevents::takes) {
            Some(view) => match crate::texevents::peek_ready(&view) {
                Some(true) => 1,
                Some(false) => 2,
                None => 3,
            },
            None => 0,
        };
        (made, kept, title, ready)
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn describe_pick(&self, index: u32, handle: Option<u64>) -> String {
        use std::fmt::Write as _;
        if self.sampler {
            return "a sampler heap".to_owned();
        }
        let end = leila_shader::emit::view_title_limit();
        if end != 0 && index >= end {
            return format!(
                "CLAMPED: past the host's title slots (they end at {end}; the title's heap has {}): the program reads \
                 the null slot, zeros",
                self.count
            );
        }
        if index >= self.count {
            return format!(
                "past the title's {} slots: one of the host's own (the null slot ends the title's)",
                self.count
            );
        }
        let made = {
            let _stripe = self.made_locks[self.stripes.at(index)]
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.made
                .get(index as usize)
                .map_or(0, |a| a.load(std::sync::atomic::Ordering::Relaxed))
        };
        let kept = self.kept.get(index as usize).and_then(|k| k.lock().unwrap_or_else(|e| e.into_inner()).clone());
        let mut text = String::new();
        match &kept {
            None => text.push_str("NULL (holds no resource: reads zeros)"),
            Some(resource) => {
                let d = unsafe { resource.GetDesc() };
                let _ = write!(
                    text,
                    "holds {:?} {}x{}x{} levels {} format {}",
                    d.Dimension, d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Format.0
                );
            }
        }
        let title = handle.filter(|&h| h != 0).map(|h| {
            let [tag, i, generation] = super::read_record::<3>(h);
            (tag == VIEW_TAG).then_some(u64::from(generation) << 32 | u64::from(i))
        });
        match made {
            0 => text.push_str("; made from nothing (never made, left null, or waiting)"),
            key => {
                let view = view_at(key as u32, (key >> 32) as u32);
                let words: String = view.map_or("a view gone since".to_owned(), |v| format!("{v:?}")).chars().take(200).collect();
                let _ = write!(text, "; made from {words}");
            }
        }
        match title {
            None => text.push_str("; no title slot"),
            Some(None) => text.push_str("; the title's slot holds no view of ours"),
            Some(Some(key)) if key == made => text.push_str("; the title's slot holds that view"),
            Some(Some(key)) => {
                let view = view_at(key as u32, (key >> 32) as u32);
                let words: String = view.map_or("a view gone since".to_owned(), |v| format!("{v:?}")).chars().take(200).collect();
                let _ = write!(text, "; the title's slot holds ANOTHER view: {words}");
            }
        }
        let why = self.null_why(index);
        if why == crate::nullviews::MISMATCH {
            let _ = write!(text, "; {}", crate::nullviews::name(why));
        } else if why != 0 {
            let _ = write!(text, "; reads nothing: {}", crate::nullviews::name(why));
        }
        let current = title.flatten().and_then(|key| view_at(key as u32, (key >> 32) as u32));
        if let Some(view) = current.as_ref().filter(|v| crate::texevents::takes(v)) {
            let _ = write!(
                text,
                "; registry texture: {}",
                match crate::texevents::peek_ready(view) {
                    Some(true) => "first copy drained",
                    Some(false) => "first copy NOT drained",
                    None => "NO entry of that description at its address",
                }
            );
        }
        text
    }
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

macro_rules! once_debug {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::debug!($($arg)*));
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

fn uav_desc(words: &[u32; 10]) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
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
    Some((
        base + buffer.FirstElement * element,
        u64::from(buffer.NumElements) * element,
    ))
}

pub(crate) fn buffer_extent(view: &View) -> Option<(u64, u64)> {
    match view {
        View::Shader(r, Some(_)) | View::Unordered(r, _, Some(_)) => {
            let (data, len) = crate::resource::buffer_bytes(*r as crate::object::This)?;
            Some((data as u64, len))
        }
        View::Placed(_, resource, desc) if resource[0] == 1 => {
            let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            let width = u64::from(resource[4]) | u64::from(resource[5]) << 32;
            let read_end = buffer_range(view).map_or(base.saturating_add(width), |(at, len)| at.saturating_add(len));
            Some((base, crate::shadow::view_extent(base, width, read_end)))
        }
        _ => None,
    }
}

pub(crate) fn buffer_copy(view: &View) -> Option<(crate::shadow::Found, u64, u64)> {
    buffer_copy_by(view).map(|(copy, _)| copy)
}

pub(crate) fn buffer_copy_by(view: &View) -> Option<((crate::shadow::Found, u64, u64), (u64, u64))> {
    buffer_copy_watched(view)?.0
}

#[allow(clippy::type_complexity)]
pub(crate) fn buffer_copy_watched(
    view: &View,
) -> Option<(Option<((crate::shadow::Found, u64, u64), (u64, u64))>, (u64, u64))> {
    let (address, len) = buffer_range(view)?;
    if len == 0 {
        return None;
    }
    let extent = buffer_extent(view);
    let end = address.saturating_add(len);
    let watch = extent.map_or((address, end), |(base, width)| {
        (base.min(address), base.saturating_add(width.max(1)).max(end))
    });
    if let Some((base, width)) = extent
        && address >= base
        && address - base < width.max(1)
        && let Some(shadow) = crate::shadow::found(base, width)
    {
        return Some((Some(((shadow, address, len), (base, width))), watch));
    }
    let found = crate::shadow::found(address, len).map(|shadow| ((shadow, address, len), (address, len)));
    Some((found, watch))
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
    Some((
        base + buffer.FirstElement * element,
        u64::from(buffer.NumElements) * element,
    ))
}

pub(super) type Kept = Option<ID3D12Resource>;

fn raw_window(offset: u64, first: u64, count: u32, element: u32) -> Option<(u64, u32, u32)> {
    if element == 0 {
        return None;
    }
    let start = first.checked_mul(u64::from(element))?.checked_add(offset)?;
    let bytes = u64::from(count) * u64::from(element);
    if !start.is_multiple_of(4) || !bytes.is_multiple_of(4) {
        return None;
    }
    let shift = start % 16;
    let dwords = if bytes == 0 { 0 } else { u32::try_from((shift + bytes) / 4).ok()? };
    Some(((start - shift) / 4, dwords, shift as u32))
}

pub(crate) struct Shifts {
    card: *mut u32,
    held: Box<[std::sync::atomic::AtomicU8]>,
    up: Option<std::sync::Arc<crate::cardtable::CardTable>>,
}
unsafe impl Send for Shifts {}
unsafe impl Sync for Shifts {}

#[cfg(feature = "diagnostics")]
static SHIFTS_SET: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

impl Shifts {
    fn new(card: *mut u32, slots: u32) -> Self {
        let held = (0..slots).map(|_| std::sync::atomic::AtomicU8::new(0)).collect();
        Self { card, held, up: None }
    }
}

pub(super) fn write_shift(shifts: Option<&Shifts>, index: u32, shift: u32) {
    use std::sync::atomic::Ordering::Relaxed;
    let Some((shifts, held)) = shifts.and_then(|s| Some((s, s.held.get(index as usize)?))) else {
        return;
    };
    let same = u32::from(held.load(Relaxed)) == shift;
    #[cfg(feature = "diagnostics")]
    SHIFTS_SET[usize::from(same)].fetch_add(1, Relaxed);
    if same {
        return;
    }
    held.store(shift as u8, Relaxed);
    unsafe { shifts.card.add(index as usize).write_volatile(shift) };
    if let Some(up) = &shifts.up {
        up.changed(index);
    }
}

#[cfg(feature = "diagnostics")]
pub(super) fn shifts_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let [stored, same] = [0, 1].map(|i| SHIFTS_SET[i].swap(0, Relaxed) as f64 / frames);
    tracing::debug!(
        "  raw view shifts per frame: {stored:.0} stored to the heap's table, {same:.0} left as the slot's shift was already"
    );
}

fn buffer_view_ok(
    format: DXGI_FORMAT,
    first: u64,
    count: u32,
    stride: u32,
    raw: bool,
    width: u64,
    uav: bool,
) -> bool {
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
        let typeless = family(f) == f && f.checked_add(1).is_some_and(|next| family(next) == f);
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
            let required = if uav && !crate::host::on_wine() {
                D3D12_FORMAT_SUPPORT1_BUFFER | D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW
            } else {
                D3D12_FORMAT_SUPPORT1_BUFFER
            };
            buffer_format_support(format).0 & required.0 == required.0
        })
}

fn buffer_srv_view_ok(format: DXGI_FORMAT, buffer: &D3D12_BUFFER_SRV, width: u64) -> bool {
    buffer_view_ok(
        format,
        buffer.FirstElement,
        buffer.NumElements,
        buffer.StructureByteStride,
        buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0,
        width,
        false,
    )
}

fn buffer_uav_view_ok(format: DXGI_FORMAT, buffer: &D3D12_BUFFER_UAV, width: u64) -> bool {
    buffer_view_ok(
        format,
        buffer.FirstElement,
        buffer.NumElements,
        buffer.StructureByteStride,
        buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0,
        width,
        true,
    )
}

fn query_format_support(format: DXGI_FORMAT) -> D3D12_FORMAT_SUPPORT1 {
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
}

fn format_support(format: DXGI_FORMAT) -> D3D12_FORMAT_SUPPORT1 {
    static FORMATS: [std::sync::OnceLock<D3D12_FORMAT_SUPPORT1>; 256] =
        [const { std::sync::OnceLock::new() }; 256];
    let Some(slot) = FORMATS.get(format.0 as usize) else {
        return query_format_support(format);
    };
    if let Some(&cached) = slot.get() {
        return cached;
    }
    if host().is_none() {
        return D3D12_FORMAT_SUPPORT1_NONE;
    }
    *slot.get_or_init(|| query_format_support(format))
}

fn buffer_format_support(format: DXGI_FORMAT) -> D3D12_FORMAT_SUPPORT1 {
    format_support(format)
}

fn view_slack_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_VIEW_SLACK");
        if on {
            tracing::info!("buffer views: typed views reach 4 KiB past their last element (LEILA_VIEW_SLACK)");
        }
        on
    })
}

const VIEW_SLACK: u64 = 4096;

fn with_slack(count: u32, element: u64) -> u32 {
    if element == 0 || count == 0 {
        return count;
    }
    count.saturating_add(u32::try_from(VIEW_SLACK / element).unwrap_or(0))
}

fn elements_inside(first: u64, count: u32, element: u64, width: u64) -> u32 {
    let room = (width / element.max(1)).saturating_sub(first);
    match u32::try_from(room) {
        Ok(0) | Err(_) => count,
        Ok(room) => count.min(room),
    }
}

fn left_null(_why: u8, _unordered: bool, _address: u64, _len: u64, _element: u64, _first: u64) {
    #[cfg(feature = "diagnostics")]
    {
        type Seen = std::collections::BTreeMap<(u8, bool, u64), std::collections::HashSet<(u64, u64)>>;
        static SEEN: Mutex<Seen> = Mutex::new(Seen::new());
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let views = seen.entry((_why, _unordered, _element)).or_default();
        if views.insert((_address, _len)) && views.len().is_power_of_two() {
            tracing::warn!(
                views = views.len(),
                unordered = _unordered,
                element = _element,
                first = _first,
                len = _len,
                address = format_args!("{_address:#x}"),
                "buffer views left null: {}",
                crate::nullviews::name(_why)
            );
        }
    }
}

pub(crate) mod buffer_null {
    pub(crate) const NO_COPY: u8 = 10;
    pub(crate) const OFF_ELEMENT: u8 = 11;
    pub(crate) const OFF_ELEMENT_NO_ALIAS: u8 = 12;
    pub(crate) const TYPELESS: u8 = 13;
    pub(crate) const NO_ELEMENTS: u8 = 14;
    pub(crate) const PAST_END: u8 = 15;
    pub(crate) const RAW_REFUSED: u8 = 16;
    pub(crate) const REFUSED: u8 = 17;
    pub(crate) const NOT_WRITABLE: u8 = 18;
    #[cfg(feature = "diagnostics")]
    pub(crate) const STRUCTURED_OFF_16: u8 = 19;
    #[cfg(feature = "diagnostics")]
    pub(crate) const ROOT_OFF_16: u8 = 20;
}

fn null_buffer(_why: u8) {
    #[cfg(feature = "diagnostics")]
    crate::nullviews::made_null(_why);
}

#[cfg(feature = "diagnostics")]
fn structured_off_16(offset: u64, first: u64, count: u32, stride: u32) -> bool {
    let bytes = u64::from(count) * u64::from(stride);
    stride != 0
        && bytes.is_multiple_of(4)
        && u32::try_from(bytes / 4).is_ok()
        && first
            .checked_mul(u64::from(stride))
            .and_then(|b| b.checked_add(offset))
            .is_some_and(|start| !start.is_multiple_of(16))
}

#[cfg(feature = "diagnostics")]
fn made_how(unordered: bool, format: DXGI_FORMAT, title: (u64, u32, u32, bool), shift: Option<u32>, offset: u64) {
    use crate::nullviews as n;
    let (first, count, stride, title_raw) = title;
    let how = if let Some(shift) = shift {
        let by = (shift / 4) as usize;
        if title_raw { n::HOW_RAW + by } else { n::HOW_STRUCTURED_RAW + by }
    } else if format == DXGI_FORMAT_UNKNOWN && stride > 0 {
        if structured_off_16(offset, first, count, stride) {
            n::made(n::MISMATCH);
            n::HOW_STRUCTURED_OFF_16
        } else {
            n::HOW_STRUCTURED_OTHER
        }
    } else {
        n::HOW_TYPED
    };
    n::BUFFER_HOW[usize::from(unordered)][how].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

fn refusal(format: DXGI_FORMAT, first: u64, count: u32, raw: bool, unit: u64, width: u64) -> u8 {
    use buffer_null as w;
    let f = format.0 as u32;
    if count == 0 {
        w::NO_ELEMENTS
    } else if first.saturating_mul(unit.max(1)) >= width {
        w::PAST_END
    } else if raw {
        w::RAW_REFUSED
    } else if f != 0 && crate::resource::family(f) == f && crate::resource::family(f + 1) == f {
        w::TYPELESS
    } else {
        w::REFUSED
    }
}

fn typeless_as_float(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format {
        DXGI_FORMAT_R32G32B32A32_TYPELESS => DXGI_FORMAT_R32G32B32A32_FLOAT,
        DXGI_FORMAT_R32G32B32_TYPELESS => DXGI_FORMAT_R32G32B32_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        _ => return None,
    })
}

fn parse_copy_memo(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|v| {
        v.eq_ignore_ascii_case("1")
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

pub(crate) fn copy_memo() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_copy_memo(std::env::var("LEILA_COPY_MEMO").ok().as_deref());
        if on {
            tracing::info!("descriptor: LEILA_COPY_MEMO=1, per-list weak shadow copy memo enabled");
        }
        on
    })
}

const LIST_MEMO_SLOTS: usize = 64;

struct CopyMemo<T> {
    list: usize,
    seq: u64,
    frame: u64,
    slots: Vec<Option<(u64, u64, std::sync::Weak<T>)>>,
    filled: usize,
}

impl<T> Default for CopyMemo<T> {
    fn default() -> Self {
        Self { list: 0, seq: 0, frame: 0, slots: Vec::new(), filled: 0 }
    }
}

impl<T> CopyMemo<T> {
    fn clear(&mut self) {
        if self.filled > 0 {
            self.slots.iter_mut().for_each(|s| *s = None);
            self.filled = 0;
        }
        self.list = 0;
    }

    fn clear_for(&mut self, list: usize) {
        if list == 0 || self.list == list {
            self.clear();
        }
    }

    fn slot_index(address: u64, len: u64) -> usize {
        let h = (address ^ (address >> 17) ^ len.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        ((h >> 58) as usize) % LIST_MEMO_SLOTS
    }

    fn get_or_insert_with(
        &mut self,
        list: usize,
        seq_before: u64,
        frame_before: u64,
        address: u64,
        len: u64,
        mut read_seq: impl FnMut() -> u64,
        mut read_frame: impl FnMut() -> u64,
        on_hit: impl FnOnce(&T),
        lookup: impl FnOnce(u64, u64) -> Option<std::sync::Arc<T>>,
    ) -> Option<std::sync::Arc<T>> {
        if self.list != list || self.seq != seq_before || self.frame != frame_before {
            self.clear();
            self.list = list;
            self.seq = seq_before;
            self.frame = frame_before;
        }
        if self.slots.is_empty() {
            self.slots.resize_with(LIST_MEMO_SLOTS, || None);
        }
        let i = Self::slot_index(address, len);
        if let Some((a, l, weak)) = &self.slots[i]
            && *a == address
            && *l == len
        {
            if let Some(arc) = weak.upgrade() {
                if read_seq() == seq_before && read_frame() == frame_before {
                    on_hit(&arc);
                    return Some(arc);
                }
                self.clear_for(list);
                drop(arc);
                return lookup(address, len);
            }
            self.slots[i] = None;
            self.filled -= 1;
        }
        let found = lookup(address, len)?;
        if read_seq() == seq_before && read_frame() == frame_before {
            if self.slots[i].is_none() {
                self.filled += 1;
            }
            self.slots[i] = Some((address, len, std::sync::Arc::downgrade(&found)));
        } else {
            self.clear_for(list);
        }
        Some(found)
    }
}

thread_local! {
    static MEMO_LIST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static COPY_MEMO: std::cell::RefCell<CopyMemo<crate::shadow::Shadow>> =
        std::cell::RefCell::new(CopyMemo::default());
}

pub(crate) struct MemoScope(Option<usize>);

impl Drop for MemoScope {
    fn drop(&mut self) {
        if let Some(prev) = self.0 {
            MEMO_LIST.set(prev);
        }
    }
}

#[inline]
fn memo_scope_with(list: usize, enabled: bool) -> MemoScope {
    if !enabled {
        return MemoScope(None);
    }
    let prev = MEMO_LIST.get();
    MEMO_LIST.set(list);
    MemoScope(Some(prev))
}

#[inline]
pub(crate) fn memo_scope(list: usize) -> MemoScope {
    memo_scope_with(list, copy_memo())
}

#[inline]
pub(crate) fn clear_list_memo(list: usize) {
    if !copy_memo() {
        return;
    }
    COPY_MEMO.with(|m| m.borrow_mut().clear_for(list));
}

#[track_caller]
pub(crate) fn find_in_list(address: u64, len: u64) -> Option<std::sync::Arc<crate::shadow::Shadow>> {
    if !copy_memo() {
        return crate::shadow::find(address, len);
    }
    let list = MEMO_LIST.get();
    if list == 0 {
        return crate::shadow::find(address, len);
    }
    if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
        return Some(fed.clone());
    }
    let seq_before = crate::descriptor::stage::seq();
    let frame_before = crate::frame::current();
    COPY_MEMO.with(|m| {
        m.borrow_mut().get_or_insert_with(
            list,
            seq_before,
            frame_before,
            address,
            len,
            crate::descriptor::stage::seq,
            crate::frame::current,
            |shadow| shadow.used_again(),
            crate::shadow::find,
        )
    })
}

fn buffer_srv(
    address: u64,
    len: u64,
    desc: D3D12_SHADER_RESOURCE_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    content: &mut Option<Source>,
) -> Option<(Kept, u32)> {
    let Some(shadow) = (if copy_memo() {
        find_in_list(address, len).map(crate::shadow::Found::Shared)
    } else {
        crate::shadow::found(address, len)
    }) else {
        null_buffer(buffer_null::NO_COPY);
        return None;
    };
    let (on_grid, shift) = buffer_srv_on(&shadow, address, len, desc, at, content)?;
    Some((Some(on_grid.unwrap_or_else(|| shadow.buffer.clone())), shift))
}

pub(super) enum NotFed {
    Typed,
    Outside,
}

pub(super) fn fed_bytes(resource: &[u32; 14], desc: &[u32; 16]) -> Result<(u64, u32), NotFed> {
    let words: &[u32; 10] = desc[..10].try_into().unwrap_or(&[0; 10]);
    let desc_host = srv_desc(words);
    let b = unsafe { desc_host.Anonymous.Buffer };
    let raw = desc_host.Format == DXGI_FORMAT_R32_TYPELESS && b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
    let structured = desc_host.Format == DXGI_FORMAT_UNKNOWN && b.StructureByteStride > 0;
    if !raw && !structured {
        return Err(NotFed::Typed);
    }
    let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    let width = u64::from(resource[4]) | u64::from(resource[5]) << 32;
    let element = element_size(&desc_host);
    let read = base.checked_add(b.FirstElement.saturating_mul(element)).unwrap_or(u64::MAX);
    let bytes = u64::from(b.NumElements) * element;
    match u32::try_from(bytes) {
        Ok(len)
            if len > 0
                && crate::heapfeed::copy_holding(base, width.max(1)).is_some()
                && crate::heapfeed::holds(read, bytes) =>
        {
            Ok((read, len))
        }
        _ => Err(NotFed::Outside),
    }
}

fn buffer_srv_on(
    shadow: &crate::shadow::Shadow,
    address: u64,
    len: u64,
    mut desc: D3D12_SHADER_RESOURCE_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    content: &mut Option<Source>,
) -> Option<(Option<ID3D12Resource>, u32)> {
    use buffer_null as w;
    let offset = shadow.offset(address);
    #[cfg(feature = "diagnostics")]
    let title_format = desc.Format;
    let structured = unsafe { desc.Anonymous.Buffer };
    let title_raw = desc.Format == DXGI_FORMAT_R32_TYPELESS && structured.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
    let element = match () {
        () if title_raw => 4,
        () if desc.Format == DXGI_FORMAT_UNKNOWN => structured.StructureByteStride,
        () => 0,
    };
    let window = raw_window(offset, structured.FirstElement, structured.NumElements, element);
    if let Some((first, count, _)) = window {
        desc.Format = DXGI_FORMAT_R32_TYPELESS;
        desc.Anonymous.Buffer = D3D12_BUFFER_SRV {
            FirstElement: first,
            NumElements: count,
            StructureByteStride: 0,
            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
        };
    }
    let shift = window.map_or(0, |w| w.2);
    let typed = window.is_none() && {
        let b = unsafe { desc.Anonymous.Buffer };
        b.StructureByteStride == 0 && b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 == 0
    };
    if typed && let Some(float) = typeless_as_float(desc.Format) {
        desc.Format = float;
        #[cfg(feature = "diagnostics")]
        crate::nullviews::BUFFER_MADE[crate::nullviews::MADE_AS_FLOAT].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let element = element_size(&desc);
    let buffer = unsafe { &mut desc.Anonymous.Buffer };
    let mut on_grid: Option<(ID3D12Resource, u64)> = None;
    if window.is_none() {
        let mut start = offset;
        if element == 0 || offset % element != 0 {
            let grid = (element > 0).then(|| shadow.on_element(address, element)).flatten();
            let Some((grid, at, bytes)) = grid else {
                once!(
                    offset,
                    element,
                    "buffer view: not on an element of its host copy, left null"
                );
                let why = match () {
                    () if element == 0 => w::REFUSED,
                    () if shadow.has_grids() => w::OFF_ELEMENT_NO_ALIAS,
                    () => w::OFF_ELEMENT,
                };
                left_null(why, false, address, len, element, buffer.FirstElement);
                null_buffer(why);
                return None;
            };
            #[cfg(feature = "diagnostics")]
            {
                use crate::nullviews::{BUFFER_MADE, MADE_ON_GRID, MADE_ON_GRID_12};
                BUFFER_MADE[MADE_ON_GRID].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                BUFFER_MADE[MADE_ON_GRID_12].fetch_add(u64::from(element == 12), std::sync::atomic::Ordering::Relaxed);
            }
            start = at;
            on_grid = Some((grid, bytes));
        }
        buffer.FirstElement += start / element;
    }
    let width = on_grid.as_ref().map_or_else(|| shadow.host_shape().0, |g| g.1);
    let unit = if window.is_some() { 4 } else { element };
    if window.is_none() && view_slack_enabled() {
        buffer.NumElements = with_slack(buffer.NumElements, unit);
    }
    buffer.NumElements = elements_inside(buffer.FirstElement, buffer.NumElements, unit, width);
    let (first, count, stride) = (buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride);
    let raw = buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
    if count == 0 {
        left_null(w::NO_ELEMENTS, false, address, len, element, first);
        null_buffer(w::NO_ELEMENTS);
        once_debug!(
            format = desc.Format.0,
            first,
            raw,
            width,
            "buffer view: the title's view has no elements, left null"
        );
        return None;
    }
    if !buffer_srv_view_ok(desc.Format, buffer, width) {
        count_refused_view(&REFUSED_VIEWS);
        let why = refusal(desc.Format, first, count, raw, unit, width);
        left_null(why, false, address, len, element, first);
        null_buffer(why);
        once!(
            format = desc.Format.0,
            first,
            count,
            stride,
            raw,
            width,
            "buffer view: the host would refuse it, left null"
        );
        return None;
    }
    if desc.Shader4ComponentMapping != D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING {
        desc.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    }
    let host = host()?;
    let on_grid = on_grid.map(|g| g.0);
    let bytes = match () {
        () if raw => 4,
        () if stride > 0 => u64::from(stride),
        () => crate::resource::element(desc.Format.0 as u32).map_or(0, |e| e.0),
    };
    let resource = on_grid.as_ref().unwrap_or(&shadow.buffer);
    if crate::byteviews::srv(&host.device, resource, &desc, bytes, at) {
        let flags = unsafe { desc.Anonymous.Buffer.Flags.0 };
        *content = Some(Source::Buffer(windows::core::Interface::as_raw(resource) as usize,
            desc.Format.0, first, count, stride, flags));
    }
    #[cfg(feature = "diagnostics")]
    made_how(
        false,
        title_format,
        (structured.FirstElement, structured.NumElements, structured.StructureByteStride, title_raw),
        window.map(|w| w.2),
        offset,
    );
    Some((on_grid, shift))
}

fn buffer_uav(
    address: u64,
    len: u64,
    mut desc: D3D12_UNORDERED_ACCESS_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    content: &mut Option<Source>,
) -> Option<(Kept, u32)> {
    use buffer_null as w;
    let Some(shadow) = (if copy_memo() {
        find_in_list(address, len).map(crate::shadow::Found::Shared)
    } else {
        crate::shadow::found(address, len)
    }) else {
        null_buffer(w::NO_COPY);
        return None;
    };
    let flags = shadow.host_shape().1;
    if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
        once!("unordered buffer view: shaders cannot write its host copy, left null");
        null_buffer(w::NOT_WRITABLE);
        return None;
    }
    #[cfg(feature = "diagnostics")]
    let title_format = desc.Format;
    #[cfg(feature = "diagnostics")]
    let title = unsafe { desc.Anonymous.Buffer };
    let format = desc.Format;
    let buffer = unsafe { &mut desc.Anonymous.Buffer };
    let title_raw = format == DXGI_FORMAT_R32_TYPELESS && buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
    let element = if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
    };
    let offset = shadow.offset(address);
    let untyped = match () {
        () if title_raw => 4,
        () if format == DXGI_FORMAT_UNKNOWN => buffer.StructureByteStride,
        () => 0,
    };
    let window = raw_window(offset, buffer.FirstElement, buffer.NumElements, untyped);
    let shift = window.map_or(0, |w| w.2);
    if let Some((first, count, _)) = window {
        buffer.FirstElement = first;
        buffer.NumElements = count;
        buffer.StructureByteStride = 0;
        buffer.Flags = D3D12_BUFFER_UAV_FLAG_RAW;
    } else {
        if element == 0 || offset % element != 0 {
            once!(offset, element, "unordered buffer view: not on an element of its host copy, left null");
            left_null(w::OFF_ELEMENT, true, address, len, element, buffer.FirstElement);
            null_buffer(w::OFF_ELEMENT);
            return None;
        }
        buffer.FirstElement += offset / element;
    }
    buffer.CounterOffsetInBytes = 0;
    let width = shadow.host_shape().0;
    let unit = if window.is_some() { 4 } else { element };
    if window.is_none() && view_slack_enabled() {
        buffer.NumElements = with_slack(buffer.NumElements, unit);
    }
    buffer.NumElements = elements_inside(buffer.FirstElement, buffer.NumElements, unit, width);
    let (first, count, stride) = (buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride);
    let raw = buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
    if window.is_some() {
        desc.Format = DXGI_FORMAT_R32_TYPELESS;
    }
    if count == 0 {
        left_null(w::NO_ELEMENTS, true, address, len, element, first);
        null_buffer(w::NO_ELEMENTS);
        once_debug!(
            format = desc.Format.0,
            first,
            raw,
            width,
            "unordered buffer view: the title's view has no elements, left null"
        );
        return None;
    }
    if !buffer_uav_view_ok(desc.Format, buffer, width) {
        count_refused_view(&REFUSED_VIEWS);
        let why = refusal(desc.Format, first, count, raw, unit, width);
        left_null(why, true, address, len, element, first);
        null_buffer(why);
        once!(
            format = desc.Format.0,
            first,
            count,
            stride,
            raw,
            width,
            "unordered buffer view: the host would refuse it, left null"
        );
        return None;
    }
    let host = host()?;
    *content = Some(Source::BufferUav(windows::core::Interface::as_raw(&shadow.buffer) as usize,
        desc.Format.0, first, count, stride, buffer.CounterOffsetInBytes, buffer.Flags.0));
    unsafe {
        host.device
            .CreateUnorderedAccessView(&shadow.buffer, None::<&ID3D12Resource>, Some(&desc), at)
    };
    crate::shows::wrote(at, Some(&shadow.buffer), "as an unordered buffer view");
    #[cfg(feature = "diagnostics")]
    made_how(
        true,
        title_format,
        (title.FirstElement, title.NumElements, title.StructureByteStride, title_raw),
        window.map(|w| w.2),
        offset,
    );
    Some((Some(shadow.buffer.clone()), shift))
}

pub(crate) fn in_texture(texture: &ID3D12Resource, words: &[u32; 10], at: usize, unordered: bool) -> bool {
    let d = unsafe { texture.GetDesc() };
    let mips = u32::from(d.MipLevels).max(1);
    let depth = u32::from(d.DepthOrArraySize).max(1);
    let within = |first: u32, count: u32, of: u32| first < of && (count == u32::MAX || (count > 0 && count <= of - first));
    let dimension = words[1];
    let ok = if unordered {
        let mip = words[at];
        match dimension {
            2 | 4 => mip < mips,
            3 | 5 => mip < mips && within(words[at + 1], words[at + 2], depth),
            8 => mip < mips && within(words[at + 1], words[at + 2], (depth >> mip.min(31)).max(1)),
            _ => true,
        }
    } else {
        match dimension {
            2 | 4 | 8 | 9 => within(words[at], words[at + 1], mips),
            3 | 5 => within(words[at], words[at + 1], mips) && within(words[at + 2], words[at + 3], depth),
            _ => true,
        }
    };
    if !ok {
        static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 64 {
            tracing::warn!(
                unordered,
                view = ?words,
                width = d.Width,
                height = d.Height,
                depth_or_array = d.DepthOrArraySize,
                mips = d.MipLevels,
                format = d.Format.0,
                "texture view: of a mip or slice its host texture does not have, left null"
            );
        }
    }
    ok
}

pub(crate) fn view_words<T>(desc: &T) -> [u32; 10] {
    let mut words = [0u32; 10];
    let n = std::mem::size_of::<T>().min(40);
    unsafe { std::ptr::copy_nonoverlapping(std::ptr::from_ref(desc).cast::<u8>(), words.as_mut_ptr().cast::<u8>(), n) };
    words
}

fn fits(texture: &ID3D12Resource, mut format: Option<&mut DXGI_FORMAT>, unordered: bool, casts: &[u32]) -> bool {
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
            "texture view: the host does not allow it for its texture, not made"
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
        return !typeless && stores(own, unordered);
    }
    if view != own && casts.contains(&view) {
        return stores(view, unordered);
    }
    if view != own && crate::resource::target_format(view) == own {
        if let Some(format) = format {
            *format = d.Format;
        }
        return stores(own, unordered);
    }
    if family(view) != family(own) {
        crate::formatviews::add(crate::formatviews::N::OtherFamily, 1);
        once!(view, own, "texture view: its format is of another family than its texture's, not made");
        return false;
    }
    if let Some(format) = format
        && !typeless
    {
        #[cfg(feature = "diagnostics")]
        if view != own {
            crate::formatviews::same_family(own, view);
        }
        *format = d.Format;
        return stores(own, unordered);
    }
    stores(view, unordered)
}

fn typed_store(format: u32) -> bool {
    format_support(DXGI_FORMAT(format as i32)).0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
}

fn stores(format: u32, unordered: bool) -> bool {
    if !unordered || typed_store(format) {
        return true;
    }
    once!(format, "unordered texture view: in a format the host cannot store, its writes are dropped");
    false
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

fn sampler_in_views(view: &View, place: &'static str) -> bool {
    if !matches!(view, View::Sampler(_) | View::ConsoleSampler(_)) {
        return false;
    }
    static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seen = SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if seen <= 16 || seen.is_power_of_two() {
        tracing::warn!(seen, place, "a sampler's record in a heap of views: a null view there instead");
    }
    true
}

pub(super) fn make(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE, content: &mut Option<Source>) -> Option<(Kept, u32)> {
    let host = host()?;
    let device = &host.device;
    match view {
        &View::Constant(address, size) => {
            let shadow = find_in_list(address, u64::from(size))?;
            let gpu = shadow.gpu(address);
            if gpu % 256 != 0 {
                once!(
                    address = format_args!("{address:#x}"),
                    "constant view: not on 256 bytes on the host, not made"
                );
                return None;
            }
            let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
                BufferLocation: gpu,
                SizeInBytes: constant_bytes(size),
            };
            unsafe { device.CreateConstantBufferView(Some(&desc), at) };
            *content = Some(Source::Constant(gpu, desc.SizeInBytes));
            crate::shows::wrote(at, Some(&shadow.buffer), "as a constant view");
            Some((Some(shadow.buffer.clone()), 0))
        }
        View::Shader(resource, desc) => {
            let resource = *resource as crate::object::This;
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
                            tracing::debug!(
                                ?resource,
                                texture_format = own,
                                view = ?desc,
                                "shader view: of a depth-stencil texture"
                            );
                        }
                    }
                }
                let mut words = *desc;
                let mut desc = desc.as_ref().map(srv_desc);
                if !fits(texture, desc.as_mut().map(|d| &mut d.Format), false, copy.casts()) {
                    return None;
                }
                if let Some(d) = &desc
                    && !in_texture(texture, &view_words(d), 4, false)
                {
                    return None;
                }
                unsafe {
                    device.CreateShaderResourceView(
                        texture,
                        desc.as_ref().map(std::ptr::from_ref),
                        at,
                    )
                };
                if let (Some(w), Some(d)) = (&mut words, desc) {
                    w[0] = d.Format.0 as u32;
                }
                *content = Some(Source::Texture(windows::core::Interface::as_raw(texture) as usize, words));
                crate::shows::wrote(at, Some(texture), "as a shader view of an object");
                Some((Some(texture.clone()), 0))
            } else if let (Some((data, len)), Some(desc)) =
                (crate::resource::buffer_bytes(resource), desc)
            {
                buffer_srv(data as u64, len, srv_desc(desc), at, content)
            } else {
                None
            }
        }
        View::Unordered(resource, _counter, desc) => {
            let resource = *resource as crate::object::This;
            let Some(texture) = crate::resource::host_resource(resource) else {
                return match (crate::resource::buffer_bytes(resource), desc) {
                    (Some((data, len)), Some(desc)) => {
                        buffer_uav(data as u64, len, uav_desc(desc), at, content)
                    }
                    _ => None,
                };
            };
            if crate::resource::depth_and_unordered(resource) {
                static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 512 {
                    tracing::debug!(
                        ?resource,
                        view = ?desc,
                        "unordered texture view: of a depth texture"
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
            if !fits(texture, desc.as_mut().map(|d| &mut d.Format), true, &[]) {
                return None;
            }
            if let Some(d) = &desc
                && !in_texture(texture, &view_words(d), 2, true)
            {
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
            crate::shows::wrote(at, Some(texture), "as an unordered view of an object");
            Some((Some(texture.clone()), 0))
        }
        View::Sampler(words) => {
            let desc = crate::mip_bias::adjust(crate::sampler::plain(unsafe {
                std::ptr::from_ref(words)
                    .cast::<D3D12_SAMPLER_DESC>()
                    .read_unaligned()
            }));
            unsafe { device.CreateSampler(&desc, at) };
            Some((None, 0))
        }
        View::ConsoleSampler(words) => {
            let desc = crate::mip_bias::adjust(crate::sampler::console(words, crate::sampler::aniso_point_mip(device)));
            unsafe { device.CreateSampler(&desc, at) };
            Some((None, 0))
        }
        View::Placed(unordered, resource, desc) => {
            if crate::texevents::takes(view) {
                return make_event(view, at, content).map(|(kept, _)| (kept, 0));
            }
            if let Some(view) = placed_texture_with(view, true) {
                let made = make(&view, at, content);
                #[cfg(feature = "diagnostics")]
                if made.is_none()
                    && let View::Shader(r, _) = view
                {
                    crate::nullviews::made(if crate::resource::host_resource(r as crate::object::This).is_none() {
                        crate::nullviews::OLD_NO_HOST
                    } else {
                        crate::nullviews::OLD_REFUSED
                    });
                }
                return made;
            }
            const BUFFER: u32 = 1;
            #[cfg(feature = "diagnostics")]
            if !*unordered && resource[0] != BUFFER {
                crate::nullviews::made(crate::nullviews::OLD_NO_RESOURCE);
            }
            if resource[0] != BUFFER {
                once!(dimension = resource[0], "unordered texture view: of a texture the title placed, not mirrored, not made");
                return None;
            }
            let (address, len) = buffer_extent(view)?;
            let words: &[u32; 10] = desc[..10].try_into().unwrap_or(&[0; 10]);
            if *unordered {
                buffer_uav(address, len, uav_desc(words), at, content)
            } else {
                buffer_srv(address, len, srv_desc(words), at, content)
            }
        }
    }
}

fn make_event(
    view: &View,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    content: &mut Option<Source>,
) -> Option<(Kept, std::sync::Arc<crate::texevents::Hosted>)> {
    make_event_found(at, crate::texevents::lookup(view), content)
}

fn make_event_found(
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    found: Result<(std::sync::Arc<crate::texevents::Hosted>, [u32; 10]), crate::texevents::Miss>,
    content: &mut Option<Source>,
) -> Option<(Kept, std::sync::Arc<crate::texevents::Hosted>)> {
    let host = host()?;
    let (hosted, words) = match found {
        Ok(found) => found,
        Err(_miss) => {
            #[cfg(feature = "diagnostics")]
            crate::nullviews::made(match _miss {
                crate::texevents::Miss::NoEntry => crate::nullviews::NO_ENTRY,
                crate::texevents::Miss::Other => crate::nullviews::OTHER_DESC,
                crate::texevents::Miss::NoMemory => crate::nullviews::NO_MEMORY,
                crate::texevents::Miss::Creation => crate::nullviews::CREATION,
            });
            return None;
        }
    };
    let Some(texture) = hosted.texture(crate::texevents::Maker::Slot) else {
        #[cfg(feature = "diagnostics")]
        crate::nullviews::made(crate::nullviews::REFUSED);
        return None;
    };
    let mut desc = srv_desc(&words);
    if !fits(texture, Some(&mut desc.Format), false, &[]) || !in_texture(texture, &view_words(&desc), 4, false) {
        #[cfg(feature = "diagnostics")]
        crate::nullviews::made(crate::nullviews::REFUSED);
        return None;
    }
    #[cfg(feature = "diagnostics")]
    crate::nullviews::made(if hosted.ready() { 0 } else { crate::nullviews::NOT_FILLED });
    unsafe { host.device.CreateShaderResourceView(texture, Some(&desc), at) };
    let mut words = words;
    words[0] = desc.Format.0 as u32;
    *content = Some(Source::Texture(windows::core::Interface::as_raw(texture) as usize, Some(words)));
    crate::shows::wrote(at, Some(texture), "as a view of a placed texture");
    Some((Some(texture.clone()), hosted))
}

pub(crate) fn placed_texture(view: &View) -> Option<View> {
    placed_texture_with(view, false)
}

fn placed_texture_with(view: &View, making: bool) -> Option<View> {
    const BUFFER: u32 = 1;
    use crate::formatviews::{N, add};
    let View::Placed(false, resource, desc) = view else {
        return None;
    };
    if resource[0] == BUFFER || crate::texevents::takes(view) {
        return None;
    }
    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    let words: Option<[u32; 10]> = desc[..10].try_into().ok();
    let format = if desc[0] != 0 { desc[0] } else { resource[8] };
    match crate::resource::cast_at(address, resource, format) {
        Some(Ok((written, copy))) => {
            if making {
                add(N::Views, 1);
                copy.note_cast_view();
            }
            return Some(View::Shader(written as usize, words));
        }
        Some(Err(why)) if making => add(
            match why {
                crate::resource::Left::Shape => N::LeftShape,
                crate::resource::Left::NotCastable => N::LeftNotCastable,
            },
            1,
        ),
        _ => {}
    }
    let texture = crate::resource::texture_at(address, resource)?;
    Some(View::Shader(texture as usize, words))
}

pub(crate) struct TextureUse {
    pub(crate) placed: Option<View>,
    pub(crate) side: TextureSide,
}

#[derive(Default)]
pub(crate) struct TextureSide {
    pub(crate) cast: bool,
    pub(crate) copy: Option<std::sync::Arc<crate::resource::HostTexture>>,
    pub(crate) twin: Option<std::sync::Arc<crate::resource::Twin>>,
    pub(crate) alias: Option<usize>,
}

impl TextureSide {
    pub(crate) fn of(view: &View, placed: bool) -> Self {
        match view {
            View::Shader(resource, _) => {
                let this = *resource as crate::object::This;
                TextureSide {
                    cast: placed && !crate::resource::made_for_views(this),
                    copy: crate::resource::host_copy(this),
                    twin: None,
                    alias: crate::resource::alias_of(this).map(|source| source as usize),
                }
            }
            View::Unordered(resource, ..) => {
                match crate::resource::host_side(*resource as crate::object::This, true) {
                    Some(made) => TextureSide { copy: Some(made.copy.clone()), twin: made.twin(), ..TextureSide::default() },
                    None => TextureSide::default(),
                }
            }
            _ => TextureSide::default(),
        }
    }

    #[cfg(feature = "diagnostics")]
    fn same(&self, other: &TextureSide) -> bool {
        fn same<T>(a: &Option<std::sync::Arc<T>>, b: &Option<std::sync::Arc<T>>) -> bool {
            match (a, b) {
                (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
        }
        self.cast == other.cast
            && same(&self.copy, &other.copy)
            && same(&self.twin, &other.twin)
            && self.alias == other.alias
    }
}

pub(crate) fn texture_use(view: &View) -> Option<TextureUse> {
    const BUFFER: u32 = 1;
    let placed = placed_texture(view);
    let shown = placed.as_ref().unwrap_or(view);
    let texture = match shown {
        View::Shader(r, _) | View::Unordered(r, ..) => {
            *r != 0 && crate::resource::buffer_bytes(*r as crate::object::This).is_none()
        }
        View::Placed(false, resource, _) => resource[0] != BUFFER,
        _ => false,
    };
    if !texture {
        return None;
    }
    let side = TextureSide::of(shown, placed.is_some());
    Some(TextureUse { placed, side })
}

#[cfg(feature = "diagnostics")]
pub(crate) mod texture_check {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::{TextureUse, View, drawstat};

    pub(crate) fn compare(view: &View, kept: &TextureUse) {
        drawstat::add(drawstat::TEXTURE_CHECK_COMPARED, 1);
        let fresh = super::texture_use(view);
        if fresh.as_ref().is_some_and(|f| f.placed == kept.placed && f.side.same(&kept.side)) {
            return;
        }
        drawstat::add(drawstat::TEXTURE_CHECK_DIFFERENT, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            let describe = |t: Option<&TextureUse>| match t {
                Some(t) => format!(
                    "placed {:?}, cast {}, copy {:?}, twin {}, alias {:x?}",
                    t.placed,
                    t.side.cast,
                    t.side.copy.as_ref().map(std::sync::Arc::as_ptr),
                    t.side.twin.is_some(),
                    t.side.alias,
                ),
                None => "no texture".into(),
            };
            tracing::warn!(
                ?view,
                "bind path check: a staged view kept another texture than a use finds now: kept {}, found {} \
                 (the first 16 are said)",
                describe(Some(kept)),
                describe(fresh.as_ref()),
            );
        }
    }
}

pub(super) fn null_for(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    blank(view, at, |r| crate::resource::buffer_bytes(*r as crate::object::This).is_some());
}

pub(super) fn null_for_gone(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE, held: Option<&ID3D12Resource>) {
    match held {
        Some(r) => blank(view, at, |_| unsafe { r.GetDesc().Dimension == D3D12_RESOURCE_DIMENSION_BUFFER }),
        None => null_for(view, at),
    }
}

fn blank(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE, is_buffer: impl Fn(&usize) -> bool) {
    let Some(host) = host() else { return };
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
            unsafe { host.device.CreateConstantBufferView(Some(&desc), at) };
            return crate::shows::wrote(at, None, "null");
        }
        _ => return null_view(at),
    };
    let desc = if buffer {
        null_uav_buffer_desc(view)
    } else {
        null_uav_desc(dimension, unordered_format(view))
    };
    unsafe {
        host.device.CreateUnorderedAccessView(
            None::<&ID3D12Resource>,
            None::<&ID3D12Resource>,
            Some(&desc),
            at,
        )
    };
    crate::shows::wrote(at, None, "null");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Channels {
    Float,
    Unsigned,
    Signed,
}

fn channels(format: u32) -> Option<Channels> {
    Some(match crate::resource::pc_format(format) {
        3 | 7 | 12 | 17 | 22 | 25 | 30 | 36 | 42 | 47 | 50 | 57 | 62 => Channels::Unsigned,
        4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64 => Channels::Signed,
        1..=65 | 67 | 85..=93 | 115..=117 => Channels::Float,
        _ => return None,
    })
}

fn unordered_format(view: &View) -> Option<u32> {
    let format = match view {
        View::Unordered(_, _, Some(desc)) => desc[0],
        View::Placed(true, resource, desc) if desc[0] == 0 => resource[8],
        View::Placed(true, _, desc) => desc[0],
        _ => 0,
    };
    (format != 0).then_some(format)
}

fn null_uav_format(format: Option<u32>) -> DXGI_FORMAT {
    match format.and_then(channels) {
        Some(Channels::Float) => DXGI_FORMAT_R32_FLOAT,
        _ => DXGI_FORMAT_R32_UINT,
    }
}

fn null_uav_buffer_raw(view: &View) -> bool {
    !matches!(view_elements(view), Some((0, false, format)) if format != 0)
}

fn null_uav_buffer_desc(view: &View) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    if null_uav_buffer_raw(view) {
        D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    NumElements: 1,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    ..Default::default()
                },
            },
        }
    } else {
        D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: null_uav_format(unordered_format(view)),
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            ..Default::default()
        }
    }
}

fn null_uav_desc(dimension: Option<u32>, format: Option<u32>) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    let mut desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: null_uav_format(format),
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
    let desc = null_buffer_view_desc();
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at)
    };
    crate::shows::wrote(at, None, "null");
}

fn null_buffer_view_desc() -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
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
    }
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
    crate::shows::wrote(at, None, "null");
}

fn null_like_desc(words: &[u32; 10]) -> Option<D3D12_SHADER_RESOURCE_VIEW_DESC> {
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

pub(super) fn null_view(at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let desc = null_view_desc();
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at)
    };
    crate::shows::wrote(at, None, "null");
}

fn null_view_desc() -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MipLevels: 1,
                ..Default::default()
            },
        },
    }
}

fn give_back<T>(
    next: &Mutex<(u32, Taken)>,
    kept: &[Mutex<Option<T>>],
    base: u32,
    dynamic: u32,
    at: u32,
    n: u32,
    given: impl FnOnce(u32),
) -> Vec<T> {
    let mut old = Vec::new();
    let mut guard = next.lock().unwrap_or_else(|e| e.into_inner());
    let end = at.saturating_add(n).min(dynamic);
    if at <= end {
        let mut count = 0;
        for index in at..end {
            if !guard.1.is_taken(index as usize) {
                continue;
            }
            count += 1;
            let slot = (base as usize).saturating_add(index as usize);
            if let Some(kept) = kept.get(slot)
                && let Some(resource) = kept.lock().unwrap_or_else(|e| e.into_inner()).take()
            {
                old.push(resource);
            }
            guard.1.set_taken(index as usize, false);
        }
        given(count);
    }
    drop(guard);
    old
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_views_reach_the_ray_tile_lists_overflow_within_their_copy() {
        let count = with_slack(7200, 4);
        assert!(count >= 7280);
        assert_eq!(elements_inside(0, count, 4, 1 << 16), count);
        assert_eq!(elements_inside(0, count, 4, 28800), 7200);
        assert_eq!(with_slack(0, 4), 0);
    }

    #[test]
    fn only_a_view_the_title_made_empty_has_no_elements_on_the_host() {
        let (first, count) = (10891968, 0);
        assert_eq!(raw_window(0, first, count, 4), Some((first, 0, 0)));
        assert_eq!(elements_inside(first, count, 4, 182452224), 0);
        assert_eq!(
            refusal(DXGI_FORMAT_R32_TYPELESS, first, count, true, 4, 182452224),
            buffer_null::NO_ELEMENTS
        );
        assert_eq!(elements_inside(182452224 / 4, 16, 4, 182452224), 16);
        assert_eq!(elements_inside(182452224 / 4 - 1, 16, 4, 182452224), 1);
    }

    #[test]
    fn integer_typed_buffer_views_are_marked_in_the_table_of_strides() {
        use leila_shader::emit::{VIEW_INTEGER, VIEW_SIGNED, VIEW_STRIDE_BITS};
        let uav = |format, stride, flags| View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));
        let srv = |format| View::Shader(0, Some([format, 1, 0x1688, 0, 0, 0, 64, 0, 0, 0]));
        assert_eq!(view_kind(&uav(12, 0, 0)), VIEW_INTEGER, "R16G16B16A16_UINT");
        assert_eq!(view_kind(&uav(57, 0, 0)), VIEW_INTEGER, "R16_UINT");
        assert_eq!(view_kind(&uav(59, 0, 0)), VIEW_INTEGER | VIEW_SIGNED, "R16_SINT");
        assert_eq!(view_kind(&uav(10, 0, 0)), 0, "R16G16B16A16_FLOAT");
        assert_eq!(view_kind(&uav(58, 0, 0)), 0, "R16_SNORM");
        assert_eq!(view_kind(&uav(39, 0, 1)), 0, "raw");
        assert_eq!(view_kind(&uav(0, 16, 0)), 0, "structured");
        assert_eq!(view_kind(&View::Constant(0, 256)), 0, "constant");
        assert_eq!(view_stride(&uav(12, 0, 0)), Some(8));
        assert_eq!(view_kind(&srv(12)), VIEW_INTEGER, "an SRV of R16G16B16A16_UINT");
        assert_eq!(view_stride(&srv(12)), Some(8));
        let word = view_stride(&uav(59, 0, 0)).unwrap_or(0) | view_kind(&uav(59, 0, 0));
        assert_eq!(word & VIEW_STRIDE_BITS, 2, "R16_SINT's stride under the marks");
        assert_eq!(VIEW_STRIDE_BITS & (VIEW_INTEGER | VIEW_SIGNED), 0);
    }

    #[test]
    fn a_null_unordered_buffer_view_is_raw_where_its_view_is() {
        let uav = |format, stride, flags| View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));
        let placed = |format, stride, flags| {
            let mut d = [0u32; 16];
            d[..10].copy_from_slice(&[format, 1, 0, 0, 64, stride, 0, 0, flags, 0]);
            let mut resource = [0u32; 14];
            resource[0] = 1;
            View::Placed(true, resource, d)
        };
        let is_raw = |d: D3D12_UNORDERED_ACCESS_VIEW_DESC| {
            assert_eq!(d.ViewDimension, D3D12_UAV_DIMENSION_BUFFER);
            let b = unsafe { d.Anonymous.Buffer };
            let raw = b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
            if raw {
                assert_eq!(d.Format, DXGI_FORMAT_R32_TYPELESS, "a raw view is R32_TYPELESS");
                assert!(b.NumElements > 0);
            } else {
                assert_ne!(d.Format, DXGI_FORMAT_UNKNOWN, "a typed view has a format");
            }
            raw
        };
        assert!(is_raw(null_uav_buffer_desc(&uav(39, 0, 1))), "raw (R32_TYPELESS, RAW)");
        assert!(is_raw(null_uav_buffer_desc(&uav(0, 16, 0))), "structured");
        assert!(is_raw(null_uav_buffer_desc(&placed(39, 0, 1))), "placed raw");
        assert!(is_raw(null_uav_buffer_desc(&placed(0, 8, 0))), "placed structured");
        assert!(!is_raw(null_uav_buffer_desc(&uav(42, 0, 0))), "typed R32_UINT");
        assert!(!is_raw(null_uav_buffer_desc(&uav(2, 0, 0))), "typed R32G32B32A32_FLOAT");
        assert_ne!(null_kind_for(&uav(39, 0, 1)), null_kind_for(&uav(42, 0, 0)));
        assert_eq!(null_kind_for(&uav(0, 16, 0)), null_kind_for(&uav(39, 0, 1)));
        assert_eq!(null_kind_for(&uav(12, 0, 0)), null_kind_for(&uav(42, 0, 0)));
        let bare = View::Unordered(0, 0, None);
        assert!(is_raw(null_uav_buffer_desc(&bare)), "no description");
        assert_eq!(null_kind_buf_uav(&bare), NULL_KIND_BUF_UAV_RAW);
        assert_eq!(null_kind_buf_uav(&uav(39, 0, 1)), NULL_KIND_BUF_UAV_RAW);
        assert_eq!(null_kind_buf_uav(&uav(42, 0, 0)), NULL_KIND_BUF_UAV);
    }

    fn unordered(format: u32, dimension: u32) -> View {
        View::Unordered(0, 0, Some([format, dimension, 0, 0, 0, 0, 0, 0, 0, 0]))
    }

    fn null_unordered(view: &View) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
        let (buffer, dimension) = match view {
            View::Unordered(_, _, desc) => (desc.is_some_and(|d| d[1] == 1), desc.map(|d| d[1])),
            View::Placed(true, resource, desc) => (resource[0] == 1, Some(desc[1])),
            _ => panic!("not an unordered view"),
        };
        if buffer { null_uav_buffer_desc(view) } else { null_uav_desc(dimension, unordered_format(view)) }
    }

    fn words(desc: &D3D12_UNORDERED_ACCESS_VIEW_DESC) -> [u32; 9] {
        let mut words = [0; 9];
        words.copy_from_slice(&view_words(desc)[..9]);
        words
    }

    const RAW_NULL: [u32; 9] = [39, 1, 0, 0, 1, 0, 0, 0, 1];

    #[test]
    fn a_view_format_has_the_channel_class_shaders_take_it_in() {
        use Channels::{Float, Signed, Unsigned};
        use leila_shader::emit::{VIEW_INTEGER, VIEW_SIGNED};
        let all = |formats: &[u32], class| {
            for &f in formats {
                assert_eq!(channels(f), class, "format {f}");
            }
        };
        all(&[2, 6, 10, 16, 26, 34, 41, 54, 67, 116, 117], Some(Float));
        all(&[11, 24, 28, 35, 49, 56, 61, 65, 85, 86, 87, 88, 115], Some(Float));
        all(&[13, 31, 37, 51, 58, 63], Some(Float));
        all(&[29, 91, 93], Some(Float));
        all(&[3, 7, 12, 17, 25, 30, 36, 42, 50, 57, 62], Some(Unsigned));
        all(&[4, 8, 14, 18, 32, 38, 43, 52, 59, 64], Some(Signed));
        all(&[20, 21, 40, 45, 46, 55, 118, 119], Some(Float));
        all(&[22, 47, 120], Some(Unsigned));
        all(&[1, 5, 9, 15, 19, 23, 27, 33, 39, 44, 48, 53, 60, 90, 92], Some(Float));
        all(&[0, 66, 68, 69], None);
        all(&(70..=84).chain(94..=114).chain(121..=300).collect::<Vec<_>>(), None);
        for f in (0..=255).filter(|f| ![22, 47, 120].contains(f)) {
            let marks = match channels(f) {
                Some(Unsigned) => VIEW_INTEGER,
                Some(Signed) => VIEW_INTEGER | VIEW_SIGNED,
                _ => 0,
            };
            assert_eq!(view_kind(&unordered(f, 1)), marks, "format {f}");
        }
    }

    #[test]
    fn a_null_unordered_view_has_the_dimension_and_channel_class_of_its_view() {
        let rest = |dimension: u32| -> [u32; 8] {
            match dimension {
                3 | 5 => [dimension, 0, 0, 1, 0, 0, 0, 0],
                8 => [dimension, 0, 0, u32::MAX, 0, 0, 0, 0],
                _ => [dimension, 0, 0, 0, 0, 0, 0, 0],
            }
        };
        for dimension in [1, 2, 3, 4, 5, 8] {
            let float = [10, 26, 28, 29, 58, 86, 40, 39, 27].map(|f| (f, DXGI_FORMAT_R32_FLOAT));
            let unsigned = [42, 12, 62, 47, 43, 14].map(|f| (f, DXGI_FORMAT_R32_UINT));
            for (format, null) in float.into_iter().chain(unsigned) {
                let desc = null_unordered(&unordered(format, dimension));
                assert_eq!(desc.Format, null, "format {format}, dimension {dimension}");
                assert_eq!(words(&desc)[1..], rest(dimension), "format {format}, dimension {dimension}");
            }
        }
        let placed = |resource_dimension: u32, resource_format: u32, format: u32, dimension: u32| {
            let mut resource = [0u32; 14];
            (resource[0], resource[8]) = (resource_dimension, resource_format);
            let mut desc = [0u32; 16];
            (desc[0], desc[1]) = (format, dimension);
            View::Placed(true, resource, desc)
        };
        let (float, unsigned) = (DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT);
        assert_eq!(null_unordered(&placed(3, 10, 0, 4)).Format, float, "the resource's R16G16B16A16_FLOAT");
        assert_eq!(null_unordered(&placed(3, 10, 42, 4)).Format, unsigned, "the view's R32_UINT");
        assert_eq!(null_unordered(&placed(4, 42, 10, 8)).Format, float, "the view's R16G16B16A16_FLOAT");
        assert_eq!(null_unordered(&placed(4, 42, 10, 8)).ViewDimension, D3D12_UAV_DIMENSION_TEXTURE3D);
        assert_eq!(null_unordered(&placed(1, 0, 2, 1)).Format, float, "a typed buffer view, R32G32B32A32_FLOAT");
        assert_eq!(null_unordered(&placed(1, 0, 2, 1)).ViewDimension, D3D12_UAV_DIMENSION_BUFFER);
    }

    #[test]
    fn a_null_unordered_view_of_no_known_channel_class_is_unsigned_as_before() {
        const R32_UINT: u32 = 42;
        assert_eq!(unordered_format(&View::Unordered(0, 0, None)), None);
        assert_eq!(words(&null_uav_desc(None, None)), [R32_UINT, 4, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(words(&null_uav_buffer_desc(&View::Unordered(0, 0, None))), RAW_NULL);
        assert_eq!(words(&null_unordered(&unordered(0, 2))), [R32_UINT, 2, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(words(&null_unordered(&unordered(0, 3))), [R32_UINT, 3, 0, 0, 1, 0, 0, 0, 0]);
        assert_eq!(words(&null_unordered(&unordered(0, 4))), [R32_UINT, 4, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(words(&null_unordered(&unordered(0, 5))), [R32_UINT, 5, 0, 0, 1, 0, 0, 0, 0]);
        assert_eq!(words(&null_unordered(&unordered(0, 8))), [R32_UINT, 8, 0, 0, u32::MAX, 0, 0, 0, 0]);
        assert_eq!(words(&null_unordered(&unordered(0, 0))), [R32_UINT, 4, 0, 0, 0, 0, 0, 0, 0]);
        for format in [71, 77, 95, 98, 103, 200, u32::MAX] {
            for dimension in [1, 2, 3, 4, 5, 8] {
                let desc = null_unordered(&unordered(format, dimension));
                assert_eq!(desc.Format, DXGI_FORMAT_R32_UINT, "format {format}, dimension {dimension}");
            }
            assert_eq!(null_kind_buf_uav(&unordered(format, 1)), NULL_KIND_BUF_UAV, "format {format}");
        }
        let raw = View::Unordered(0, 0, Some([39, 1, 0, 0, 64, 0, 0, 0, 1, 0]));
        let structured = View::Unordered(0, 0, Some([0, 1, 0, 0, 64, 16, 0, 0, 0, 0]));
        assert_eq!(words(&null_unordered(&raw)), RAW_NULL);
        assert_eq!(words(&null_unordered(&structured)), RAW_NULL);
    }

    #[test]
    fn a_null_unordered_view_is_in_no_format_the_host_refuses() {
        for format in (0..=300).chain([u32::MAX]) {
            for dimension in 0..=12 {
                let desc = null_unordered(&unordered(format, dimension));
                let raw = dimension == 1 && words(&desc) == RAW_NULL;
                assert!(
                    raw || matches!(desc.Format, DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_R32_UINT),
                    "format {format}, dimension {dimension}: {:?}",
                    desc.Format
                );
            }
            for (stride, flags) in [(0, 1), (16, 0), (16, 1)] {
                let view = View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));
                assert_eq!(words(&null_unordered(&view)), RAW_NULL, "format {format}");
            }
        }
    }

    #[test]
    fn null_kinds_are_distinct_and_tell_float_channels_from_unsigned() {
        let kinds = [
            NULL_KIND_OTHER,
            NULL_KIND_CBV,
            NULL_KIND_BUF_SRV,
            NULL_KIND_BUF_UAV,
            NULL_KIND_DEFAULT_SRV,
            NULL_KIND_BUF_UAV_RAW,
            NULL_KIND_BUF_UAV_FLOAT,
        ];
        for (i, a) in kinds.iter().enumerate() {
            assert!(kinds[i + 1..].iter().all(|b| a != b), "kind {a} twice");
        }
        let raw = View::Unordered(0, 0, Some([39, 1, 0, 0, 64, 0, 0, 0, 1, 0]));
        assert_eq!(null_kind_for(&unordered(10, 1)), NULL_KIND_BUF_UAV_FLOAT);
        assert_eq!(null_kind_for(&unordered(28, 1)), NULL_KIND_BUF_UAV_FLOAT);
        assert_eq!(null_kind_for(&unordered(12, 1)), NULL_KIND_BUF_UAV);
        assert_eq!(null_kind_for(&unordered(43, 1)), NULL_KIND_BUF_UAV);
        assert_eq!(null_kind_for(&raw), NULL_KIND_BUF_UAV_RAW);
        let mut resource = [0u32; 14];
        resource[0] = 1;
        let placed = |format: u32| {
            let mut desc = [0u32; 16];
            (desc[0], desc[1]) = (format, 1);
            View::Placed(true, resource, desc)
        };
        assert_eq!(null_kind_for(&placed(10)), NULL_KIND_BUF_UAV_FLOAT);
        assert_eq!(null_kind_for(&placed(12)), NULL_KIND_BUF_UAV);
        for format in 0..=300 {
            for (stride, flags) in [(0, 0), (0, 1), (16, 0)] {
                let view = View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));
                let desc = null_uav_buffer_desc(&view);
                let kind = match desc.Format {
                    DXGI_FORMAT_R32_TYPELESS => NULL_KIND_BUF_UAV_RAW,
                    DXGI_FORMAT_R32_FLOAT => NULL_KIND_BUF_UAV_FLOAT,
                    _ => NULL_KIND_BUF_UAV,
                };
                assert_eq!(null_kind_for(&view), kind, "format {format}, stride {stride}, flags {flags}");
            }
        }
        assert_eq!(null_kind_for(&unordered(10, 4)), NULL_KIND_OTHER);
    }

    #[test]
    fn gbv_uav_channel_class_float_expected_uint_in_descriptor() {
        let class = |view: &View| channels(null_unordered(view).Format.0 as u32);
        for format in [2, 10, 41] {
            assert_eq!(class(&unordered(format, 1)), Some(Channels::Float), "format {format}");
        }
        for format in [10, 26, 28, 86] {
            for dimension in [4, 5, 8] {
                assert_eq!(class(&unordered(format, dimension)), Some(Channels::Float), "format {format}");
            }
        }
        assert_eq!(class(&unordered(40, 4)), Some(Channels::Float));
    }

    #[test]
    fn gbv_uav_channel_class_uint_expected_meets_an_unsigned_null() {
        for format in [42, 17, 12, 57, 43, 14] {
            for dimension in [1, 2, 3, 4, 5, 8] {
                let desc = null_unordered(&unordered(format, dimension));
                assert_eq!(channels(desc.Format.0 as u32), Some(Channels::Unsigned), "format {format}");
            }
        }
    }

    #[test]
    fn gbv_srv_channel_class_uint_in_descriptor_is_no_null_view() {
        let float = |desc: D3D12_SHADER_RESOURCE_VIEW_DESC| channels(desc.Format.0 as u32) == Some(Channels::Float);
        assert!(float(null_view_desc()));
        for format in [28, 42, 14, 62, 0, 98] {
            for dimension in 2..=10 {
                let desc = null_like_desc(&[format, dimension, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
                assert!(float(desc), "format {format}, dimension {dimension}");
                assert_eq!(desc.ViewDimension.0 as u32, dimension);
            }
            for dimension in [0, 1, 11] {
                assert!(null_like_desc(&[format, dimension, 0, 0, 0, 0, 0, 0, 0, 0]).is_none());
            }
        }
        let buffer = null_buffer_view_desc();
        assert_eq!(buffer.Format, DXGI_FORMAT_R32_TYPELESS);
        assert_ne!(unsafe { buffer.Anonymous.Buffer }.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0, 0);
    }

    #[test]
    #[ignore = "requires D3D12 with the debug layer (Graphics Tools)"]
    fn the_host_takes_every_null_view_description() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::core::Interface;
        const CHILD: &str = "LEILA_TEST_DEBUG_LAYER_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let out =
                std::process::Command::new(std::env::current_exe().expect("this test binary"))
                    .args([
                        "--exact",
                        "descriptor::host::tests::the_host_takes_every_null_view_description",
                        "--ignored",
                        "--test-threads=1",
                    ])
                    .env(CHILD, "1")
                    .output()
                    .expect("the test binary started again");
            let said = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(out.status.success() && said.contains("1 passed;"), "{said}");
            return;
        }
        unsafe {
            let mut debug: Option<ID3D12Debug> = None;
            D3D12GetDebugInterface(&mut debug).expect("the debug layer");
            debug.expect("the debug layer").EnableDebugLayer();
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("a device");
            let device = device.expect("a device");
            let queue: ID3D12InfoQueue = device.cast().expect("the debug layer's messages");
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .expect("a view heap");
            let at = heap.GetCPUDescriptorHandleForHeapStart();
            let said = |what: std::fmt::Arguments| {
                let n = queue.GetNumStoredMessages();
                assert!(n == 0 && device.GetDeviceRemovedReason().is_ok(), "{what}: {n} messages");
            };
            queue.ClearStoredMessages();
            let shader = |desc: &D3D12_SHADER_RESOURCE_VIEW_DESC| {
                device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(desc), at)
            };
            shader(&null_view_desc());
            shader(&null_buffer_view_desc());
            said(format_args!("the null views of no description"));
            for format in (0..=300).chain([u32::MAX]) {
                for dimension in 0..=12 {
                    let desc = null_unordered(&unordered(format, dimension));
                    device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&desc), at);
                    said(format_args!("the null of an unordered view, format {format}, dimension {dimension}"));
                    if let Some(desc) = null_like_desc(&[format, dimension, 0, 0, 0, 0, 0, 0, 0, 0]) {
                        shader(&desc);
                        said(format_args!("the null of a shader view, format {format}, dimension {dimension}"));
                    }
                }
                for (stride, flags) in [(0, 1), (16, 0)] {
                    let view = View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));
                    let desc = null_unordered(&view);
                    device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&desc), at);
                    said(format_args!("the null of an untyped unordered buffer view, format {format}"));
                }
            }
        }
    }

    #[test]
    fn copy_memo_defaults_off_and_honors_enable_values() {
        assert!(!parse_copy_memo(None));
        assert!(!parse_copy_memo(Some("")));
        assert!(!parse_copy_memo(Some("0")));
        assert!(!parse_copy_memo(Some("off")));
        assert!(!parse_copy_memo(Some("FALSE")));
        assert!(!parse_copy_memo(Some(" no ")));
        assert!(!parse_copy_memo(Some("invalid")));

        assert!(parse_copy_memo(Some("1")));
        assert!(parse_copy_memo(Some("on")));
        assert!(parse_copy_memo(Some("TRUE")));
        assert!(parse_copy_memo(Some(" yes ")));
    }

    #[test]
    fn copy_memo_weak_does_not_pin_strong_count_and_falls_back_after_eviction() {
        use std::sync::Arc;

        let mut memo: CopyMemo<u64> = CopyMemo::default();
        let owner = Arc::new(42u64);
        assert_eq!(Arc::strong_count(&owner), 1);

        let mut misses = 0u32;
        let mut hits = 0u32;

        {
            let v1 = memo
                .get_or_insert_with(0x1000, 1, 10, 0xA000, 64, || 1, || 10, |_| hits += 1, |_, _| {
                    misses += 1;
                    Some(owner.clone())
                })
                .expect("cached entry");
            assert_eq!(*v1, 42);
            assert_eq!(Arc::strong_count(&owner), 2);
        }
        assert_eq!(Arc::strong_count(&owner), 1, "CopyMemo must not pin Arc strong_count above 1");
        assert_eq!((misses, hits), (1, 0));

        {
            let v2 = memo
                .get_or_insert_with(0x1000, 1, 10, 0xA000, 64, || 1, || 10, |_| hits += 1, |_, _| {
                    misses += 1;
                    Some(Arc::new(999))
                })
                .expect("cache hit");
            assert_eq!(*v2, 42);
            assert!(Arc::ptr_eq(&v2, &owner));
        }
        assert_eq!(Arc::strong_count(&owner), 1, "CopyMemo hit must leave Arc strong_count at 1");
        assert_eq!((misses, hits), (1, 1));

        drop(owner);

        let replacement = Arc::new(99u64);
        {
            let v3 = memo
                .get_or_insert_with(0x1000, 1, 10, 0xA000, 64, || 1, || 10, |_| hits += 1, |_, _| {
                    misses += 1;
                    Some(replacement.clone())
                })
                .expect("fallback after eviction");
            assert_eq!(*v3, 99);
            assert!(Arc::ptr_eq(&v3, &replacement));
        }
        assert_eq!(Arc::strong_count(&replacement), 1);
        assert_eq!((misses, hits), (2, 1));
        assert_eq!(memo.filled, 1);

        drop(replacement);
        let gone = memo.get_or_insert_with(0x1000, 1, 10, 0xA000, 64, || 1, || 10, |_| hits += 1, |_, _| {
            misses += 1;
            None
        });
        assert!(gone.is_none());
        assert_eq!(memo.filled, 0);
        assert_eq!((misses, hits), (3, 1));
    }

    #[test]
    fn copy_memo_invalidates_on_list_seq_frame_clear_and_nested_scope() {
        use std::sync::Arc;

        let mut memo: CopyMemo<u64> = CopyMemo::default();
        let a = Arc::new(10u64);
        let b = Arc::new(20u64);
        let c = Arc::new(30u64);
        let d = Arc::new(40u64);
        let mut misses = 0u32;
        let mut hits = 0u32;

        let v1 = memo.get_or_insert_with(0x1000, 1, 10, 0xA000, 64, || 1, || 10, |_| hits += 1, |_, _| {
            misses += 1;
            Some(a.clone())
        });
        assert_eq!(v1.as_deref(), Some(&10));

        let none = memo.get_or_insert_with(0x1000, 1, 10, 0xB000, 64, || 1, || 10, |_| hits += 1, |_, _| {
            misses += 1;
            None
        });
        assert!(none.is_none());

        let v2 = memo.get_or_insert_with(0x1000, 2, 10, 0xA000, 64, || 2, || 10, |_| hits += 1, |_, _| {
            misses += 1;
            Some(b.clone())
        });
        assert_eq!(v2.as_deref(), Some(&20));

        let v3 = memo.get_or_insert_with(0x1000, 2, 11, 0xA000, 64, || 2, || 11, |_| hits += 1, |_, _| {
            misses += 1;
            Some(c.clone())
        });
        assert_eq!(v3.as_deref(), Some(&30));

        let v4 = memo.get_or_insert_with(0x2000, 2, 11, 0xA000, 64, || 2, || 11, |_| hits += 1, |_, _| {
            misses += 1;
            Some(d.clone())
        });
        assert_eq!(v4.as_deref(), Some(&40));
        assert_eq!((misses, hits), (5, 0));

        memo.clear_for(0x1000);
        assert_eq!(memo.filled, 1);
        memo.clear_for(0x2000);
        assert_eq!(memo.filled, 0);

        assert_eq!(MEMO_LIST.get(), 0);
        {
            let _off = memo_scope_with(0x9999, false);
            assert_eq!(MEMO_LIST.get(), 0);
        }
        assert_eq!(MEMO_LIST.get(), 0);

        {
            let _outer = memo_scope_with(0x1111, true);
            assert_eq!(MEMO_LIST.get(), 0x1111);
            {
                let _inner = memo_scope_with(0x2222, true);
                assert_eq!(MEMO_LIST.get(), 0x2222);
            }
            assert_eq!(MEMO_LIST.get(), 0x1111);
        }
        assert_eq!(MEMO_LIST.get(), 0);
    }

    #[test]
    fn copy_memo_rejects_stale_hit_after_concurrent_stage_change() {
        use std::sync::{
            Arc, Barrier, Mutex,
            atomic::{AtomicU64, Ordering},
        };

        let live_before = crate::descriptor::stage::seq();
        crate::descriptor::stage::changed(0xA000, 0xA040);
        assert!(crate::descriptor::stage::seq() > live_before);

        let seq = Arc::new(AtomicU64::new(1));
        let old_arc = Arc::new(100u64);
        let new_arc = Arc::new(200u64);
        let pinned_old = old_arc.clone();
        let mapping = Arc::new(Mutex::new(old_arc));

        let mut memo: CopyMemo<u64> = CopyMemo::default();
        let mut hits = 0u32;
        let mut misses = 0u32;

        {
            let s0 = seq.load(Ordering::SeqCst);
            let primed = memo
                .get_or_insert_with(
                    0x1000,
                    s0,
                    10,
                    0xA000,
                    64,
                    || seq.load(Ordering::SeqCst),
                    || 10,
                    |_| hits += 1,
                    |_, _| {
                        misses += 1;
                        Some(mapping.lock().unwrap().clone())
                    },
                )
                .expect("primed entry");
            assert!(Arc::ptr_eq(&primed, &pinned_old));
        }
        assert_eq!((misses, hits, memo.filled), (1, 0, 1));

        let sampled_seq = Arc::new(Barrier::new(2));
        let remapped = Arc::new(Barrier::new(2));

        std::thread::scope(|scope| {
            let seq_w = seq.clone();
            let map_w = mapping.clone();
            let new_w = new_arc.clone();
            let b_sampled = sampled_seq.clone();
            let b_remapped = remapped.clone();
            let writer = scope.spawn(move || {
                b_sampled.wait();
                {
                    let mut guard = map_w.lock().unwrap();
                    *guard = new_w;
                    seq_w.fetch_add(1, Ordering::SeqCst);
                }
                b_remapped.wait();
            });

            let seq_before = seq.load(Ordering::SeqCst);
            assert_eq!(seq_before, 1);
            sampled_seq.wait();
            remapped.wait();

            assert_eq!(Arc::strong_count(&pinned_old), 1);
            let got = memo
                .get_or_insert_with(
                    0x1000,
                    seq_before,
                    10,
                    0xA000,
                    64,
                    || seq.load(Ordering::SeqCst),
                    || 10,
                    |_| hits += 1,
                    |_, _| {
                        misses += 1;
                        Some(mapping.lock().unwrap().clone())
                    },
                )
                .expect("fallback lookup");
            assert!(Arc::ptr_eq(&got, &new_arc), "must return remapped shadow, not stale cached Arc");
            assert_eq!(*got, 200);
            assert_eq!(hits, 0, "stale hit must not run on_hit");
            assert_eq!(misses, 2, "stale hit must fall back to lookup");
            assert_eq!(memo.filled, 0, "stale cache must be cleared on sequence mismatch");
            assert_eq!(Arc::strong_count(&pinned_old), 1, "stale Arc must not remain referenced");

            writer.join().unwrap();
        });

        let s_now = seq.load(Ordering::SeqCst);
        assert_eq!(s_now, 2);
        let fresh = memo
            .get_or_insert_with(
                0x1000,
                s_now,
                10,
                0xA000,
                64,
                || seq.load(Ordering::SeqCst),
                || 10,
                |_| hits += 1,
                |_, _| {
                    misses += 1;
                    Some(mapping.lock().unwrap().clone())
                },
            )
            .expect("populate at new seq");
        assert!(Arc::ptr_eq(&fresh, &new_arc));
        let cached = memo
            .get_or_insert_with(
                0x1000,
                s_now,
                10,
                0xA000,
                64,
                || seq.load(Ordering::SeqCst),
                || 10,
                |_| hits += 1,
                |_, _| {
                    misses += 1;
                    None
                },
            )
            .expect("hit at new seq");
        assert!(Arc::ptr_eq(&cached, &new_arc));
        assert_eq!((misses, hits, memo.filled), (3, 1, 1));
    }

    #[test]
    fn copy_memo_does_not_cache_stale_miss_after_concurrent_stage_change() {
        use std::sync::{
            Arc, Barrier, Mutex,
            atomic::{AtomicU64, Ordering},
        };

        let seq = Arc::new(AtomicU64::new(1));
        let old_arc = Arc::new(10u64);
        let new_arc = Arc::new(20u64);
        let pinned_old = old_arc.clone();
        let mapping = Arc::new(Mutex::new(old_arc));

        let mut memo: CopyMemo<u64> = CopyMemo::default();
        let mut hits = 0u32;
        let mut misses = 0u32;

        let entered_lookup = Arc::new(Barrier::new(2));
        let remapped = Arc::new(Barrier::new(2));

        std::thread::scope(|scope| {
            let seq_w = seq.clone();
            let map_w = mapping.clone();
            let new_w = new_arc.clone();
            let b_entered = entered_lookup.clone();
            let b_remapped = remapped.clone();
            let writer = scope.spawn(move || {
                b_entered.wait();
                {
                    let mut guard = map_w.lock().unwrap();
                    *guard = new_w;
                    seq_w.fetch_add(1, Ordering::SeqCst);
                }
                b_remapped.wait();
            });

            let seq_before = seq.load(Ordering::SeqCst);
            let got = memo
                .get_or_insert_with(
                    0x1000,
                    seq_before,
                    10,
                    0xA000,
                    64,
                    || seq.load(Ordering::SeqCst),
                    || 10,
                    |_| hits += 1,
                    |_, _| {
                        misses += 1;
                        let snapshot = mapping.lock().unwrap().clone();
                        entered_lookup.wait();
                        remapped.wait();
                        Some(snapshot)
                    },
                )
                .expect("in-flight lookup result");
            assert!(Arc::ptr_eq(&got, &pinned_old));
            assert_eq!(
                memo.filled, 0,
                "must not insert lookup result when stage sequence advanced mid-lookup"
            );

            writer.join().unwrap();
        });

        let s_now = seq.load(Ordering::SeqCst);
        assert_eq!(s_now, 2);
        let next = memo
            .get_or_insert_with(
                0x1000,
                s_now,
                10,
                0xA000,
                64,
                || seq.load(Ordering::SeqCst),
                || 10,
                |_| hits += 1,
                |_, _| {
                    misses += 1;
                    Some(mapping.lock().unwrap().clone())
                },
            )
            .expect("fresh lookup at seq 2");
        assert!(Arc::ptr_eq(&next, &new_arc));
        assert_eq!((misses, hits, memo.filled), (2, 0, 1));
    }

    #[test]
    fn a_released_slot_taken_again_keeps_the_new_takers_resource() {
        use std::sync::{Arc, Barrier};
        const ROUNDS: usize = 20_000;
        let next = Arc::new(Mutex::new((0u32, Taken::new(1, 1))));
        let kept: Arc<Vec<Mutex<Option<usize>>>> = Arc::new(vec![Mutex::new(None)]);
        let barrier = Arc::new(Barrier::new(2));
        let releaser = {
            let (next, kept, barrier) = (Arc::clone(&next), Arc::clone(&kept), Arc::clone(&barrier));
            std::thread::spawn(move || {
                let mut retired = Vec::new();
                for round in 0..ROUNDS {
                    *kept[0].lock().unwrap() = Some(2 * round);
                    next.lock().unwrap().1.set_taken(0, true);
                    barrier.wait();
                    let mut count = 0;
                    retired.extend(give_back(&next, &kept, 0, 1, 0, 1, |given| count = given));
                    assert_eq!(count, 1);
                    barrier.wait();
                    barrier.wait();
                }
                retired
            })
        };
        let mut lost = 0;
        for round in 0..ROUNDS {
            barrier.wait();
            loop {
                let mut guard = next.lock().unwrap();
                if !guard.1.is_taken(0) {
                    guard.1.set_taken(0, true);
                    break;
                }
                drop(guard);
                std::hint::spin_loop();
            }
            let old = kept[0].lock().unwrap().replace(2 * round + 1);
            assert_ne!(old, Some(2 * round + 1));
            barrier.wait();
            if *kept[0].lock().unwrap() != Some(2 * round + 1) {
                lost += 1;
            }
            barrier.wait();
        }
        let retired = releaser.join().unwrap();
        assert_eq!(lost, 0, "the new taker's resource was taken from it");
        assert!(retired.iter().all(|r| r % 2 == 0), "a new taker's resource was retired");
        assert!(retired.len() <= ROUNDS);
    }

    #[test]
    fn give_back_counts_and_empties_only_taken_slots() {
        let mut taken = Taken::new(4, 0);
        for (i, bit) in [true, false, true, true].into_iter().enumerate() {
            taken.set_taken(i, bit);
        }
        let next = Mutex::new((0u32, taken));
        let kept: Vec<Mutex<Option<u32>>> = (0..6).map(|i| Mutex::new(Some(i))).collect();
        let mut count = 0;
        let old = give_back(&next, &kept, 2, 4, 0, 3, |given| count = given);
        assert_eq!((count, old), (2, vec![2, 4]));
        assert_eq!(*kept[3].lock().unwrap(), Some(3), "a free slot keeps what it had");
        let now: Vec<bool> = {
            let guard = next.lock().unwrap();
            (0..4).map(|i| guard.1.is_taken(i)).collect()
        };
        assert_eq!(now, [false, false, false, true]);
        let old = give_back(&next, &kept, 2, 4, 3, u32::MAX, |given| count = given);
        assert_eq!((count, old), (1, vec![5]));
        let old = give_back(&next, &kept, 2, 4, 9, 1, |_| panic!("nothing to give back"));
        assert!(old.is_empty());
    }

    #[test]
    fn only_sampler_records_are_samplers_in_a_heap_of_views() {
        assert!(sampler_in_views(&View::Sampler([0; 13]), "test"));
        assert!(sampler_in_views(&View::ConsoleSampler([0; 27]), "test"));
        assert!(!sampler_in_views(&View::Constant(0, 256), "test"));
        assert!(!sampler_in_views(&View::Shader(0, None), "test"));
        assert!(!sampler_in_views(&View::Unordered(0, 0, None), "test"));
    }

    #[test]
    #[ignore = "requires D3D12 with the debug layer (Graphics Tools); run alone"]
    fn a_sampler_record_in_a_heap_of_views_makes_no_sampler() {
        unsafe { std::env::set_var("LEILA_D3D12_DEBUG", "1") };
        let host = host().expect("a D3D12 host");
        let heap = HostHeap::new(false, 64).expect("a host view heap");
        let _ = host.log_messages();
        for (index, view) in [(1, View::Sampler([0; 13])), (2, View::ConsoleSampler([0; 27]))] {
            assert!(heap.make_held(index, &view).is_none());
            assert_eq!(host.log_messages(), None, "make_held of {view:?}");
            let mut record = [0u32; 8];
            let handle = record.as_mut_ptr() as u64;
            assert!(super::super::write_record(handle, view.clone()));
            for by in [By::Write, By::Draw, By::Drain] {
                let read = heap.make_from(index + 8, handle, by, false, true);
                assert!(matches!(read, Some(View::Sampler(_) | View::ConsoleSampler(_))), "{read:?}");
                assert_eq!(host.log_messages(), None, "make_from by {by:?} of {view:?}");
            }
        }
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
        unsafe { host.device.CreateShaderResourceView(None::<&ID3D12Resource>, None, heap.cpu(0)) };
        assert!(host.log_messages().is_some(), "the debug layer is not on: the test told nothing");
    }

    #[test]
    #[ignore = "needs a D3D12 device; a timing"]
    fn draws_take_ready_slots_and_see_a_record_written_anew() {
        let _host = host().expect("a D3D12 host");
        let heap = HostHeap::new(false, 64).expect("a host view heap");
        let mut records = [[0u32; 8]; 4];
        let handles: Vec<u64> = records.iter_mut().map(|r| r.as_mut_ptr() as u64).collect();
        for &handle in &handles {
            assert!(super::super::write_record(handle, View::Shader(0, None)));
        }
        let calls = 200_000u32;
        let started = std::time::Instant::now();
        std::thread::scope(|scope| {
            for t in 0..8u32 {
                let (heap, handles) = (&heap, &handles);
                scope.spawn(move || {
                    for k in 0..calls {
                        let at = ((k + t) % 4) as usize;
                        let view = heap.make_from(8 + at as u32, handles[at], By::Draw, false, true);
                        assert!(matches!(view, Some(View::Shader(0, None))), "{view:?}");
                    }
                });
            }
        });
        let ns = started.elapsed().as_nanos() as f64 / f64::from(8 * calls);
        println!("LEILA_VIEW_READY={}: {ns:.1} ns a draw's making (8 threads, 4 slots)", view_ready());
        assert!(super::super::write_record(handles[0], View::Unordered(0, 0, None)));
        let view = heap.make_from(8, handles[0], By::Draw, false, true);
        assert!(matches!(view, Some(View::Unordered(0, 0, None))), "{view:?}");
        let key = heap.made[8].load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(heap.ready[8].load(std::sync::atomic::Ordering::Relaxed), if view_ready() { key } else { 0 });
    }

    #[test]
    fn same_key_streaming_remakes_never_publish_a_draw_hit() {
        let key = 1u64 << 32 | 3;
        let mut texture = [0; 14];
        texture[0] = 3;
        let mut buffer = [0; 14];
        buffer[0] = 1;
        for view in [
            View::Placed(false, texture, [0; 16]),
            View::Placed(false, buffer, [0; 16]),
            View::Shader(1, None),
            View::Unordered(1, 0, None),
            View::Constant(4096, 256),
        ] {
            assert_eq!(stable_ready_key(&view, key), 0);
        }
        assert_eq!(stable_ready_key(&View::Shader(0, None), key), key);
        assert_eq!(stable_ready_key(&View::Sampler([0; 13]), key), key);
    }

    #[test]
    fn format_support_is_cached_and_matches_the_device() {
        let Some(_host) = host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        for format in [
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R32_FLOAT,
            DXGI_FORMAT_R32_TYPELESS,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
        ] {
            let expected = query_format_support(format);
            let got = format_support(format);
            assert_eq!(got.0, expected.0, "format {}", format.0);
            assert_eq!(format_support(format).0, got.0, "format {} kept cached", format.0);
            assert_eq!(buffer_format_support(format).0, got.0);
            assert_eq!(
                typed_store(format.0 as u32),
                expected.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0,
                "typed store for format {}",
                format.0
            );
        }
        let past = DXGI_FORMAT(300);
        let expected = query_format_support(past);
        assert_eq!(format_support(past).0, expected.0);
        assert_eq!(
            typed_store(300),
            expected.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
        );
    }

    #[test]
    fn a_format_past_the_dxgi_values_is_refused_without_overflow() {
        for format in [DXGI_FORMAT(300), DXGI_FORMAT(u32::MAX as i32)] {
            assert!(!buffer_view_ok(format, 0, 16, 0, false, 4096, false), "format {}", format.0);
            assert!(!buffer_view_ok(format, 0, 16, 0, false, 4096, true), "format {}", format.0);
        }
    }

    #[test]
    fn null_fill_block_fits_a_sampler_heap() {
        assert!(fill_block(true) <= 2048);
        assert_eq!(fill_block(true), SAMPLERS);
        assert_eq!(fill_block(false), 1 << 16);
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
            let supports_buffer = support.Support1.0 & D3D12_FORMAT_SUPPORT1_BUFFER.0 != 0;
            if format == DXGI_FORMAT_D32_FLOAT || !crate::host::on_wine() {
                assert!(!supports_buffer, "format {} unexpectedly supports buffers", format.0);
            }
            assert_eq!(
                buffer_view_ok(format, 0, 16, 0, false, 4096, false),
                supports_buffer,
                "buffer validation disagrees with host format support for format {}",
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
        let expected_uav =
            crate::host::on_wine() || support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0;
        assert!(buffer_view_ok(format, 0, 16, 0, false, 4096, false));
        assert_eq!(buffer_view_ok(format, 0, 16, 0, false, 4096, true), expected_uav);
    }

    #[test]
    fn buffer_view_callers_validate_by_descriptor_type() {
        let Some(_) = host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        let format = DXGI_FORMAT_R32G32B32_FLOAT;
        let srv = D3D12_BUFFER_SRV { NumElements: 16, ..Default::default() };
        let uav = D3D12_BUFFER_UAV { NumElements: 16, ..Default::default() };
        assert!(buffer_srv_view_ok(format, &srv, 4096));
        assert_eq!(
            buffer_uav_view_ok(format, &uav, 4096),
            buffer_view_ok(format, 0, 16, 0, false, 4096, true),
        );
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
        for uav in [false, true] {
            assert!(buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, 0, 16, 0, true, 4096, uav));
            assert!(buffer_view_ok(DXGI_FORMAT_UNKNOWN, 0, 16, 16, false, 4096, uav));
        }
    }

    #[test]
    fn slots_let_go_of_what_is_over_and_of_nothing_else() {
        use windows::core::Interface;
        let Some(host) = host() else {
            eprintln!("no host GPU; skipped");
            return;
        };
        let heap = HostHeap::new(false, 64).expect("a host view heap");
        let buffer = || host.owned_title_buffer(1 << 16, None).expect("a buffer");
        let (old, live) = (buffer(), buffer());
        heap.keep(3, Some(old.clone()));
        heap.keep(9, Some(old.clone()));
        heap.keep(5, Some(live.clone()));
        heap.made[3].store(7, std::sync::atomic::Ordering::Relaxed);
        let before = crate::host::references(&old);
        assert_eq!(heap.let_go_ended(&|t| t.as_raw() == old.as_raw()), [3, 9]);
        assert!(!heap.keeps(3) && !heap.keeps(9) && heap.keeps(5));
        assert_eq!(heap.made[3].load(std::sync::atomic::Ordering::Relaxed), 0);
        assert!(heap.let_go_ended(&|t| t.as_raw() == old.as_raw()).is_empty());
        assert!(crate::host::references(&old) <= before);
        drop(live);
    }

    #[test]
    fn a_held_freed_buffer_slot_keeps_its_view_until_it_returns() {
        if host().is_none() {
            eprintln!("no host GPU; skipped");
            return;
        }
        let heap = HostHeap::new(false, 64).expect("a host view heap");
        let stride = |index: u32| {
            let (_, _, data) = heap.strides.as_ref().expect("a view heap has a table of strides");
            unsafe { (*data as *const u32).add(index as usize).read_volatile() }
        };
        let listed = |index: u32| heap.buffer_slots().contains(&index);
        let made = |index: u32| heap.made[index as usize].load(std::sync::atomic::Ordering::Relaxed);
        let view = View::Unordered(0, 0, Some([41, 1, 0, 0, 64, 0, 0, 0, 0, 0]));
        let (held, unheld, kept) = (5u32, 9u32, 7u32);
        let mut records = [[0u32; 8]; 3];
        let handles: Vec<u64> = records.iter_mut().map(|r| r.as_mut_ptr() as u64).collect();
        for (&index, &handle) in [held, unheld, kept].iter().zip(&handles) {
            assert!(super::super::write_record(handle, view.clone()));
            assert!(heap.make_from(index, handle, By::Draw, false, true).is_some());
            assert_ne!(made(index), 0, "slot {index} host descriptor made");
            assert_eq!(stride(index), 4, "slot {index} made");
            assert!(listed(index), "slot {index} made");
        }
        let (held_made, kept_made) = (made(held), made(kept));
        let _ = heap.buffer_changes();

        let free = |index: u32, handle: u64, hold: bool| {
            if hold {
                heap.buffer_slot_freeing(index);
            }
            unsafe { (handle as *mut u32).write_volatile(0) };
            heap.buffer_slot_freed(index);
        };
        free(held, handles[0], true);
        free(unheld, handles[1], false);
        let changes = heap.buffer_changes();
        assert!(!changes.contains(&held), "a held slot is no change while held: {changes:?}");
        assert!(changes.contains(&unheld), "a slot freed with no hold is a change: {changes:?}");
        assert!(!changes.contains(&kept), "{changes:?}");
        assert!(heap.buffer_slot_held(held));
        assert!(!heap.buffer_slot_held(unheld) && !heap.buffer_slot_held(kept));

        for (by, again) in [(By::Draw, false), (By::Drain, false), (By::Drain, true), (By::Write, true)] {
            assert!(heap.make_from(held, handles[0], by, again, true).is_none());
            assert_eq!(made(held), held_made, "held host descriptor nulled by {by:?}");
            assert_eq!(stride(held), 4, "held slot made by {by:?}");
            assert!(listed(held), "held slot made by {by:?}");
        }
        assert!(heap.make_from(unheld, handles[1], By::Draw, false, true).is_none());
        assert_eq!(made(unheld), 0, "unheld host descriptor must be nulled");
        assert_eq!(stride(unheld), 0);
        assert!(!listed(unheld));
        assert_eq!(made(kept), kept_made);
        assert_eq!(stride(kept), 4);
        assert!(listed(kept));

        heap.buffer_slot_returning(held);
        assert!(!heap.buffer_slot_held(held));
        let changes = heap.buffer_changes();
        assert!(changes.contains(&held), "a slot whose hold ended is a change: {changes:?}");
        assert!(!changes.contains(&kept), "{changes:?}");
        assert!(heap.make_from(held, handles[0], By::Drain, false, true).is_none());
        assert_eq!(made(held), 0, "returned host descriptor must be nulled");
        assert_eq!(stride(held), 0);
        assert!(!listed(held));
        assert_eq!(made(kept), kept_made);
        assert_eq!(stride(kept), 4);
        assert!(listed(kept));
    }
}

#[cfg(test)]
mod free_run_tests {
    use super::Taken;

    fn ring(taken: &str) -> Taken {
        let bits: Vec<bool> = taken.bytes().map(|b| b == b'x').collect();
        from_bools(&bits)
    }

    fn from_bools(bits: &[bool]) -> Taken {
        let mut taken = Taken::new(bits.len() as u32, 0);
        for (i, &bit) in bits.iter().enumerate() {
            taken.set_taken(i, bit);
        }
        taken
    }

    fn slow_free_run(taken: &[bool], next: usize, n: usize) -> Option<usize> {
        let len = taken.len();
        if n == 0 || n > len {
            return None;
        }
        let next = next.min(len);
        let back = if next == 0 { 0 } else { (next + n - 1).min(len) };
        let mut run = 0;
        let mut last = usize::MAX;
        for at in (next..len).chain(0..back) {
            if at != last.wrapping_add(1) {
                run = 0;
            }
            last = at;
            run = if taken[at] { 0 } else { run + 1 };
            if run == n {
                return Some(at + 1 - n);
            }
        }
        None
    }

    #[test]
    fn a_run_that_lies_across_next_is_found() {
        let t = ring("xx....xx");
        assert_eq!(t.free_run(2, 4), Some(2));
        assert_eq!(t.free_run(6, 4), Some(2));
        assert_eq!(t.free_run(2, 5), None);
        assert_eq!(ring("..xxxx..").free_run(6, 4), None);
        assert_eq!(ring("..xxxx..").free_run(0, 2), Some(0));
    }

    #[test]
    fn from_zero_and_from_elsewhere() {
        assert_eq!(ring(".x.x.x.x").free_run(0, 3), None);
        assert_eq!(ring("xxxxxxxx....").free_run(5, 3), Some(8));
        assert_eq!(ring("....xxxx").free_run(5, 3), Some(0));
        assert_eq!(ring("....xxxx").free_run(9, 3), Some(0));
    }

    #[test]
    fn nothing_free_or_too_long() {
        assert_eq!(ring("xxxx").free_run(1, 1), None);
        assert_eq!(ring("....").free_run(0, 5), None);
        assert_eq!(ring("....").free_run(0, 0), None);
        assert_eq!(ring("....").free_run(9, 4), Some(0));
    }

    #[test]
    fn taken_bits_keep_the_end_set_and_ignore_out_of_range() {
        let mut t = Taken::new(5, 2);
        assert!(t.is_taken(0) && t.is_taken(1) && !t.is_taken(2));
        assert!(!t.is_taken(5));
        t.set_taken(9, false);
        assert!(!t.is_taken(9));
        assert_eq!(t.free_run(0, 5), None);
        assert_eq!(t.free_run(2, 3), Some(2));
        t.take(2, 3);
        assert_eq!(t.free_run(0, 1), None);
        assert!(t.is_taken(4));
    }

    #[test]
    fn finds_the_same_run_as_the_slot_by_slot_search() {
        for len in 1..=8u32 {
            for mask in 0u32..(1 << len) {
                let bits: Vec<bool> = (0..len).map(|i| (mask >> i) & 1 != 0).collect();
                let taken = from_bools(&bits);
                for next in 0..=len as usize + 2 {
                    for n in 0..=5 {
                        assert_eq!(
                            taken.free_run(next, n),
                            slow_free_run(&bits, next, n),
                            "len {len} mask {mask:#x} next {next} n {n}"
                        );
                    }
                }
            }
        }
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next_rand = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            state
        };
        for step in 0..300 {
            let len = 1 + (next_rand() as usize % 300);
            let bits: Vec<bool> = (0..len).map(|_| next_rand() >> 33 & 1 != 0).collect();
            let taken = from_bools(&bits);
            for n in [0usize, 1, 2, 3, 5, 8, 16, 64, 300] {
                for next in [0usize, len / 3, len.saturating_sub(1), len, len + 3] {
                    assert_eq!(
                        taken.free_run(next, n),
                        slow_free_run(&bits, next, n),
                        "step {step} len {len} next {next} n {n}"
                    );
                }
            }
        }
    }
}

thread_local! {
    static IN_HEAP_PASS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn in_heap_pass() -> bool {
    IN_HEAP_PASS.with(std::cell::Cell::get)
}

fn pass_echo() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_PASS_ECHO").is_ok_and(|v| v.trim() == "1"))
}

pub(crate) struct HeapPassWalk;

impl HeapPassWalk {
    pub(crate) fn enter() -> Self {
        IN_HEAP_PASS.with(|c| c.set(true));
        Self
    }
}

impl Drop for HeapPassWalk {
    fn drop(&mut self) {
        IN_HEAP_PASS.with(|c| c.set(false));
    }
}

#[cfg(test)]
mod heap_pass_walk_tests {
    use super::{HeapPassWalk, in_heap_pass};

    #[test]
    fn the_walk_marks_only_its_own_thread_and_ends_with_its_guard() {
        assert!(!in_heap_pass());
        {
            let _walk = HeapPassWalk::enter();
            assert!(in_heap_pass());
            assert!(!std::thread::spawn(in_heap_pass).join().unwrap());
        }
        assert!(!in_heap_pass());
    }
}

#[cfg(test)]
mod view_heap_probe_tests {
    use super::{large_view_heap_allowed, portable_views_requested};

    #[test]
    fn amd_portable_views_skips_the_large_probe_only_on_amd_and_only_when_asked() {
        assert!(!portable_views_requested(None));
        for value in ["0", "off", "false", "no", "", "other"] {
            assert!(!portable_views_requested(Some(value)), "{value:?}");
        }
        for value in ["1", "on", "TRUE", "yes", " 1 "] {
            assert!(portable_views_requested(Some(value)), "{value:?}");
        }
        assert!(large_view_heap_allowed(false, None, 0));
        assert!(large_view_heap_allowed(true, None, 0));
        assert!(large_view_heap_allowed(true, Some("0"), 0));
        assert!(!large_view_heap_allowed(true, Some("1"), 0));
        assert!(large_view_heap_allowed(false, Some("1"), 0));
        assert!(!large_view_heap_allowed(false, None, 1));
    }
}

fn cbv_fast_state(
    made: u64,
    ready: u64,
    null_kind: u8,
    is_buffer: Option<u64>,
    bit: u64,
    stride: Option<u32>,
    shift: Option<u32>,
) -> bool {
    made == 0
        && ready == 0
        && null_kind == NULL_KIND_CBV
        && is_buffer.is_some_and(|w| w & bit == 0)
        && stride.is_none_or(|v| v == 0)
        && shift.is_none_or(|v| v == 0)
}

#[cfg(test)]
mod cbv_fast_tests {
    use super::{NULL_KIND_BUF_SRV, NULL_KIND_CBV, cbv_fast_state};

    #[test]
    fn only_a_left_null_cbv_slot_with_no_buffer_or_shift_state_takes_the_fast_path() {
        assert!(cbv_fast_state(0, 0, NULL_KIND_CBV, Some(0), 4, Some(0), Some(0)));
        assert!(cbv_fast_state(0, 0, NULL_KIND_CBV, Some(!4), 4, None, None));
        for (made, ready, kind, buf, stride, shift) in [
            (1, 0, NULL_KIND_CBV, Some(0), Some(0), Some(0)),
            (0, 1, NULL_KIND_CBV, Some(0), Some(0), Some(0)),
            (0, 0, NULL_KIND_BUF_SRV, Some(0), Some(0), Some(0)),
            (0, 0, NULL_KIND_CBV, None, Some(0), Some(0)),
            (0, 0, NULL_KIND_CBV, Some(4), Some(0), Some(0)),
            (0, 0, NULL_KIND_CBV, Some(0), Some(8), Some(0)),
            (0, 0, NULL_KIND_CBV, Some(0), Some(0), Some(4)),
        ] {
            assert!(!cbv_fast_state(made, ready, kind, buf, 4, stride, shift));
        }
    }
}

#[cfg(test)]
mod diagnostics_counter_tests {
    use super::{count_freed_slot, count_refused_view, count_texture_slot};
    use crate::descriptor::View;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    #[test]
    fn view_slot_counters_are_updated_only_in_diagnostics_builds() {
        let placed = View::Placed(false, [2; 14], [0; 16]);
        let before = super::PLACED_TEXTURE_SLOTS.load(Relaxed);
        count_texture_slot(Some(&placed));

        let freed = [AtomicU64::new(0), AtomicU64::new(0)];
        count_freed_slot(&freed, false);
        count_freed_slot(&freed, true);

        let refused = AtomicU64::new(0);
        count_refused_view(&refused);

        #[cfg(feature = "diagnostics")]
        {
            assert_eq!(super::PLACED_TEXTURE_SLOTS.load(Relaxed), before + 1);
            assert_eq!(freed[0].load(Relaxed), 2);
            assert_eq!(freed[1].load(Relaxed), 1);
            assert_eq!(refused.load(Relaxed), 1);
        }
        #[cfg(not(feature = "diagnostics"))]
        {
            assert_eq!(super::PLACED_TEXTURE_SLOTS.load(Relaxed), before);
            assert_eq!(freed[0].load(Relaxed), 0);
            assert_eq!(freed[1].load(Relaxed), 0);
            assert_eq!(refused.load(Relaxed), 0);
        }
    }
}

#[cfg(test)]
mod null_fill_tests {
    use super::{null_fill_block_size, null_fill_count};

    #[test]
    fn sampler_heaps_fill_only_their_title_slots() {
        assert_eq!(null_fill_count(true, 128, 2048), 128);
        assert_eq!(null_fill_count(true, 0, 2048), 0);
        assert_eq!(null_fill_count(true, 2048, 2048), 2048);
        assert_eq!(null_fill_count(false, 1024, 131_072), 131_072);
    }

    #[test]
    fn the_null_fill_block_is_no_larger_than_the_fill() {
        assert_eq!(null_fill_block_size(0), 0);
        assert_eq!(null_fill_block_size(128), 128);
        assert_eq!(null_fill_block_size(2048), 2048);
        assert_eq!(null_fill_block_size(1_000_000), 1 << 16);
    }
}
