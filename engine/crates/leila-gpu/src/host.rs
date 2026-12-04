use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Context;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, w};

pub(crate) fn pc_state(state: u32) -> u32 {
    state & 0x01ff_ffff
}

pub(crate) fn texture_state(state: u32) -> u32 {
    const BUFFER_ONLY: u32 = 0x1 | 0x2 | 0x100 | 0x200;
    pc_state(state) & !BUFFER_ONLY
}

const RTV_RING: u32 = 1024;

pub(crate) struct Host {
    pub(crate) device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    submitted: Mutex<u64>,
    event: HANDLE,
    #[allow(dead_code)]
    rtvs: ID3D12DescriptorHeap,
    rtv_start: usize,
    rtv_size: u32,
    #[allow(dead_code)]
    dsvs: ID3D12DescriptorHeap,
    dsv_start: usize,
    dsv_size: u32,
    next_dsv: AtomicU32,
    messages: Option<ID3D12InfoQueue>,
    next_rtv: AtomicU32,
    presenter: Mutex<Presentation>,
    adapter: Option<IDXGIAdapter3>,
    fallback_view: OnceLock<ID3D12DescriptorHeap>,
    fallback_sampler: OnceLock<ID3D12DescriptorHeap>,
    relay_copying: OnceLock<Option<(Prelude, ID3D12CommandQueue)>>,
}

unsafe impl Send for Host {}
unsafe impl Sync for Host {}

const RETIRED_SHARDS: usize = 16;
static RETIRED: [Mutex<std::collections::VecDeque<(u64, Retired)>>; RETIRED_SHARDS] =
    [const { Mutex::new(std::collections::VecDeque::new()) }; RETIRED_SHARDS];

fn retired_shard() -> &'static Mutex<std::collections::VecDeque<(u64, Retired)>> {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    thread_local! {
        static INDEX: usize = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) & (RETIRED_SHARDS - 1);
    }
    &RETIRED[INDEX.with(|&i| i)]
}
static STARTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FINISHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[allow(dead_code)]
enum Retired {
    Any(Box<dyn std::any::Any>),
    Resource(ID3D12Resource),
}
unsafe impl Send for Retired {}

pub(crate) fn now_ms() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

pub(crate) fn coarse_ms() -> u64 {
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    static BEGAN: OnceLock<u64> = OnceLock::new();
    let now = unsafe { GetTickCount64() };
    now.saturating_sub(*BEGAN.get_or_init(|| now.saturating_sub(now_ms())))
}

pub(crate) fn moment() -> u64 {
    (crate::frame::current() << 32) | ((coarse_ms() / 100) & 0xffff_ffff)
}

pub(crate) fn long_ago(moment: u64, ms: u64, frames: u64) -> bool {
    let now = self::moment();
    let tenths = (now & 0xffff_ffff).saturating_sub(moment & 0xffff_ffff);
    (now >> 32).saturating_sub(moment >> 32) >= frames && tenths * 100 >= ms
}

#[cfg(test)]
pub(crate) static FREE_RAM_SAID: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub(crate) fn available_physical_ram() -> Option<u64> {
    #[cfg(test)]
    if let Some(said) = FREE_RAM_SAID.load(Ordering::Relaxed).checked_sub(1) {
        return Some(said);
    }
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
    ok.then_some(m.ullAvailPhys)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn vram_keep(budget: u64, used: u64) -> (u64, u64) {
    vram_keep_below(budget, used, budget / 100 * 90)
}

pub(crate) fn vram_keep_below(budget: u64, used: u64, line: u64) -> (u64, u64) {
    const KEPT_MS: u64 = 600_000;
    const IDLE_MS: u64 = 5_000;
    const SHORT_MS: u64 = 1_500;
    if budget == 0 {
        return (IDLE_MS, u64::MAX);
    }
    let step = budget / 100;
    let aim = line.saturating_sub(5 * step);
    if used < line.saturating_sub(2 * step) {
        (KEPT_MS, u64::MAX)
    } else if used < line + 5 * step {
        (IDLE_MS, used.saturating_sub(aim))
    } else {
        (SHORT_MS, used.saturating_sub(aim))
    }
}

pub(crate) fn vram_idle_ms(video_memory: Option<[u64; 4]>) -> u64 {
    static KEEP: OnceLock<bool> = OnceLock::new();
    let keep = *KEEP.get_or_init(|| std::env::var_os("LEILA_TEXTURE_KEEP").is_none_or(|v| v != "0"));
    vram_idle_for(video_memory, keep)
}

fn vram_idle_for(video_memory: Option<[u64; 4]>, keep: bool) -> u64 {
    const KEPT_MS: u64 = 600_000;
    const LONG_MS: u64 = 30_000;
    const NORMAL_MS: u64 = 5_000;
    const MODERATE_MS: u64 = 2_500;
    const HIGH_MS: u64 = 1_000;
    let Some([budget, used, ..]) = video_memory else {
        return NORMAL_MS;
    };
    if budget == 0 {
        return NORMAL_MS;
    }
    let used_pct = (u128::from(used) * 100) / u128::from(budget);
    if used_pct >= 85 {
        HIGH_MS
    } else if used_pct >= 75 {
        MODERATE_MS
    } else if !keep {
        NORMAL_MS
    } else if used_pct >= 68 {
        LONG_MS
    } else {
        KEPT_MS
    }
}

fn wait_resident() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WAIT_RESIDENT").is_none_or(|v| v != "0"))
}

fn wait_resident_buffers() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WAIT_RESIDENT").is_none_or(|v| v != "0" && v != "textures"))
}

pub(crate) fn not_resident() -> D3D12_HEAP_FLAGS {
    if wait_resident() { D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT } else { D3D12_HEAP_FLAG_NONE }
}

pub(crate) fn buffer_not_resident() -> D3D12_HEAP_FLAGS {
    if wait_resident_buffers() { not_resident() } else { D3D12_HEAP_FLAG_NONE }
}

pub(crate) fn buffer_resident(device: &ID3D12Device, object: &impl Interface) -> windows::core::Result<()> {
    if wait_resident_buffers() { resident(device, object) } else { Ok(()) }
}

pub(crate) fn buffer_mapped(device: &ID3D12Device) -> windows::core::Result<()> {
    if wait_resident_buffers() { mapped(device) } else { Ok(()) }
}

struct MappedBarrier<S> {
    needed: std::sync::atomic::AtomicU64,
    done: std::sync::atomic::AtomicU64,
    state: Mutex<S>,
}

impl<S> MappedBarrier<S> {
    const fn new(state: S) -> Self {
        Self {
            needed: std::sync::atomic::AtomicU64::new(0),
            done: std::sync::atomic::AtomicU64::new(0),
            state: Mutex::new(state),
        }
    }

    fn wait<E>(&self, flush: impl FnOnce(&mut S) -> Result<(), E>) -> Result<bool, E> {
        let ticket = self.needed.fetch_add(1, Ordering::AcqRel) + 1;
        if self.done.load(Ordering::Acquire) >= ticket {
            return Ok(false);
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.done.load(Ordering::Acquire) >= ticket {
            return Ok(false);
        }
        let covered = self.needed.load(Ordering::Acquire);
        flush(&mut state)?;
        self.done.store(covered, Ordering::Release);
        Ok(true)
    }
}

fn zero_level() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| std::env::var("LEILA_NOT_ZEROED").ok().and_then(|v| v.parse().ok()).unwrap_or(0))
}

pub(crate) fn fresh(level: u8) -> D3D12_HEAP_FLAGS {
    if level != 0 && zero_level() >= level {
        not_resident() | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED
    } else {
        not_resident()
    }
}

struct Aside {
    queue: ID3D12CommandQueue,
    list: ID3D12CommandList,
    fence: ID3D12Fence,
    event: windows::Win32::Foundation::HANDLE,
    value: u64,
    _keep: (ID3D12CommandAllocator, [ID3D12Resource; 2]),
}
unsafe impl Send for Aside {}

static ASIDE: MappedBarrier<Option<Aside>> = MappedBarrier::new(None);

pub(crate) fn mapped(device: &ID3D12Device) -> windows::core::Result<()> {
    if !wait_resident() {
        return Ok(());
    }
    let started = std::time::Instant::now();
    let flushed = ASIDE.wait(|aside| -> windows::core::Result<()> {
        unsafe {
            if aside.is_none() {
                let buffer = |kind: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES| -> windows::core::Result<ID3D12Resource> {
                    let mut made: Option<ID3D12Resource> = None;
                    device.CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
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
                        state,
                        None,
                        &mut made,
                    )?;
                    made.ok_or_else(windows::core::Error::empty)
                };
                let from = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)?;
                let to = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)?;
                let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COPY,
                    ..Default::default()
                })?;
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
                let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
                list.CopyBufferRegion(&to, 0, &from, 0, 16);
                list.Close()?;
                *aside = Some(Aside {
                    queue,
                    list: list.cast()?,
                    fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                    event: CreateEventW(None, false, false, None)?,
                    value: 0,
                    _keep: (allocator, [from, to]),
                });
            }
            let Some(a) = aside.as_mut() else { return Ok(()) };
            a.queue.ExecuteCommandLists(&[Some(a.list.clone())]);
            a.value += 1;
            a.queue.Signal(&a.fence, a.value)?;
            if a.fence.GetCompletedValue() < a.value {
                a.fence.SetEventOnCompletion(a.value, a.event)?;
                WaitForSingleObject(a.event, INFINITE);
            }
            Ok(())
        }
    })?;
    if reserve::own_wait(true, started) {
        return Ok(());
    }
    if !flushed {
        MAPPED[3].fetch_add(1, Ordering::Relaxed);
        return Ok(());
    }
    let us = started.elapsed().as_micros() as u64;
    MAPPED[0].fetch_add(1, Ordering::Relaxed);
    MAPPED[1].fetch_add(us, Ordering::Relaxed);
    MAPPED[2].fetch_max(us, Ordering::Relaxed);
    let n = MAPPED[0].load(Ordering::Relaxed);
    if n == 1 || n.is_multiple_of(200) {
        let coalesced = MAPPED[3].load(Ordering::Relaxed);
        tracing::info!(
            "new card memory waited for until it is mapped (LEILA_WAIT_RESIDENT=0: not), since the start: {n} times ({coalesced} coalesced), {:.1} ms, the longest {:.1} ms",
            MAPPED[1].load(Ordering::Relaxed) as f64 / 1000.0,
            MAPPED[2].load(Ordering::Relaxed) as f64 / 1000.0
        );
    }
    Ok(())
}

static MAPPED: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

pub(crate) fn with_copy_queue_sync(
    device: &ID3D12Device,
    f: impl FnOnce(&ID3D12CommandQueue),
) -> windows::core::Result<()> {
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
    let mut aside = ASIDE.state.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        if aside.is_none() {
            let buffer = |kind: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES| -> windows::core::Result<ID3D12Resource> {
                let mut made: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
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
                    state,
                    None,
                    &mut made,
                )?;
                made.ok_or_else(windows::core::Error::empty)
            };
            let from = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)?;
            let to = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)?;
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })?;
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
            list.CopyBufferRegion(&to, 0, &from, 0, 16);
            list.Close()?;
            *aside = Some(Aside {
                queue,
                list: list.cast()?,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                event: CreateEventW(None, false, false, None)?,
                value: 0,
                _keep: (allocator, [from, to]),
            });
        }
        let Some(a) = aside.as_mut() else { return Ok(()) };
        f(&a.queue);
        a.value += 1;
        a.queue.Signal(&a.fence, a.value)?;
        if a.fence.GetCompletedValue() < a.value {
            a.fence.SetEventOnCompletion(a.value, a.event)?;
            WaitForSingleObject(a.event, INFINITE);
        }
    }
    Ok(())
}

fn residency_priority_on() -> bool {
    let on = crate::asked_for!("LEILA_RESIDENCY_PRIORITY");
    static SAID: std::sync::Once = std::sync::Once::new();
    if on {
        SAID.call_once(|| tracing::info!("LEILA_RESIDENCY_PRIORITY=1: render targets, depth and memory shaders write get a high residency priority"));
    }
    on
}

fn residency_priority(
    flags: D3D12_RESOURCE_FLAGS,
    kind: D3D12_HEAP_TYPE,
    pool: D3D12_MEMORY_POOL,
) -> Option<D3D12_RESIDENCY_PRIORITY> {
    let written = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
        | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL
        | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    let on_card = kind == D3D12_HEAP_TYPE_DEFAULT || (kind == D3D12_HEAP_TYPE_CUSTOM && pool == D3D12_MEMORY_POOL_L1);
    (on_card && (flags & written).0 != 0).then_some(D3D12_RESIDENCY_PRIORITY_HIGH)
}

fn prioritise(device: &ID3D12Device, object: &impl Interface) {
    static GIVEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if !residency_priority_on() {
        return;
    }
    let Ok(resource) = object.cast::<ID3D12Resource>() else { return };
    let mut heap = D3D12_HEAP_PROPERTIES::default();
    if unsafe { resource.GetHeapProperties(Some(&mut heap), None) }.is_err() {
        return;
    }
    let flags = unsafe { resource.GetDesc() }.Flags;
    let Some(priority) = residency_priority(flags, heap.Type, heap.MemoryPoolPreference) else { return };
    let (Ok(device1), Ok(pageable)) = (device.cast::<ID3D12Device1>(), resource.cast::<ID3D12Pageable>()) else {
        return;
    };
    let objects = [Some(pageable)];
    if unsafe { device1.SetResidencyPriority(1, objects.as_ptr(), &priority) }.is_ok()
        && GIVEN.fetch_add(1, Ordering::Relaxed) == 0
    {
        tracing::info!("render targets, depth and memory shaders write: high residency priority");
    }
}

pub(crate) fn prioritise_target_heap(device: &ID3D12Device, heap: &ID3D12Heap) {
    static GIVEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if !residency_priority_on() {
        return;
    }
    let (Ok(device1), Ok(pageable)) = (device.cast::<ID3D12Device1>(), heap.cast::<ID3D12Pageable>()) else {
        return;
    };
    let objects = [Some(pageable)];
    let priority = D3D12_RESIDENCY_PRIORITY_HIGH;
    if unsafe { device1.SetResidencyPriority(1, objects.as_ptr(), &priority) }.is_ok()
        && GIVEN.fetch_add(1, Ordering::Relaxed) == 0
    {
        tracing::info!("aliased render targets' heaps: high residency priority");
    }
}

pub(crate) fn resident(device: &ID3D12Device, object: &impl Interface) -> windows::core::Result<()> {
    prioritise(device, object);
    if !wait_resident() {
        return Ok(());
    }
    let started = std::time::Instant::now();
    let object: ID3D12Pageable = object.cast()?;
    let made = unsafe { device.MakeResident(&[Some(object)]) };
    if reserve::own_wait(false, started) {
        return made;
    }
    let us = started.elapsed().as_micros() as u64;
    RESIDENT[0].fetch_add(1, Ordering::Relaxed);
    RESIDENT[1].fetch_add(us, Ordering::Relaxed);
    RESIDENT[2].fetch_max(us, Ordering::Relaxed);
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = RESIDENT[0].load(Ordering::Relaxed);
    if n >= 1000 * (SAID.load(Ordering::Relaxed) + 1) {
        SAID.store(n / 1000, Ordering::Relaxed);
        tracing::info!(
            "new memory waited for (LEILA_WAIT_RESIDENT=0: not), since the start: {n} times, {:.1} ms, the longest {:.1} ms",
            RESIDENT[1].load(Ordering::Relaxed) as f64 / 1000.0,
            RESIDENT[2].load(Ordering::Relaxed) as f64 / 1000.0
        );
    }
    made
}

fn residency_high() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_RESIDENCY_HIGH").is_some_and(|v| v == "1"))
}

pub(crate) fn hot(device: &ID3D12Device, object: &impl Interface) {
    if !residency_high() {
        return;
    }
    let (Ok(device), Ok(object)) = (device.cast::<ID3D12Device1>(), object.cast::<ID3D12Pageable>()) else {
        return;
    };
    let set = unsafe { device.SetResidencyPriority(1, &Some(object), &D3D12_RESIDENCY_PRIORITY_MAXIMUM) };
    let n = HOT[0].fetch_add(1, Ordering::Relaxed) + 1;
    if set.is_err() {
        HOT[1].fetch_add(1, Ordering::Relaxed);
    }
    if n == 1 || n.is_multiple_of(1000) {
        tracing::info!(
            "card memory shaders use every frame kept on the card before textures (LEILA_RESIDENCY_HIGH), since the start: {n} allocations, {} refused",
            HOT[1].load(Ordering::Relaxed)
        );
    }
}

static HOT: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
fn resident_later() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_RESIDENT_LATER").is_some_and(|v| v == "1"))
}

static LATER: OnceLock<Option<(ID3D12Device3, ID3D12Fence)>> = OnceLock::new();
static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SETTLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LATER_STATS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

pub(crate) fn resident_soon(device: &ID3D12Device, object: &impl Interface, map: bool) -> windows::core::Result<()> {
    if !wait_resident() {
        return Ok(());
    }
    if resident_later()
        && let Some((asker, fence)) = LATER
            .get_or_init(|| {
                let made = device.cast::<ID3D12Device3>().and_then(|d| Ok((d, unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? })));
                made.inspect_err(|e| tracing::warn!(error = %e, "no EnqueueMakeResident: new memory is waited for where it is made")).ok()
            })
            .as_ref()
    {
        static ASKING: Mutex<()> = Mutex::new(());
        let started = std::time::Instant::now();
        let object: ID3D12Pageable = object.cast()?;
        let _one = ASKING.lock().unwrap_or_else(|e| e.into_inner());
        let value = ASKED.load(Ordering::Relaxed) + 1;
        unsafe { asker.EnqueueMakeResident(D3D12_RESIDENCY_FLAG_NONE, &[Some(object)], fence, value)? };
        ASKED.store(value, Ordering::Release);
        LATER_STATS[0].fetch_add(1, Ordering::Relaxed);
        LATER_STATS[1].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        return Ok(());
    }
    resident(device, object)?;
    if map { mapped(device) } else { Ok(()) }
}

pub(crate) fn settle() {
    let asked = ASKED.load(Ordering::Acquire);
    if asked != SETTLED.load(Ordering::Acquire) {
        wait_asked(asked);
    }
}

#[cold]
fn wait_asked(asked: u64) {
    static WAITING: Mutex<Option<usize>> = Mutex::new(None);
    let Some(Some((asker, fence))) = LATER.get() else { return };
    let started = std::time::Instant::now();
    let mut event = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    if SETTLED.load(Ordering::Acquire) >= asked {
        return;
    }
    unsafe {
        if fence.GetCompletedValue() < asked {
            if event.is_none() {
                *event = CreateEventW(None, false, false, None).ok().map(|e| e.0 as usize);
            }
            match event.map(|e| HANDLE(e as *mut _)) {
                Some(e) if fence.SetEventOnCompletion(asked, e).is_ok() => {
                    WaitForSingleObject(e, INFINITE);
                }
                _ => {
                    while fence.GetCompletedValue() < asked {
                        std::thread::yield_now();
                    }
                }
            }
        }
    }
    if let Ok(device) = asker.cast::<ID3D12Device>()
        && let Err(e) = mapped(&device)
    {
        tracing::warn!(error = %e, "new memory not waited for until it is mapped");
    }
    SETTLED.fetch_max(asked, Ordering::Release);
    let us = started.elapsed().as_micros() as u64;
    let n = LATER_STATS[2].fetch_add(1, Ordering::Relaxed) + 1;
    LATER_STATS[3].fetch_add(us, Ordering::Relaxed);
    LATER_STATS[4].fetch_max(us, Ordering::Relaxed);
    if n == 1 || n.is_multiple_of(200) {
        let ms = |i: usize| LATER_STATS[i].load(Ordering::Relaxed) as f64 / 1000.0;
        tracing::info!(
            "new memory asked to be resident where it is made (LEILA_RESIDENT_LATER=1), since the start: {} times, {:.1} ms asking; waited for before a descriptor slot {n} times, {:.1} ms with the mapping, the longest {:.1} ms; queues waited on the card {} times",
            LATER_STATS[0].load(Ordering::Relaxed),
            ms(1),
            ms(3),
            ms(4),
            LATER_STATS[5].load(Ordering::Relaxed)
        );
    }
}

pub(crate) fn before_send(queue: &ID3D12CommandQueue) {
    let asked = ASKED.load(Ordering::Acquire);
    if asked == 0 {
        return;
    }
    let Some(Some((_, fence))) = LATER.get() else { return };
    unsafe {
        if fence.GetCompletedValue() < asked {
            let _ = queue.Wait(fence, asked);
            LATER_STATS[5].fetch_add(1, Ordering::Relaxed);
        }
    }
}

static RESIDENT: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

pub(crate) fn keep_freed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_KEEP_FREED").is_none_or(|v| v != "0"))
}

pub(crate) fn ram_idle_ms(avail_phys: Option<u64>) -> u64 {
    let effective = match (avail_phys, crate::residency::headroom()) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    ram_idle_for(effective, keep_freed() && !crate::residency::limited_host_ram())
}

fn ram_idle_for(avail_phys: Option<u64>, keep: bool) -> u64 {
    const GIB: u64 = 1024 * 1024 * 1024;
    const KEPT_MS: u64 = 300_000;
    if keep && avail_phys.is_some_and(|avail| avail >= 12 * GIB) {
        return KEPT_MS;
    }
    const NORMAL_MS: u64 = 10_000;
    const MODERATE_MS: u64 = 5_000;
    const HIGH_MS: u64 = 2_000;
    let Some(avail) = avail_phys else {
        return NORMAL_MS;
    };
    if avail < 2 * GIB {
        HIGH_MS
    } else if avail < 4 * GIB {
        MODERATE_MS
    } else {
        NORMAL_MS
    }
}

pub(crate) fn references(object: &impl Interface) -> u32 {
    type Method = unsafe extern "system" fn(*mut std::ffi::c_void) -> u32;
    let raw = object.as_raw();
    unsafe {
        let methods = *raw.cast::<*const [Method; 3]>();
        ((*methods)[1])(raw);
        ((*methods)[2])(raw)
    }
}

fn idle_reclaim() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_IDLE_RECLAIM").is_none_or(|v| v != "0"))
}

fn sweep() {
    crate::inplace::tick();
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("LEILA_SWEEP").is_none_or(|v| v != "0")) {
        return;
    }
    let mut reclaimed_request = false;
    if crate::draw::take_idle_reclaim_request() {
        if !(sweep_off_thread() && sweeper::ask(now_ms())) {
            crate::resource::let_go_idle();
            reclaimed_request = true;
        }
    }
    crate::resource::slot_evict_ready();
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = now_ms();
    let last = LAST.load(Ordering::Relaxed);
    if now < last + 1000
        || LAST
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    if sweep_off_thread() && sweeper::ask(now) {
        return;
    }
    sweep_pass(reclaimed_request);
}

fn sweep_off_thread() -> bool {
    sweeper::on() && !upcheck::on()
}

fn sweep_pass(reclaimed_request: bool) {
    use sweeper::slice;
    #[cfg(feature = "diagnostics")]
    crate::book::check();
    crate::residency::refresh();
    send::tick();
    let pressured = crate::residency::pressured();
    if pressured {
        slice("the pressure trims");
        if idle_reclaim() {
            crate::list::trim_idle(now_ms());
            trim_preludes(16);
        }
        optimize_heaps(now_ms());
        trim_spare_uploads();
        sweep_spare_chunks();
        crate::texback::sweep_read_backs();
        send::trim();
        crate::texture::trim_spare_linear();
    }
    crate::shadow::trim_snapshot_pool(pressured);
    slice("the UAV spares");
    uav_pool::sweep_uav_spare();
    slice("the blocks' room and the memory line");
    let video = host().and_then(|h| h.video_memory());
    crate::resource::commit_cut_tick(video);
    crate::pool::room(video);
    memory_now(video);
    crate::pipeline::trim_library();
    slice("the windows");
    crate::shadow::let_go_idle();
    slice("the staging buffers");
    crate::texture::let_go_idle();
    slice("the textures");
    if !reclaimed_request {
        textures_let_go();
    }
}

fn textures_let_go() {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("LEILA_SWEEP_THREAD").is_none_or(|v| v != "0")) {
        crate::resource::let_go_idle();
        return;
    }
    static WAKE: OnceLock<Option<std::sync::mpsc::SyncSender<()>>> = OnceLock::new();
    let wake = WAKE.get_or_init(|| {
        let (send, take) = std::sync::mpsc::sync_channel::<()>(1);
        std::thread::Builder::new()
            .name("leila-texture-sweep".into())
            .spawn(move || {
                while take.recv().is_ok() {
                    crate::resource::let_go_idle();
                }
            })
            .ok()
            .map(|_| send)
    });
    match wake {
        Some(send) => {
            let _ = send.try_send(());
        }
        None => crate::resource::let_go_idle(),
    }
}

fn memory_now(video: Option<[u64; 4]>) {
    use crate::memcalls::ps::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    let [budget, used, _, shared] = video.unwrap_or_default();
    let breakdown = if std::env::var_os("LEILA_CARD_BREAKDOWN").is_some() {
        format!("; {}", crate::resource::breakdown())
    } else {
        String::new()
    };
    tracing::info!(
        "memory now: committed {} MB, the card's own {} MB in use of a budget of {} MB, the PC's shared with the card {} MB in use{}",
        c.PagefileUsage >> 20,
        used >> 20,
        budget >> 20,
        shared >> 20,
        breakdown
    );
}

pub(crate) fn submissions() -> (u64, u64) {
    (STARTED.load(Ordering::Acquire), FINISHED.load(Ordering::Acquire))
}

pub(crate) fn retire<T: 'static>(object: T) {
    let queued = crate::queue::queued();
    let started = STARTED.load(Ordering::Acquire) + queued;
    if bury_lag() == 0 && started <= FINISHED.load(Ordering::Acquire) {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
    retired_shard()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push_back((started, Retired::Any(Box::new(object))));
}

pub(crate) fn retire_resource(object: ID3D12Resource) {
    let queued = crate::queue::queued();
    let started = STARTED.load(Ordering::Acquire) + queued;
    if bury_lag() == 0 && started <= FINISHED.load(Ordering::Acquire) {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
    retired_shard()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push_back((started, Retired::Resource(object)));
}

fn bury_lag() -> u64 {
    static LAG: OnceLock<u64> = OnceLock::new();
    *LAG.get_or_init(|| {
        let default = if crate::residency::limited_host_ram() { 16 } else { 64 };
        std::env::var("LEILA_BURY_LAG").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
    })
}

struct BuryPool {
    queue: Mutex<std::collections::VecDeque<Vec<(u64, Retired)>>>,
    ready: std::sync::Condvar,
}

fn bury_pool() -> Option<&'static BuryPool> {
    static POOL: OnceLock<Option<&'static BuryPool>> = OnceLock::new();
    *POOL.get_or_init(|| {
        let pool: &'static BuryPool = Box::leak(Box::new(BuryPool {
            queue: Mutex::new(std::collections::VecDeque::new()),
            ready: std::sync::Condvar::new(),
        }));
        std::thread::Builder::new()
            .name("leila-bury".into())
            .spawn(move || {
                loop {
                    let batch = {
                        let mut q = pool.queue.lock().unwrap_or_else(|e| e.into_inner());
                        while q.is_empty() {
                            q = pool.ready.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                        q.pop_front()
                    };
                    drop(batch);
                }
            })
            .ok()
            .map(|_| pool)
    })
}

#[derive(Default, Debug, PartialEq, Eq)]
struct RetirementBacklog {
    pending: usize,
    blocked: usize,
    blocked_shards: usize,
    oldest_overdue: u64,
    max_head_wait: u64,
}

impl RetirementBacklog {
    fn observe<T>(&mut self, retired: &std::collections::VecDeque<(u64, T)>, finished: u64) {
        self.pending += retired.len();
        let Some((head, _)) = retired.front() else { return };
        let head = *head;
        if head <= finished {
            return;
        }
        let mut blocked = 0;
        for (at, _) in retired.iter().skip(1) {
            if *at <= finished {
                blocked += 1;
                self.oldest_overdue = self.oldest_overdue.max(finished - *at);
            }
        }
        if blocked > 0 {
            self.blocked += blocked;
            self.blocked_shards += 1;
            self.max_head_wait = self.max_head_wait.max(head - finished);
        }
    }
}

fn sample_retirement_order() -> bool {
    static CALLS: AtomicU64 = AtomicU64::new(0);
    crate::asked_for!("LEILA_RETIRE_ORDER_DIAG")
        && (CALLS.fetch_add(1, Ordering::Relaxed) & 1023) == 0
}

fn bury(finished: u64) {
    const MAX_PENDING_BATCHES: usize = 64;
    uav_pool::drain_retired_uavs(finished);
    let finished = finished.saturating_sub(bury_lag());
    let timing = relay_timing().then(Instant::now);
    let mut done: Vec<(u64, Retired)> = Vec::new();
    let mut lock_time = timing.map(|_| Duration::ZERO);
    let mut backlog = sample_retirement_order().then(RetirementBacklog::default);
    for shard in &RETIRED {
        let asked = timing.map(|_| Instant::now());
        let mut retired = shard.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(asked), Some(total)) = (asked, lock_time.as_mut()) {
            *total += asked.elapsed();
        }
        let n = retired.iter().take_while(|(at, _)| *at <= finished).count();
        if n > 0 {
            done.extend(retired.drain(..n));
        }
        if let Some(backlog) = backlog.as_mut() {
            backlog.observe(&retired, finished);
        }
    }
    if let Some(backlog) = backlog {
        tracing::info!(
            finished,
            selected = done.len(),
            pending = backlog.pending,
            blocked = backlog.blocked,
            blocked_shards = backlog.blocked_shards,
            oldest_overdue = backlog.oldest_overdue,
            max_head_wait = backlog.max_head_wait,
            "retirement order sample"
        );
    }
    if done.is_empty() && timing.is_none() {
        return;
    }
    if timing.is_none()
        && let Some(pool) = bury_pool()
    {
        let mut q = pool.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() < MAX_PENDING_BATCHES {
            q.push_back(done);
            drop(q);
            pool.ready.notify_one();
            return;
        }
    }
    let count = done.len();
    let drained = timing.map(|_| Instant::now());
    drop(done);
    if let (Some(start), Some(lock_time), Some(drained)) = (timing, lock_time, drained) {
        let total = start.elapsed();
        if total >= Duration::from_millis(5) {
            tracing::info!(
                finished,
                objects = count,
                thread = std::thread::current().name().unwrap_or("unnamed"),
                total_us = total.as_micros() as u64,
                lock_us = lock_time.as_micros() as u64,
                drain_us = drained.duration_since(start).saturating_sub(lock_time).as_micros() as u64,
                release_us = total.saturating_sub(drained.duration_since(start)).as_micros() as u64,
                "slow retirement"
            );
        }
    }
}

#[cfg(test)]
mod bury_tests {
    use super::{RETIRED, Retired, RetirementBacklog, bury, bury_lag};
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Flag(Arc<AtomicBool>);
    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    #[test]
    fn retirement_order_counts_ready_entries_hidden_behind_the_head() {
        let retired = VecDeque::from([(120, ()), (100, ()), (105, ()), (109, ())]);
        let mut backlog = RetirementBacklog::default();
        backlog.observe(&retired, 110);
        assert_eq!(backlog, RetirementBacklog {
            pending: 4, blocked: 3, blocked_shards: 1, oldest_overdue: 10, max_head_wait: 10,
        });
        assert_eq!(retired.len(), 4);
    }

    #[test]
    fn retirement_order_does_not_count_future_entries_or_empty_shards() {
        let mut backlog = RetirementBacklog::default();
        backlog.observe(&VecDeque::<(u64, ())>::new(), 110);
        backlog.observe(&VecDeque::from([(111, ()), (120, ()), (115, ())]), 110);
        assert_eq!(backlog, RetirementBacklog { pending: 3, ..Default::default() });
    }

    #[test]
    fn retirement_order_counts_the_boundary_after_prefix_drain() {
        let mut retired = VecDeque::from([(100, ()), (110, ()), (120, ()), (110, ())]);
        let n = retired.iter().take_while(|(at, _)| *at <= 110).count();
        drop(retired.drain(..n));
        let mut backlog = RetirementBacklog::default();
        backlog.observe(&retired, 110);
        assert_eq!(backlog, RetirementBacklog {
            pending: 2, blocked: 1, blocked_shards: 1, oldest_overdue: 0, max_head_wait: 10,
        });
    }

    #[test]
    fn retirement_order_aggregates_shards_without_resetting_maxima() {
        let mut backlog = RetirementBacklog::default();
        backlog.observe(&VecDeque::from([(140, ()), (90, ()), (110, ())]), 110);
        backlog.observe(&VecDeque::from([(115, ()), (109, ())]), 110);
        backlog.observe(&VecDeque::from([(112, ())]), 110);
        assert_eq!(backlog, RetirementBacklog {
            pending: 6, blocked: 3, blocked_shards: 2, oldest_overdue: 20, max_head_wait: 30,
        });
    }

    #[test]
    fn bury_drops_retired_objects_asynchronously() {
        let dropped = Arc::new(AtomicBool::new(false));
        RETIRED[0]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back((0, Retired::Any(Box::new(Flag(dropped.clone())))));
        bury(bury_lag());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !dropped.load(Ordering::Acquire) {
            assert!(std::time::Instant::now() < deadline, "retired object was not dropped by bury");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

static RETIREMENTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

static TRAIL: Mutex<std::collections::VecDeque<(u64, u32, String)>> = Mutex::new(std::collections::VecDeque::new());
const TRAIL_MOST: usize = 96;

fn trail_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_TRAIL").is_none_or(|v| v != "0"))
}

pub(crate) fn now_us() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

pub(crate) fn thread_id() -> u32 {
    unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }
}

pub(crate) fn trail(what: impl FnOnce() -> String) {
    if !trail_on() {
        return;
    }
    let entry = (now_us(), thread_id(), what());
    let mut trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    if trail.len() >= TRAIL_MOST {
        trail.pop_front();
    }
    trail.push_back(entry);
}

static SUBMITTING: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn submitting(phase: u64, lists: usize) {
    SUBMITTING[1].store(lists as u64, Ordering::Relaxed);
    SUBMITTING[2].store(now_us(), Ordering::Relaxed);
    SUBMITTING[0].store(phase, Ordering::Relaxed);
}

pub(crate) fn removal_context() -> String {
    use std::fmt::Write;
    let now = now_us();
    let ms = |at: u64| now.saturating_sub(at) as f64 / 1000.0;
    let started = STARTED.load(Ordering::Relaxed);
    let finished = FINISHED.load(Ordering::Relaxed);
    let doing = SUBMITTING[0].load(Ordering::Relaxed);
    let on_card = match started.saturating_sub(finished).saturating_sub(u64::from(doing == 1)) {
        0 => "nothing of ours was on the card".to_owned(),
        1 => "1 submission of ours was still on the card".to_owned(),
        n => format!("{n} submissions of ours were still on the card"),
    };
    let phase = match doing {
        0 => format!("between submissions ({on_card})"),
        1 => format!("preparing a submission ({on_card})"),
        2 => "waiting for the card to run a submission".to_owned(),
        _ => format!("copying back what a submission wrote ({on_card})"),
    };
    let mut text = format!(
        "the submitting thread was {phase}, of {} lists, for {:.1} ms; {}; objects let go at once {} and after a running submission {}; submissions started {} finished {}",
        SUBMITTING[1].load(Ordering::Relaxed),
        ms(SUBMITTING[2].load(Ordering::Relaxed)),
        crate::pipeline::library_removal_note(),
        RETIREMENTS[0].load(Ordering::Relaxed),
        RETIREMENTS[1].load(Ordering::Relaxed),
        started,
        finished,
    );
    let trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    let _ = write!(text, "; the last {} things done, newest last:", trail.len());
    for (at, thread, what) in trail.iter() {
        let _ = write!(text, "\n  {:.1} ms before, thread {thread}: {what}", ms(*at));
    }
    text
}

pub(crate) fn log_removal_context() {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if SAID.swap(true, Ordering::Relaxed) {
        return;
    }
    tracing::error!("when the host device went: {}", removal_context());
    let Some(host) = host() else { return };
    let reason = match unsafe { host.device.GetDeviceRemovedReason() } {
        Ok(()) => "none given (the device says it is not removed)".to_owned(),
        Err(e) => format!("{e}"),
    };
    let (faults, crumbs) = dred_kept();
    let data = host.removal_data(&[]);
    tracing::error!(
        "device removed: {reason}; device-removed data (faulting address kept {faults}, breadcrumbs kept {crumbs}){}",
        if data.is_empty() { "; none: no page fault recorded" } else { &data }
    );
}

pub(crate) fn dred_kept() -> (bool, bool) {
    static KEPT: OnceLock<(bool, bool)> = OnceLock::new();
    *KEPT.get_or_init(|| {
        let asked = std::env::var_os("LEILA_D3D12_DRED");
        if asked.as_ref().is_some_and(|v| v == "0") {
            return (false, false);
        }
        let asked_crumbs = asked.as_ref().is_some_and(|v| v == "crumbs");
        let rt_crumbs = asked.is_some_and(|v| v == "1" || v == "light") && crate::hwrt::requested();
        (true, dred_on() || dred_light() || rt_crumbs || asked_crumbs)
    })
}

static SUBMISSION_US: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

static SUBMISSION_TAKEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static COPY_BACK_TAKEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static CARD_CLOCK_TAKEN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static PREPARING_TAKEN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static LATE_STATS_TAKEN: [AtomicU64; 20] = [const { AtomicU64::new(0) }; 20];
static SPLIT_TAKEN: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
static AFTER_SEND_TAKEN: AtomicU64 = AtomicU64::new(0);

pub(crate) fn take(counter: &AtomicU64, taken: &AtomicU64) -> u64 {
    let value = counter.swap(0, Ordering::Relaxed);
    taken.fetch_add(value, Ordering::Relaxed);
    value
}

pub(crate) fn total(counter: &AtomicU64, taken: &AtomicU64) -> u64 {
    taken.load(Ordering::Relaxed).wrapping_add(counter.load(Ordering::Relaxed))
}

pub(crate) static SUBMIT_BEFORE_PREP_US: AtomicU64 = AtomicU64::new(0);

pub(crate) static IDLE_SINCE_US: AtomicU64 = AtomicU64::new(0);

static COPY_BACK: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

static CARD_CLOCK_US: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

static WORKING: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn working(on: bool) -> bool {
    gaps::change(gaps::Change::Work(on));
    let now = now_us() + 1;
    let since = WORKING[1].swap(if on { now } else { 0 }, Ordering::Relaxed);
    if since != 0 {
        WORKING[0].fetch_add(now.saturating_sub(since), Ordering::Relaxed);
    }
    since != 0
}

fn worked() -> u64 {
    let since = WORKING[1].load(Ordering::Relaxed);
    let now = if since != 0 { (now_us() + 1).saturating_sub(since) } else { 0 };
    WORKING[0].load(Ordering::Relaxed) + now
}

fn stood(since: std::time::Instant) {
    let us = since.elapsed().as_micros() as u64;
    CARD_CLOCK_US[2].fetch_add(us, Ordering::Relaxed);
    crate::texture::ahead::submit_waited(us);
}

struct CardClock {
    fence: ID3D12Fence,
    state: Mutex<(u64, Option<(std::time::Instant, u64)>)>,
    sent: std::sync::Condvar,
}

unsafe impl Send for CardClock {}
unsafe impl Sync for CardClock {}

fn card_clock_watch(clock: &'static CardClock) {
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        return;
    };
    let mut seen = 0;
    loop {
        let target = {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            while state.0 == seen {
                state = clock.sent.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            state.0
        };
        seen = target;
        if unsafe {
            clock.fence.SetEventOnCompletion(target, event).is_err()
                || WaitForSingleObject(event, INFINITE) != WAIT_OBJECT_0
                || !(target..u64::MAX).contains(&clock.fence.GetCompletedValue())
        } {
            continue;
        }
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.0 == target && state.1.is_none() {
            state.1 = Some((std::time::Instant::now(), worked()));
            if crate::bench::on() {
                IDLE_SINCE_US.store(now_us() + 1, Ordering::Relaxed);
            }
            gaps::change(gaps::Change::Empty(true));
            crate::timeline::point("queue observed empty", target);
        }
    }
}

fn card_clock_line(frames: f64, ms: f64) {
    gaps::report();
    let [idle, behind, stood] =
        [0, 1, 2].map(|i| take(&CARD_CLOCK_US[i], &CARD_CLOCK_TAKEN[i]) as f64 / 1000.0 / frames);
    tracing::info!(
        "the card's clock per frame: nothing of ours queued {idle:.1} ms (the card about {:.0}% busy by this count), \
         {behind:.1} ms of that while the submitting thread was working (the card idle behind us), the rest outside marked submit work; the submitting thread stood waiting for the card {stood:.1} ms",
        if ms > 0.0 { (100.0 * (1.0 - idle / ms)).clamp(0.0, 100.0) } else { 0.0 }
    );
}

pub(crate) static PREPARING: [std::sync::atomic::AtomicU64; 4] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

pub(crate) static MADE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

pub(crate) static ALIVE: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

pub(crate) static LISTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

#[cfg(feature = "diagnostics")]
fn private_bytes() -> u64 {
    use crate::memcalls::ps::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.PagefileUsage as u64
}

static ON_FAILURE: OnceLock<fn(&str) -> !> = OnceLock::new();

pub fn on_failure(report: fn(&str) -> !) {
    let _ = ON_FAILURE.set(report);
}

fn test_close_fail() -> bool {
    static EVERY: OnceLock<u32> = OnceLock::new();
    static CLOSES: AtomicU32 = AtomicU32::new(0);
    let every = *EVERY.get_or_init(|| std::env::var("LEILA_TEST_CLOSE_FAIL").ok().and_then(|v| v.parse().ok()).unwrap_or(0));
    every != 0 && (CLOSES.fetch_add(1, Ordering::Relaxed) + 1).is_multiple_of(every)
}

pub(crate) fn fail(what: std::fmt::Arguments) -> ! {
    let mut text = what.to_string();
    let mut removed = false;
    if let Some(host) = host() {
        if let Err(e) = unsafe { host.device.GetDeviceRemovedReason() } {
            text.push_str(&format!("; device removed: {e}"));
            removed = true;
        }
        match host.log_messages() {
            Some(first) => text.push_str(&format!("; debug layer: {first}")),
            None if host.messages.is_none() => text.push_str(
                "; a diagnostics build with LEILA_D3D12_DEBUG=1 names the command",
            ),
            None => {}
        }
    }
    tracing::error!("{text}");
    if removed {
        log_removal_context();
    }
    #[cfg(test)]
    eprintln!("host GPU failure: {text}");
    match ON_FAILURE.get() {
        Some(report) => report(&text),
        None => std::process::abort(),
    }
}

static HOST: OnceLock<Option<Host>> = OnceLock::new();

pub(crate) fn made_host() -> Option<&'static Host> {
    HOST.get()?.as_ref()
}

fn reset_error(part: &str, error: &windows::core::Error) -> String {
    use std::fmt::Write;

    let mut text = format!("a host command {part} did not reset ({error})");
    if error.code() == windows::Win32::Foundation::E_OUTOFMEMORY {
        if let Some(m) = crate::residency::memory_status() {
            let _ = write!(
                text, "; available RAM {} MiB, available commit {} MiB",
                m.ullAvailPhys >> 20, m.ullAvailPageFile >> 20
            );
        }
        if let Some([local, shared]) = made_host().and_then(Host::video_memory_groups) {
            let _ = write!(
                text, "; DXGI usage/budget: local {}/{} MiB, non-local {}/{} MiB",
                local[1] >> 20, local[0] >> 20, shared[1] >> 20, shared[0] >> 20
            );
        }
    }
    text
}

pub(crate) static VIDEO_MEMORY: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
pub(crate) static VIDEO_MEMORY_AT: AtomicU64 = AtomicU64::new(0);

fn vram_budget_cap() -> Option<u64> {
    static CAP: OnceLock<Option<u64>> = OnceLock::new();
    *CAP.get_or_init(|| {
        let mb = std::env::var("LEILA_VRAM_BUDGET_MB").ok()?.trim().parse::<u64>().ok()?;
        let mb = mb.max(2048);
        tracing::info!(mb, "the card's memory: no more than this is taken as the budget (LEILA_VRAM_BUDGET_MB)");
        Some(mb << 20)
    })
}

const SMALL_CARD_BUDGET: u64 = 7680 << 20;

fn small_card_headroom() -> u64 {
    static MB: OnceLock<u64> = OnceLock::new();
    *MB.get_or_init(|| {
        std::env::var("LEILA_SMALL_CARD_HEADROOM_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(512)
            .min(2048)
    }) << 20
}

fn planned_budget(system: u64, cap: Option<u64>, headroom: u64) -> u64 {
    if let Some(cap) = cap {
        return system.min(cap);
    }
    if system == 0 || system >= SMALL_CARD_BUDGET || headroom == 0 {
        return system;
    }
    system.saturating_sub(headroom).max(2048 << 20).min(system)
}

#[cfg(test)]
mod planned_budget_tests {
    use super::planned_budget;
    const MB: u64 = 1 << 20;

    #[test]
    fn small_cards_plan_under_their_budget_others_as_before() {
        assert_eq!(planned_budget(5116 * MB, None, 512 * MB), 4604 * MB);
        assert_eq!(planned_budget(5116 * MB, Some(4096 * MB), 512 * MB), 4096 * MB);
        assert_eq!(planned_budget(5116 * MB, Some(8192 * MB), 512 * MB), 5116 * MB);
        assert_eq!(planned_budget(11_000 * MB, None, 512 * MB), 11_000 * MB);
        assert_eq!(planned_budget(0, None, 512 * MB), 0);
        assert_eq!(planned_budget(5116 * MB, None, 0), 5116 * MB);
        assert_eq!(planned_budget(2300 * MB, None, 512 * MB), 2048 * MB);
        assert_eq!(planned_budget(1500 * MB, None, 512 * MB), 1500 * MB);
    }
}

pub(crate) fn host_made() -> Option<&'static Host> {
    HOST.get().and_then(|h| h.as_ref())
}

pub(crate) fn host() -> Option<&'static Host> {
    HOST.get_or_init(|| match create() {
        Ok(host) => Some(host),
        Err(e) => {
            tracing::warn!(error = %format_args!("{e:#}"), "no host D3D12 device; command lists will not run");
            None
        }
    })
    .as_ref()
}

pub(crate) fn made_aside<T: Send + Sync>(
    cell: &'static OnceLock<Option<T>>,
    asked: &'static std::sync::Once,
    name: &'static str,
    make: fn() -> Option<T>,
) -> Option<&'static T> {
    static ON: OnceLock<bool> = OnceLock::new();
    if cfg!(test) || !*ON.get_or_init(|| std::env::var_os("LEILA_MADE_ASIDE").is_some_and(|v| v == "1")) {
        return cell.get_or_init(make).as_ref();
    }
    asked.call_once(|| {
        let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
            let began = std::time::Instant::now();
            cell.get_or_init(make);
            tracing::info!(ms = began.elapsed().as_millis() as u64, name, "made aside");
        });
        if spawned.is_err() {
            let _ = cell.set(None);
        }
    });
    cell.get()?.as_ref()
}

fn inplace_notes(level: u8, late: bool) -> (bool, bool) {
    (level >= 1, level >= 2 && late)
}

fn say_separation_switches() {
    const NAMED: &[&str] = &[
        "LEILA_CARD_BUFFERS_MIN_KB",
        "LEILA_CARD_ALL",
        "LEILA_CARD_WINDOWS_MB",
        "LEILA_WINDOWS_OWN",
        "LEILA_WINDOWS_BAR_MB",
        "LEILA_SEND_BAR",
        "LEILA_WC_BAR",
        "LEILA_WC_NO_BACK",
        "LEILA_INPLACE",
        "LEILA_INPLACE_MB",
        "LEILA_INPLACE_PROBE",
        "LEILA_PORT_CONSTANTS",
        "LEILA_MEMORY_CARD_MB",
        "LEILA_MEMORY_REPORT",
        "LEILA_RELAY_COPY",
        "LEILA_FETCH_CHECK",
        "LEILA_LATE_WAIT",
        "LEILA_CARD_STEPS",
        "LEILA_INDIRECT_CARD_BUDGET",
    ];
    let value = |name: &str| std::env::var(name).ok();
    let one = |name: &str| value(name).is_some_and(|v| v == "1");
    let none_zero = |name: &str| value(name).is_some_and(|v| v == "0");
    let set: Vec<String> = NAMED.iter().filter_map(|name| value(name).map(|v| format!("{name}={v}"))).collect();
    if set.is_empty() {
        tracing::info!("memory separation: no placement switches set, library defaults in force");
    } else {
        tracing::info!("memory separation: placement switches set: {}", set.join(", "));
    }
    let (inplace, unsupported_late) = inplace_notes(crate::inplace::level(), late_stage() > 0);
    if inplace {
        tracing::warn!(
            "memory separation: LEILA_INPLACE={} gives the GPU the title's own system memory (opt-in placement exception); a heap opened on private title pages makes the title's own VirtualFree/VirtualProtect there fail while it stands, which is why the fallback substitution is gated to copies the policy refuses and the page pool route opens a view of ours instead",
            crate::inplace::level()
        );
    }
    if unsupported_late {
        tracing::warn!(
            "memory separation: LEILA_INPLACE={} with submissions in the air is the combination this file calls unsupported: nothing declares the placed copy's shader writes on the legacy levels (LEILA_INPLACE=3 opens only the copies the policy refuses, and declares theirs)",
            crate::inplace::level()
        );
    }
    if one("LEILA_CARD_ALL") {
        tracing::warn!(
            "memory separation: LEILA_CARD_ALL gives refused copies a second system-memory side, counted with the card copies; it does not make them device-local"
        );
    }
    if one("LEILA_WINDOWS_OWN") {
        tracing::warn!("memory separation: LEILA_WINDOWS_OWN gives windows a second system-memory side");
    }
    if one("LEILA_SEND_BAR") || one("LEILA_WC_BAR") || value("LEILA_WINDOWS_BAR_MB").is_some_and(|v| v.trim().parse::<u64>().is_ok_and(|mb| mb != 0)) {
        tracing::warn!(
            "memory separation: CPU-mapped VRAM in use (LEILA_SEND_BAR/LEILA_WINDOWS_BAR_MB/LEILA_WC_BAR): the CPU writes GPU memory through the bus"
        );
    }
    let view = crate::inplace::view_on();
    if view >= 1 {
        tracing::warn!(
            "memory separation: LEILA_INPLACE_VIEW={view} places page-pool windows (title buffers too at 2) over the title's own memory where the copy would stay in system memory"
        );
        tracing::info!(
            "memory separation: shader writes through a placed copy are declared to the copy machinery, so the direct placements are ordered under the relay like any copy's writes"
        );
    }
    if crate::inplace::level() >= 3 {
        tracing::warn!(
            "memory separation: LEILA_INPLACE={} puts title memory in place for the copies the policy refuses a device-local side (no copy at all for them)",
            crate::inplace::level()
        );
    }
    if none_zero("LEILA_INDIRECT_CARD_BUDGET") {
        tracing::warn!(
            "memory separation: LEILA_INDIRECT_CARD_BUDGET=0 keeps the indirect clamp atomics in system memory instead of a device-local buffer"
        );
    }
}

fn create() -> anyhow::Result<Host> {
    unsafe {
        let debug = cfg!(feature = "diagnostics") && crate::switch::on("LEILA_D3D12_DEBUG");
        if debug {
            let mut layer: Option<ID3D12Debug> = None;
            match D3D12GetDebugInterface(&mut layer) {
                Ok(()) => layer.iter().for_each(|l| l.EnableDebugLayer()),
                Err(e) => tracing::warn!(error = %e, "no D3D12 debug layer"),
            }
            if crate::switch::on("LEILA_D3D12_GBV")
                && let Some(l) = &layer
            {
                if let Ok(d1) = l.cast::<ID3D12Debug1>() {
                    d1.SetEnableGPUBasedValidation(true);
                }
                if let Ok(d2) = l.cast::<ID3D12Debug2>() {
                    d2.SetGPUBasedValidationFlags(
                        D3D12_GPU_BASED_VALIDATION_FLAGS_DISABLE_STATE_TRACKING,
                    );
                }
                tracing::info!("GPU-based validation on");
            }
        }
        let (faults, crumbs) = dred_kept();
        if faults || crumbs {
            let mut dred: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            if D3D12GetDebugInterface(&mut dred).is_ok()
                && let Some(dred) = dred
            {
                if crumbs {
                    dred.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                }
                if faults {
                    dred.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                }
                tracing::info!(
                    faults,
                    breadcrumbs = crumbs,
                    markers = dred_on(),
                    "crash tracing on (device-removed data; LEILA_D3D12_DRED=0: off)"
                );
            } else {
                tracing::warn!("crash tracing asked for and not there: no device-removed data settings");
            }
        }
        let mut device: Option<ID3D12Device> = None;
        if cfg!(feature = "diagnostics") && crate::switch::on("LEILA_D3D12_WARP") {
            let adapter = warp_adapter().context("selecting the WARP adapter")?;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)
                .context("D3D12CreateDevice(WARP, FL 12_0, ID3D12Device)")?;
            tracing::info!("host device on the software adapter (WARP)");
        } else {
            if let Some((adapter, name, own)) = leila_shader::emit::host::hardware_adapter()
                && D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)
                    .inspect_err(|e| tracing::warn!(adapter = %name, error = %e, "D3D12CreateDevice(selected adapter, FL 12_0, ID3D12Device) failed"))
                    .is_ok()
            {
                tracing::info!(adapter = %name, own_memory_mb = own >> 20, "host device on the card the monitor is on, else the one with the most memory of its own (LEILA_ADAPTER names another)");
            }
            if device.is_none() {
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)
                    .context("D3D12CreateDevice(default adapter, FL 12_0, ID3D12Device)")?;
            }
            crate::tdr::log();
        }
        let device = device
            .ok_or_else(windows::core::Error::empty)
            .context("D3D12CreateDevice returned an empty device")?;
        require_direct_heaps(&device);
        #[cfg(any(feature = "diagnostics", feature = "record"))]
        crate::replay::record::from_env(&device);
        crate::pipeline::samplers::prime(&device);
        if std::env::var_os("LEILA_D3D12_BACKGROUND").is_some_and(|v| v == "0")
            && let Ok(device6) = device.cast::<ID3D12Device6>()
        {
            let set = device6.SetBackgroundProcessingMode(
                D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK,
                D3D12_MEASUREMENTS_ACTION_KEEP_ALL,
                None,
                None,
            );
            tracing::info!(ok = set.is_ok(), "the host's background shader work is switched off (LEILA_D3D12_BACKGROUND=0)");
        }
        if std::env::var_os("LEILA_DRIVER_CACHE").is_some_and(|v| v == "0") {
            let off = device.cast::<ID3D12Device9>().and_then(|device9| {
                device9.ShaderCacheControl(
                    D3D12_SHADER_CACHE_KIND_FLAG_IMPLICIT_DRIVER_MANAGED | D3D12_SHADER_CACHE_KIND_FLAG_IMPLICIT_D3D_CACHE_FOR_DRIVER,
                    D3D12_SHADER_CACHE_CONTROL_FLAG_DISABLE,
                )
            });
            match off {
                Ok(()) => tracing::info!("the driver's shader cache is off for this run (LEILA_DRIVER_CACHE=0)"),
                Err(e) => tracing::warn!(error = %e, "the driver's shader cache could not be switched off"),
            }
        }
        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        if device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
            .is_ok()
        {
            tracing::info!(min = o1.WaveLaneCountMin, max = o1.WaveLaneCountMax, "host wave lanes");
            leila_shader::emit::set_host_max_wave(o1.WaveLaneCountMax);
            let amd = crate::indirect::amd(&device);
            let forced = std::env::var_os("LEILA_HOST_RDNA").is_some_and(|v| v == "1");
            leila_shader::emit::set_host_rdna(forced || amd && o1.WaveLaneCountMin == 32 && o1.WaveLaneCountMax == 64);
        }
        match crate::streamline::device_shader_model(&device) {
            Some(sm) if sm >= crate::streamline::SHADER_MODEL_NEEDED => {
                let runtime = crate::streamline::d3d12_core_path().map(|p| p.display().to_string());
                tracing::info!(model = %format!("{}.{}", sm.0, sm.1), ?runtime, "host shader model");
            }
            sm => tracing::error!(
                model = %sm.map_or("unknown".to_owned(), |sm| format!("{}.{}", sm.0, sm.1)),
                "host shader model below 6.6: no translated shader can run here. On Windows 10, \
                 `leila play` fetches Microsoft's newer Direct3D 12 runtime (D3D12\\D3D12Core.dll \
                 beside leila.exe); otherwise update the graphics driver"
            ),
        }
        crate::pipeline::refused::read_caps(&device);
        let messages = debug
            .then(|| device.cast::<ID3D12InfoQueue>().ok())
            .flatten();
        let queue: ID3D12CommandQueue = match crate::streamline::device_made(&device) {
            Some(queue) => queue,
            None => device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .context("CreateCommandQueue(DIRECT)")?,
        };
        let fence: ID3D12Fence = device
            .CreateFence(0, D3D12_FENCE_FLAG_NONE)
            .context("CreateFence")?;
        crate::gpu_owned::init(&device, &fence);
        let event = CreateEventW(None, false, false, None).context("CreateEventW")?;
        let rtvs: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: RTV_RING,
                ..Default::default()
            })
            .context("CreateDescriptorHeap(RTV)")?;
        let rtv_size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
        let dsvs: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                NumDescriptors: RTV_RING,
                ..Default::default()
            })
            .context("CreateDescriptorHeap(DSV)")?;
        let dsv_size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV);
        let adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter3>(device.GetAdapterLuid()))
            .ok();
        let rtv_start = rtvs.GetCPUDescriptorHandleForHeapStart().ptr;
        let dsv_start = dsvs.GetCPUDescriptorHandleForHeapStart().ptr;
        tracing::info!("host D3D12 device ready");
        crate::upload::reserve_early();
        say_separation_switches();
        Ok(Host {
            device,
            queue,
            fence,
            submitted: Mutex::new(0),
            event,
            rtvs,
            rtv_start,
            rtv_size,
            dsvs,
            dsv_start,
            dsv_size,
            next_dsv: AtomicU32::new(0),
            messages,
            next_rtv: AtomicU32::new(0),
            presenter: Mutex::new(Presentation::default()),
            adapter,
            fallback_view: OnceLock::new(),
            fallback_sampler: OnceLock::new(),
            relay_copying: OnceLock::new(),
        })
    }
}

impl Host {
    pub(crate) fn driver(&self) -> i64 {
        let adapter = self.adapter.as_ref();
        adapter.map_or(0, |a| unsafe { a.CheckInterfaceSupport(&IDXGIDevice::IID) }.unwrap_or(0))
    }
}

pub(crate) fn warp_adapter() -> windows::core::Result<IDXGIAdapter> {
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let adapter: IDXGIAdapter = factory.EnumWarpAdapter()?;
        let desc = adapter.cast::<IDXGIAdapter1>()?.GetDesc1()?;
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 {
            tracing::warn!(
                vendor = format_args!("{:#x}", desc.VendorId),
                flags = format_args!("{:#x}", desc.Flags),
                "DXGI did not identify the WARP adapter as software; refusing device"
            );
            return Err(windows::core::Error::from_hresult(
                windows::Win32::Foundation::E_FAIL,
            ));
        }
        Ok(adapter)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "CPU membership measurement; run optimized with --ignored --nocapture"]
    fn measure_large_buffer_membership_index() {
        use std::{hint::black_box, time::Instant};
        for count in [32usize, 64, 1024, 8192] {
            let declared: Vec<usize> = (0..count).map(|i| 0x10000 + i * 64).collect();
            let looked: Vec<_> = (0..count).map(|i| (0x10000 + (i * 47 % (count * 2)) * 64, i)).collect();
            let expected: Vec<_> = looked.iter().filter(|(key, _)| !declared.contains(key)).copied().collect();
            let loops = if count >= 8192 { 8 } else { 100 };
            let began = Instant::now();
            for _ in 0..loops {
                let (declared, looked) = (black_box(&declared), black_box(&looked));
                let actual: Vec<_> = looked.iter().filter(|(key, _)| !declared.contains(key)).copied().collect();
                assert_eq!(black_box(actual), expected);
            }
            let linear_ns = began.elapsed().as_nanos() as f64 / loops as f64;
            let began = Instant::now();
            for _ in 0..1000 {
                let (declared, looked) = (black_box(&declared), black_box(&looked));
                let index = super::large_identity_index(declared.len(), looked.len(), declared.iter().copied());
                let actual: Vec<_> = looked.iter().filter(|(key, _)| !index.as_ref().map_or_else(|| declared.contains(key), |set| set.contains(key))).copied().collect();
                assert_eq!(black_box(actual), expected);
            }
            let indexed_ns = began.elapsed().as_nanos() as f64 / 1000.0;
            println!("identities={count}, linear_ns={linear_ns:.0}, indexed_including_build_ns={indexed_ns:.0}");
        }
    }

    #[test]
    fn indexed_buffer_membership_matches_linear_filter_with_duplicate_ranges() {
        for count in [0, 1, 32, 33, 256, 2048] {
            let declared: Vec<usize> = (0..count).map(|i| 0x10000 + (i % 701) * 64).collect();
            for looked_count in [0, 1, 8, 9, 64, 1024, 4096] {
                let looked: Vec<_> = (0..looked_count).map(|i| (0x10000 + ((i * 47) % 1103) * 64, i, i + 7)).collect();
                let index = super::large_identity_index(declared.len(), looked.len(), declared.iter().copied());
                assert_eq!(index.is_some(), count > 32 && looked_count > 8);
                let expected: Vec<_> = looked.iter().filter(|(key, _, _)| !declared.contains(key)).copied().collect();
                let actual: Vec<_> = looked.iter().filter(|(key, _, _)| !index.as_ref().map_or_else(|| declared.contains(key), |set| set.contains(key))).copied().collect();
                assert_eq!(actual, expected, "declared={count},looked={looked_count}");
            }
        }
    }

    #[test]
    fn mapped_barrier_coalesces_concurrent_waiters() {
        use std::sync::{
            Arc, Barrier,
            atomic::{AtomicUsize, Ordering},
        };

        let gate = Arc::new(super::MappedBarrier::new(()));
        let in_first = Arc::new(Barrier::new(2));
        let release_first = Arc::new(Barrier::new(2));
        let flushes = Arc::new(AtomicUsize::new(0));
        let coalesced = Arc::new(AtomicUsize::new(0));

        let g0 = gate.clone();
        let inf = in_first.clone();
        let rel = release_first.clone();
        let fl0 = flushes.clone();
        let t0 = std::thread::spawn(move || {
            let ran = g0
                .wait(|_| -> Result<(), ()> {
                    fl0.fetch_add(1, Ordering::SeqCst);
                    inf.wait();
                    rel.wait();
                    Ok(())
                })
                .unwrap();
            assert!(ran);
        });

        in_first.wait();
        let mut waiters = Vec::new();
        for _ in 0..5 {
            let g = gate.clone();
            let fl = flushes.clone();
            let co = coalesced.clone();
            waiters.push(std::thread::spawn(move || {
                let ran = g
                    .wait(|_| -> Result<(), ()> {
                        fl.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .unwrap();
                if !ran {
                    co.fetch_add(1, Ordering::SeqCst);
                }
            }));
        }
        while gate.needed.load(Ordering::Acquire) < 6 {
            std::thread::yield_now();
        }
        release_first.wait();
        t0.join().unwrap();
        for w in waiters {
            w.join().unwrap();
        }
        assert_eq!(flushes.load(Ordering::SeqCst), 2);
        assert_eq!(coalesced.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn mapped_barrier_flushes_late_arrival_and_retries_after_error() {
        let gate = super::MappedBarrier::new(0usize);
        let err = gate.wait(|n| {
            *n += 1;
            Err("transient")
        });
        assert_eq!(err, Err("transient"));
        assert_eq!(gate.done.load(std::sync::atomic::Ordering::Acquire), 0);

        let ran1 = gate
            .wait(|n| -> Result<(), ()> {
                *n += 1;
                Ok(())
            })
            .unwrap();
        assert!(ran1);
        let ran2 = gate
            .wait(|n| -> Result<(), ()> {
                *n += 1;
                Ok(())
            })
            .unwrap();
        assert!(ran2);
        assert_eq!(*gate.state.lock().unwrap(), 3);
    }

    #[test]
    fn swap_chain_failures_retry_once_per_second_and_success_clears_the_wait() {
        use super::{Duration, Instant, SwapChainRetry};

        let start = Instant::now();
        let mut retry = SwapChainRetry::default();
        let mut attempts = 0;
        for frame in 0..120 {
            retry.attempt(start + Duration::from_millis(frame * 1000 / 60), || {
                attempts += 1;
                Err::<(), _>("desktop unavailable")
            });
        }
        assert_eq!(attempts, 2);
        let recovered = start + Duration::from_secs(2);
        assert_eq!(retry.attempt(recovered, || Ok::<_, ()>(42)), Some(Ok(42)));
        assert_eq!(retry.attempt(recovered, || Ok::<_, ()>(43)), Some(Ok(43)));
    }

    #[test]
    fn memory_the_card_writes_is_kept_first() {
        use windows::Win32::Graphics::Direct3D12::*;
        let high = Some(D3D12_RESIDENCY_PRIORITY_HIGH);
        let own = (D3D12_HEAP_TYPE_DEFAULT, D3D12_MEMORY_POOL_UNKNOWN);
        for flags in [
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL | D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE,
        ] {
            assert_eq!(super::residency_priority(flags, own.0, own.1), high);
        }
        assert_eq!(super::residency_priority(D3D12_RESOURCE_FLAG_NONE, own.0, own.1), None);
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        assert_eq!(super::residency_priority(uav, D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0), None);
        assert_eq!(super::residency_priority(D3D12_RESOURCE_FLAG_NONE, D3D12_HEAP_TYPE_UPLOAD, D3D12_MEMORY_POOL_UNKNOWN), None);
        assert_eq!(super::residency_priority(uav, D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L1), high);
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn a_list_is_found_by_the_number_in_its_name() {
        assert_eq!(super::list_number("leila host list 7"), Some(7));
        assert_eq!(super::list_number("leila host list 158 (debug layer indirect)"), Some(158));
        assert_eq!(super::list_number("leila host list 7x"), None);
        assert_eq!(super::list_number("leila host list 7 x"), None);
        assert_eq!(super::list_number("another list 7"), None);
        assert_eq!(super::list_number(""), None);
    }

    #[test]
    fn what_is_there_is_read_and_the_rest_is_zeros() {
        use crate::memcalls::sys::*;
        const SIZE: usize = 0x8_0000;
        unsafe {
            let at = VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
            assert!(!at.is_null());
            for (from, len) in [(0, 0x1_1000), (0x3_0000, 0x1_0000)] {
                assert!(!VirtualAlloc(at.add(from).cast(), len, MEM_COMMIT, PAGE_READWRITE).is_null());
                at.add(from).write_bytes(0x5a, len);
            }
            let mut out = vec![0x77u8; SIZE - 0x300];
            assert_eq!(super::read_there(at.add(0x300), &mut out), 0x1_1000 - 0x300 + 0x1_0000);
            for (i, &b) in out.iter().enumerate() {
                let from = i + 0x300;
                let there = from < 0x1_1000 || (0x3_0000..0x4_0000).contains(&from);
                assert_eq!(b, if there { 0x5a } else { 0 }, "byte {from:#x}");
            }
            let mut out = vec![0x77u8; 0x1_0000];
            assert_eq!(super::read_there(at.add(0x1000), &mut out), 0x1_0000);
            assert!(out.iter().all(|&b| b == 0x5a));
            let mut out = vec![0x77u8; 0x1_0000];
            assert_eq!(super::read_there(at.add(0x5_0000), &mut out), 0);
            assert!(out.iter().all(|&b| b == 0));
            assert_ne!(VirtualFree(at.cast(), 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn views_in_the_books_alone_are_read_from_their_pages() {
        use crate::watch::test_books::{IN_BOOKS, books};
        use crate::memcalls::sys::*;
        const K: usize = 64 << 10;
        books();
        let (pages, more) = (vec![0x22u8; K], vec![0x33u8; K]);
        unsafe {
            let at = VirtualAlloc(std::ptr::null(), 4 * K, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
            assert!(!at.is_null());
            assert!(!VirtualAlloc(at.cast(), K, MEM_COMMIT, PAGE_READWRITE).is_null());
            at.write_bytes(0x11, K);
            let views = [(at as usize + K, K, pages.as_ptr() as usize), (at as usize + 3 * K, K, more.as_ptr() as usize)];
            IN_BOOKS.lock().unwrap().extend(views);
            let expected = |from: usize| match from / K {
                0 => 0x11,
                1 => 0x22,
                3 => 0x33,
                _ => 0,
            };
            let mut out = vec![0xeeu8; 2 * K - 0x300];
            assert!(super::read_into(at.add(0x300), &mut out));
            assert!(out.iter().enumerate().all(|(i, &b)| b == expected(i + 0x300)));
            let mut out = vec![0xeeu8; 4 * K];
            assert!(!super::read_into(at, &mut out));
            let mut out = vec![0xeeu8; 4 * K - 54];
            super::copy_mapped(out.as_mut_ptr(), at.add(27), 4 * K - 54, false);
            for (i, &b) in out.iter().enumerate() {
                assert_eq!(b, expected(i + 27), "byte {:#x}", i + 27);
            }
            let mut out = vec![0xeeu8; 4 * K];
            assert_eq!(super::read_there(at, &mut out), 3 * K);
            assert!(out.iter().enumerate().all(|(i, &b)| b == expected(i)));
            assert!(crate::texture::committed(at, 2 * K));
            assert!(crate::texture::committed(at.add(K + 5), K - 5));
            assert!(!crate::texture::committed(at, 3 * K));
            assert!(crate::texture::committed(at.add(3 * K), K));
            IN_BOOKS.lock().unwrap().retain(|view| !views.contains(view));
            assert_ne!(VirtualFree(at.cast(), 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn zeros_where_nothing_is_are_lost() {
        use crate::memcalls::sys::*;
        unsafe {
            let at = VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
            assert!(!VirtualAlloc(at.cast(), 4096, MEM_COMMIT, PAGE_READWRITE).is_null());
            at.write_bytes(7, 4096);
            super::zero(at, 4096);
            assert!(std::slice::from_raw_parts(at, 4096).iter().all(|&b| b == 0));
            super::zero(at.add(4096), 4096);
            VirtualFree(at.cast(), 0, MEM_RELEASE);
        }
    }

    #[test]
    fn sparse_copies_preserve_islands_and_observe_remaps() {
        use crate::memcalls::sys::*;
        const N: usize = 5 << 16;
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), N, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
            assert!(!base.is_null());
            let mut expected = vec![0; N];
            for (offset, value) in [(0, 9), (2 << 16, 37), (N - 4096, 85)] {
                let at = base.add(offset);
                assert_eq!(VirtualAlloc(at.cast(), 4096, MEM_COMMIT, PAGE_READWRITE), at.cast());
                at.write_bytes(value, 4096);
                expected[offset..offset + 4096].fill(value);
            }
            for remap in [false, true] {
                if remap {
                    let mut old = 0;
                    assert_ne!(VirtualProtect(base.cast(), 4096, PAGE_NOACCESS, &mut old), 0);
                    expected[..4096].fill(0);
                    let at = base.add(1 << 16);
                    assert_eq!(VirtualAlloc(at.cast(), 4096, MEM_COMMIT, PAGE_READWRITE), at.cast());
                    at.write_bytes(0xc7, 4096);
                    expected[1 << 16..(1 << 16) + 4096].fill(0xc7);
                }
                let mut out = vec![0xee; N];
                super::copy_mapped(out.as_mut_ptr().add(27), base.add(27), N - 54, false);
                assert_eq!(out[27..N - 27], expected[27..N - 27]);
                assert!(out[..27].iter().chain(&out[N - 27..]).all(|&v| v == 0xee));
            }
            assert_ne!(VirtualFree(base.cast(), 0, MEM_RELEASE), 0);
        }
    }

    use super::*;

    #[test]
    fn reset_error_preserves_the_operation_and_hresult() {
        use windows::Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY};
        use windows::core::Error;
        let oom = reset_error("allocator", &Error::from_hresult(E_OUTOFMEMORY));
        assert!(oom.starts_with("a host command allocator did not reset"));
        assert!(oom.contains("0x8007000E"));
        let invalid = Error::from_hresult(E_INVALIDARG);
        assert_eq!(reset_error("list", &invalid), format!("a host command list did not reset ({invalid})"));
    }

    #[test]
    #[ignore = "requires a D3D12 adapter with DXGI memory budgets"]
    fn reset_error_reports_live_memory_budgets() {
        let device = host().expect("D3D12 adapter");
        let desc = unsafe { device.adapter.as_ref().expect("DXGI adapter").GetDesc1() }.unwrap();
        let n = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        eprintln!("D3D12 adapter: {}", String::from_utf16_lossy(&desc.Description[..n]));
        let error = windows::core::Error::from_hresult(windows::Win32::Foundation::E_OUTOFMEMORY);
        let report = reset_error("list", &error);
        eprintln!("{report}");
        for field in ["available RAM ", "available commit ", "DXGI usage/budget: local ", "non-local "] {
            assert!(report.contains(field), "{report}");
        }
    }

    #[test]
    fn warp_adapter_accepts_only_software() {
        let raw = unsafe {
            let Ok(factory) = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            else {
                return;
            };
            factory.EnumWarpAdapter::<IDXGIAdapter>()
        };
        let Ok(raw) = raw else { return };
        let desc = unsafe { raw.cast::<IDXGIAdapter1>().unwrap().GetDesc1().unwrap() };
        eprintln!(
            "EnumWarpAdapter: vendor={:#x}, flags={:#x}",
            desc.VendorId, desc.Flags
        );
        assert_eq!(
            warp_adapter().is_ok(),
            desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
        );
    }

    #[test]
    fn spare_pool_separates_streaming_and_reuses_wb_fallbacks() {
        let mut spare: Spare<(u32, bool)> = Spare::new();
        assert!(spare.give((1, false), 4096, 65536).is_none());
        assert!(spare.give((2, true), 4096, 65536).is_none());
        assert_eq!(take_spare_wb(&mut spare, 4096, false, |x| x.1), Some((1, false)));
        assert_eq!(take_spare_wb(&mut spare, 4096, false, |x| x.1), None);
        assert!(spare.give((3, false), 4096, 65536).is_none());
        assert_eq!(take_spare_wb(&mut spare, 4096, true, |x| x.1), Some((2, true)));
        assert_eq!(take_spare_wb(&mut spare, 4096, true, |x| x.1), Some((3, false)));
    }
}

static BATCH_SPARES: Mutex<Vec<ID3D12Resource>> = Mutex::new(Vec::new());
const BATCH_SPARES_KEPT: usize = 512;

const BATCHES: u32 = 8;

pub(crate) struct HostList {
    allocator: Mutex<(ID3D12CommandAllocator, u64)>,
    pub(crate) list: ID3D12GraphicsCommandList,
    list7: Option<ID3D12GraphicsCommandList7>,
    deferred: Mutex<Deferred>,
    pub(crate) queries: Mutex<crate::query::Recording>,
    query_readback: OnceLock<Option<(ID3D12Resource, usize)>>,
    scratch: Mutex<Scratch>,
    shared_scratch: Mutex<Scratch>,
    states: Mutex<States>,
    twins: Mutex<std::collections::HashMap<usize, TwinUse, std::hash::BuildHasherDefault<AddressHash>>>,
    alias_tracker: Mutex<crate::alias_rt::ListAliasTracker>,
    activations: Mutex<Vec<(std::sync::Arc<crate::resource::HostTexture>, bool)>>,
    has_prelude_uploads: std::sync::atomic::AtomicBool,
    has_twins: std::sync::atomic::AtomicBool,
    prelude: Mutex<Option<(Prelude, u64)>>,
    pipelines: std::sync::Arc<Mutex<std::collections::BTreeSet<String>>>,
    #[cfg(feature = "diagnostics")]
    indirects: indirects::Shared,
    budget: OnceLock<Option<Budget>>,
    card_budget: OnceLock<Option<ID3D12Resource>>,
    indirect_args: Mutex<Option<(ID3D12Resource, u64)>>,
    batch_args: Mutex<(Vec<ID3D12Resource>, u32)>,
    coming: Mutex<Option<(usize, std::sync::Arc<aside::Coming>)>>,
    epoch: std::sync::atomic::AtomicU64,
    title_calls: std::sync::atomic::AtomicU64,
    pub(crate) twin_seq: std::sync::atomic::AtomicU64,
    indirect_run: Mutex<Option<(crate::indirect::merge::Run, Option<crate::indirect::merge::Held>)>>,
    holding: std::sync::atomic::AtomicBool,
    has_placed: std::sync::atomic::AtomicBool,
    upscale: std::sync::atomic::AtomicU64,
    hudless: std::sync::atomic::AtomicU64,
    left_open: [std::sync::atomic::AtomicU64; 2],
    mesh_bound: std::sync::atomic::AtomicBool,
    rests: std::sync::atomic::AtomicU64,
    _alive: Counted,
    meter: AtomicU32,
    pipeline_meter: AtomicU32,
    pipeline_cmds: AtomicU32,
    #[cfg(feature = "diagnostics")]
    notes: std::sync::Arc<Mutex<Vec<Note>>>,
    #[cfg(feature = "diagnostics")]
    stamps: OnceLock<Option<(ID3D12QueryHeap, ID3D12Resource)>>,
}

type Prelude = (ID3D12CommandAllocator, ID3D12GraphicsCommandList);

static PRELUDES: Mutex<Vec<(Prelude, u64)>> = Mutex::new(Vec::new());

impl Drop for HostList {
    fn drop(&mut self) {
        crate::streamline::discard_pending(*self.upscale.get_mut());
        if self.prelude.get_mut().unwrap_or_else(|e| e.into_inner()).is_some() {
            PRELUDES_ALIVE.fetch_sub(1, Ordering::Relaxed);
        }
        let mut uavs = Vec::new();
        if let Some(card) = self.card_budget.take().flatten() {
            uavs.push((card, uav_pool::CARD_BUDGET_BYTES));
        }
        if let Some(ind) = self.indirect_args.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
            uavs.push(ind);
        }
        let batches = std::mem::take(&mut self.batch_args.get_mut().unwrap_or_else(|e| e.into_inner()).0);
        uavs.extend(batches.into_iter().map(|b| (b, uav_pool::BATCH_ARGS_BYTES)));
        uav_pool::retire_uavs(uavs);
    }
}

fn preludes_kept() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        let found = std::env::var("LEILA_PRELUDES_KEPT").ok().and_then(|v| v.trim().parse::<u64>().ok());
        crate::residency::scaled_default(found, 32, 256).min(4096) as usize
    })
}

pub(crate) fn trim_preludes(keep: usize) -> usize {
    let gone: Vec<(Prelude, u64)> = {
        let mut kept = PRELUDES.lock().unwrap_or_else(|e| e.into_inner());
        if kept.len() <= keep {
            return 0;
        }
        kept.sort_by_key(|&(_, made)| std::cmp::Reverse(made));
        kept.drain(keep..).collect()
    };
    let n = gone.len();
    PRELUDES_ALIVE.fetch_sub(n as u64, Ordering::Relaxed);
    drop(gone);
    n
}

pub(crate) fn preludes_idle() -> usize {
    PRELUDES.lock().unwrap_or_else(|e| e.into_inner()).len()
}

fn prelude_pool() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PRELUDE_POOL").is_none_or(|v| v != "0"))
}

pub(crate) static PRELUDES_ALIVE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn fresh_open() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_FRESH_OPEN").is_none_or(|v| v != "0"))
}

static FRESH_OPEN: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn fresh_open_line(frames: f64) {
    let [open, kept, closed] = [0, 1, 2].map(|i| FRESH_OPEN[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if open + kept + closed > 0.0 {
        tracing::info!(
            "new host lists for the title's lists left open per frame (LEILA_FRESH_OPEN=0: closed at once): {open:.1}, \
             {kept:.1} resets of the title found them so and had nothing to undo, {closed:.2} closed after all"
        );
    }
}

fn lazy_prelude() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LAZY_PRELUDE").is_none_or(|v| v != "0"))
}

pub(crate) fn allocator_trim() -> Option<u64> {
    static S: OnceLock<Option<u64>> = OnceLock::new();
    *S.get_or_init(|| {
        std::env::var_os("LEILA_ALLOCATOR_TRIM").is_some_and(|v| v == "1").then(|| {
            std::env::var("LEILA_ALLOCATOR_TRIM_S")
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(30u64)
                .clamp(5, 3600)
        })
    })
}

pub(crate) static ALLOCATOR_TRIMS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn allocator_refresh(allocator: &mut ID3D12CommandAllocator, made: &mut u64, count: &std::sync::atomic::AtomicU64) -> bool {
    let Some(secs) = allocator_trim() else {
        return false;
    };
    let now = now_ms();
    if now.saturating_sub(*made) < secs * 1000 {
        return false;
    }
    let Some(host) = host() else {
        return false;
    };
    let fresh: windows::core::Result<ID3D12CommandAllocator> =
        unsafe { host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) };
    match fresh {
        Ok(fresh) => {
            retire(std::mem::replace(allocator, fresh));
            *made = now;
            count.fetch_add(1, Ordering::Relaxed);
            true
        }
        Err(_) => {
            *made = now;
            false
        }
    }
}

#[cfg(feature = "diagnostics")]
const STAMPS: u32 = 4096;

#[cfg(feature = "diagnostics")]
type Note = (String, Option<(u64, u64)>);

type States = std::collections::HashMap<
    usize,
    (u32, u32, std::sync::Arc<crate::resource::HostTexture>),
>;

struct TwinUse {
    depth: std::sync::Arc<crate::resource::HostTexture>,
    twin: std::sync::Arc<crate::resource::Twin>,
    needs: [bool; 2],
    behind: [Option<bool>; 2],
    writing: bool,
    late: bool,
}

struct PreludePlan {
    syncs: Vec<(std::sync::Arc<crate::resource::HostTexture>, std::sync::Arc<crate::resource::Twin>, bool)>,
    aliasing: Vec<D3D12_RESOURCE_BARRIER>,
    to_copy: Vec<D3D12_RESOURCE_BARRIER>,
    barriers: Vec<D3D12_RESOURCE_BARRIER>,
    uploads: Vec<(crate::texture::PreludeUpload, bool)>,
    detiles: Vec<std::sync::Arc<crate::texture::Staging>>,
    _aliased: Vec<(std::sync::Arc<crate::resource::HostTexture>, bool)>,
    activations: Vec<(std::sync::Arc<crate::resource::HostTexture>, u32, bool)>,
    ahead_activations: Vec<std::sync::Arc<crate::resource::HostTexture>>,
    submission: u64,
    card: Option<(ID3D12Resource, Vec<card_copy::CardCopy>)>,
    card_wait: bool,
}

struct PreludeJob {
    list: *const HostList,
    plan: PreludePlan,
}

unsafe impl Send for PreludeJob {}
unsafe impl Sync for PreludeJob {}

struct PreludeSlots(Vec<std::cell::UnsafeCell<Option<ID3D12CommandList>>>);

unsafe impl Sync for PreludeSlots {}

impl PreludeSlots {
    unsafe fn write(&self, index: usize, value: Option<ID3D12CommandList>) {
        unsafe { *self.0[index].get() = value };
    }
}

fn all_unique_ptrs(ptrs: &[usize]) -> bool {
    if ptrs.len() < 2 {
        return true;
    }
    let mut sorted = ptrs.to_vec();
    sorted.sort_unstable();
    sorted.windows(2).all(|w| w[0] != w[1])
}

fn record_preludes(jobs: &[(usize, PreludeJob)]) -> Vec<Option<ID3D12CommandList>> {
    if jobs.is_empty() {
        return Vec::new();
    }
    let detiles_serial = crate::gpudetile::detiler().is_some()
        && jobs.iter().any(|(_, j)| !j.plan.detiles.is_empty() || !j.plan.uploads.is_empty());
    let parallel = jobs.len() >= 4 && !detiles_serial && {
        let ptrs: Vec<usize> = jobs.iter().map(|(_, j)| j.list as usize).collect();
        all_unique_ptrs(&ptrs)
    };
    if !parallel {
        return jobs
            .iter()
            .map(|(_, job)| {
                unsafe { (*job.list).record_prelude(&job.plan) }
            })
            .collect();
    }
    let slots = PreludeSlots((0..jobs.len()).map(|_| std::cell::UnsafeCell::new(None)).collect());
    crate::land::each_under(jobs.len(), &|i| {
        let job = &jobs[i].1;
        let cmd = unsafe { (*job.list).record_prelude(&job.plan) };
        unsafe { slots.write(i, cmd) };
    });
    slots.0.into_iter().map(std::cell::UnsafeCell::into_inner).collect()
}

#[cfg(test)]
mod prelude_tests {
    use super::all_unique_ptrs;

    #[test]
    fn unique_ptr_check_guards_parallel_prelude_recording() {
        assert!(all_unique_ptrs(&[]));
        assert!(all_unique_ptrs(&[1]));
        assert!(all_unique_ptrs(&[30, 10, 20, 40]));
        assert!(!all_unique_ptrs(&[10, 20, 10, 30]));
    }
}

const PLANE_CORNERS: &str = r#"
float4 corner(uint i : SV_VertexID) : SV_Position {
    return float4(float(i & 1) * 4.0 - 1.0, float(i >> 1) * 4.0 - 1.0, 0.0, 1.0);
}
"#;
const PLANE_STEPS: &str = r#"
#define RS "DescriptorTable(SRV(t0), visibility = SHADER_VISIBILITY_PIXEL)"
Texture2DArray<uint> twin : register(t0);
[RootSignature(RS)]
float plane(float4 p : SV_Position) : SV_Depth {
    return float(twin.Load(int4(int2(p.xy), 0, 0))) * asfloat(0x37800080);
}
"#;
const PLANE_FLOATS: &str = r#"
#define RS "DescriptorTable(SRV(t0), visibility = SHADER_VISIBILITY_PIXEL)"
Texture2DArray<float> twin : register(t0);
[RootSignature(RS)]
float plane(float4 p : SV_Position) : SV_Depth {
    return twin.Load(int4(int2(p.xy), 0, 0));
}
"#;

struct PlanePass {
    made: Mutex<Vec<(bool, i32, Option<PlanePipeline>)>>,
}

type PlanePipeline = (ID3D12RootSignature, ID3D12PipelineState);

unsafe impl Send for PlanePass {}
unsafe impl Sync for PlanePass {}

fn plane_views(
    device: &ID3D12Device,
    plane: &ID3D12Resource,
    desc: &D3D12_RESOURCE_DESC,
    step: u32,
) -> windows::core::Result<ID3D12DescriptorHeap> {
    let mips = u32::from(desc.MipLevels);
    let count = u32::from(desc.DepthOrArraySize) * mips;
    unsafe {
        let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: count,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })?;
        crate::cardledger::descriptors(&heap);
        let mut cpu = heap.GetCPUDescriptorHandleForHeapStart();
        for slot in 0..count {
            let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: if desc.Format == DXGI_FORMAT_R16_TYPELESS { DXGI_FORMAT_R16_UINT } else { DXGI_FORMAT_R32_FLOAT },
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                        MostDetailedMip: slot % mips,
                        MipLevels: 1,
                        FirstArraySlice: slot / mips,
                        ArraySize: 1,
                        ..Default::default()
                    },
                },
            };
            device.CreateShaderResourceView(plane, Some(&view), cpu);
            cpu.ptr += step as usize;
        }
        Ok(heap)
    }
}

pub(crate) fn compile(
    source: &str,
    entry: windows::core::PCSTR,
    target: windows::core::PCSTR,
) -> windows::core::Result<Vec<u8>> {
    let (entry, target) = unsafe { (entry.to_string().unwrap_or_default(), target.to_string().unwrap_or_default()) };
    crate::hlsl::compile_for("a shader of ours", source, &entry, &target)
}

fn composer_aside(format: DXGI_FORMAT) -> Option<Result<crate::compose::Composer, String>> {
    type Slot = Option<(i32, Option<Result<crate::compose::Composer, String>>)>;
    static SLOT: Mutex<Slot> = Mutex::new(None);
    let make = move || {
        let made = host()
            .ok_or_else(|| "no host".to_string())
            .and_then(|host| crate::compose::Composer::new(host, format).map_err(|e| e.to_string()));
        let mut slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((f, kept)) = slot.as_mut()
            && *f == format.0
            && kept.is_none()
        {
            *kept = Some(made);
        }
    };
    let mut slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
    match slot.as_mut() {
        Some((f, kept)) if *f == format.0 => {
            let made = kept.take();
            if made.is_some() {
                *slot = None;
            }
            made
        }
        _ => {
            *slot = Some((format.0, None));
            drop(slot);
            let _ = std::thread::Builder::new().name("leila-composer".into()).spawn(make);
            None
        }
    }
}

fn composer_aside_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_COMPOSER_ASIDE").is_some_and(|v| v == "1"))
}

impl PlanePass {
    fn pipeline(&'static self, steps: bool, format: DXGI_FORMAT) -> Option<PlanePipeline> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, pipeline)) = made.iter().find(|m| (m.0, m.1) == (steps, format.0)) {
            return pipeline.clone();
        }
        if !cfg!(test) && std::env::var_os("LEILA_PLANE_ASIDE").is_some_and(|v| v == "1") {
            made.push((steps, format.0, None));
            drop(made);
            let _ = std::thread::Builder::new().name("leila-plane-pipeline".into()).spawn(move || {
                let pipeline = Self::made_now(steps, format);
                let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(kept) = made.iter_mut().find(|m| (m.0, m.1) == (steps, format.0)) {
                    kept.2 = pipeline;
                }
            });
            return None;
        }
        let pipeline = Self::made_now(steps, format);
        made.push((steps, format.0, pipeline.clone()));
        pipeline
    }

    fn made_now(steps: bool, format: DXGI_FORMAT) -> Option<PlanePipeline> {
        match Self::make(steps, format) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    steps,
                    format = format.0,
                    "no pipeline to draw a depth plane from its twin: such planes stay as they are"
                );
                None
            }
        }
    }

    fn make(steps: bool, format: DXGI_FORMAT) -> windows::core::Result<PlanePipeline> {
        use windows::core::s;
        let device = &host().ok_or_else(windows::core::Error::empty)?.device;
        let source = if steps { PLANE_STEPS } else { PLANE_FLOATS };
        let ps = compile(source, s!("plane"), s!("ps_5_1"))?;
        let vs = if crate::hlsl::is_dxil(&ps) {
            crate::hlsl::dxc_compile_for("the depth planes' corners", PLANE_CORNERS, "corner", "vs_6_0")?
        } else {
            compile(PLANE_CORNERS, s!("corner"), s!("vs_5_1"))?
        };
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytes.as_ptr().cast(),
            BytecodeLength: bytes.len(),
        };
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &ps[..])?;
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                    DepthEnable: true.into(),
                    DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                    DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                DSVFormat: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            };
            let pipeline: ID3D12PipelineState = device.CreateGraphicsPipelineState(&desc)?;
            Ok((root, pipeline))
        }
    }
}

fn record_plane_pass(
    list: &ID3D12GraphicsCommandList,
    depth: &ID3D12Resource,
    plane: &ID3D12Resource,
    views: &Mutex<Option<ID3D12DescriptorHeap>>,
) {
    static PASS: PlanePass = PlanePass { made: Mutex::new(Vec::new()) };
    let Some(host) = host() else { return };
    let (of, twin) = unsafe { (depth.GetDesc(), plane.GetDesc()) };
    let steps = twin.Format.0 == 53;
    let format = DXGI_FORMAT(match of.Format.0 {
        44 => 45,
        19 => 20,
        typed => typed,
    });
    let Some((root, pipeline)) = PASS.pipeline(steps, format) else {
        return;
    };
    let step = unsafe { host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
    let heap = {
        let mut views = views.lock().unwrap_or_else(|e| e.into_inner());
        match views.as_ref() {
            Some(heap) => heap.clone(),
            None => match plane_views(&host.device, plane, &twin, step) {
                Ok(heap) => views.insert(heap).clone(),
                Err(e) => {
                    tracing::warn!(error = %e, "no descriptor heap for a depth-plane twin");
                    return;
                }
            },
        }
    };
    let base = unsafe {
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        heap.GetGPUDescriptorHandleForHeapStart()
    };
    for slice in 0..u32::from(of.DepthOrArraySize) {
        for mip in 0..u32::from(of.MipLevels) {
            let slot = slice * u32::from(of.MipLevels) + mip;
            let target = D3D12_DEPTH_STENCIL_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_DSV {
                        MipSlice: mip,
                        FirstArraySlice: slice,
                        ArraySize: 1,
                    },
                },
                ..Default::default()
            };
            let target = host.dsv(depth, Some(&target));
            let (width, height) = ((of.Width >> mip).max(1) as u32, (of.Height >> mip).max(1));
            let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: base.ptr + u64::from(slot) * u64::from(step) };
            unsafe {
                list.SetGraphicsRootSignature(&root);
                list.SetPipelineState(&pipeline);
                list.SetGraphicsRootDescriptorTable(0, gpu);
                list.OMSetRenderTargets(0, None, false, Some(&target));
                list.RSSetViewports(&[D3D12_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: width as f32,
                    Height: height as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]);
                list.RSSetScissorRects(&[RECT {
                    left: 0,
                    top: 0,
                    right: width as i32,
                    bottom: height as i32,
                }]);
                list.IASetPrimitiveTopology(
                    windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4),
                );
                list.DrawInstanced(3, 1, 0, 0);
            }
            crate::resource::PLANES[0].fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn record_twin_copy(
    list: &ID3D12GraphicsCommandList,
    depth: &ID3D12Resource,
    twin: &crate::resource::Twin,
    colour: bool,
) {
    let (from, to) = if colour {
        (depth, &twin.colour.texture)
    } else {
        (&twin.colour.texture, depth)
    };
    crate::resource::TWINS[2 + usize::from(colour)].fetch_add(1, Ordering::Relaxed);
    if colour && twin.plane.is_some() {
        crate::resource::PLANES[1].fetch_add(1, Ordering::Relaxed);
    }
    let Some(through) = &twin.through else {
        { let _m = crate::marks::copy(list, "ours: texture twin, whole"); unsafe { list.CopyResource(to, from) }; }
        return;
    };
    let Some(host) = host() else { return };
    let of = unsafe { depth.GetDesc() };
    let planes = u32::from(of.MipLevels) * u32::from(of.DepthOrArraySize);
    let mut rows = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); planes as usize];
    unsafe {
        host.device.GetCopyableFootprints(
            &of,
            planes,
            planes,
            0,
            Some(rows.as_mut_ptr()),
            None,
            None,
            None,
        );
    }
    let (first_from, first_to) = if colour { (planes, 0) } else { (0, planes) };
    let subresource = |texture: &ID3D12Resource, index: u32| D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index,
        },
    };
    let placed = |row: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { std::mem::transmute_copy(through) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: *row,
        },
    };
    let (common, source, dest) = (
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    unsafe {
        crate::barstat::rb(list, &[transition(through, common, dest)]);
        for (i, row) in rows.iter().enumerate() {
            let index = first_from + i as u32;
            { let _m = crate::marks::copy(list, "ours: texture twin, out to rows"); list.CopyTextureRegion(&placed(row), 0, 0, 0, &subresource(from, index), None); }
        }
        crate::barstat::rb(list, &[transition(through, dest, source)]);
        for (i, row) in rows.iter().enumerate() {
            let index = first_to + i as u32;
            { let _m = crate::marks::copy(list, "ours: texture twin, in from rows"); list.CopyTextureRegion(&subresource(to, index), 0, 0, 0, &placed(row), None); }
        }
        crate::barstat::rb(list, &[transition(through, source, common)]);
    }
}

pub(crate) fn dred_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| cfg!(feature = "diagnostics") && crate::switch::on("LEILA_D3D12_DRED") && !dred_faults() && !dred_light())
}

pub(crate) fn dred_light() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(feature = "diagnostics") && std::env::var_os("LEILA_D3D12_DRED").is_some_and(|v| v == "light")
    })
}

pub(crate) fn dred_any() -> bool {
    dred_on() || dred_light() || dred_faults()
}

pub(crate) fn dred_faults() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(feature = "diagnostics") && std::env::var_os("LEILA_D3D12_DRED").is_some_and(|v| v == "faults")
    })
}

#[cfg(feature = "diagnostics")]
#[allow(clippy::type_complexity)]
static LIST_NOTES: Mutex<
    std::collections::BTreeMap<
        u32,
        (
            std::sync::Weak<Mutex<Vec<Note>>>,
            std::sync::Weak<Mutex<std::collections::BTreeSet<String>>>,
            std::sync::Weak<Mutex<indirects::Indirects>>,
        ),
    >,
> = Mutex::new(std::collections::BTreeMap::new());

#[cfg(feature = "diagnostics")]
fn list_number(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("leila host list ")?;
    let digits = rest.split(' ').next()?;
    (rest.len() == digits.len() || rest[digits.len()..].starts_with(" (")).then(|| digits.parse().ok()).flatten()
}

static MESH_GROUPS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

static BUDGET_NOTES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn card_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_INDIRECT_CARD_BUDGET").is_none_or(|v| v != "0"))
}

fn indirect_give_back() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LEILA_INDIRECT_GIVE_BACK").is_some_and(|v| v == "1");
        if on {
            tracing::info!("indirect argument scratch goes back to the pool at each list reset (LEILA_INDIRECT_GIVE_BACK=1)");
        }
        on
    })
}

fn budget_pack() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_BUDGET_PACK").is_some_and(|v| v == "1"))
}

const BUDGET_SLOT: u64 = 256;
const BUDGET_SLAB: u64 = 64 << 10;

#[allow(clippy::type_complexity)]
static BUDGET_SLABS: Mutex<(Vec<(ID3D12Resource, usize)>, Vec<(usize, u64)>)> = Mutex::new((Vec::new(), Vec::new()));

enum Budget {
    Own(ID3D12Resource, usize),
    Packed(BudgetSlot),
}

struct BudgetSlot {
    buffer: ID3D12Resource,
    slab: usize,
    offset: u64,
    data: usize,
}

struct BudgetFree(usize, u64);

impl Drop for BudgetFree {
    fn drop(&mut self) {
        BUDGET_SLABS.lock().unwrap_or_else(|e| e.into_inner()).1.push((self.0, self.1));
    }
}

impl Drop for BudgetSlot {
    fn drop(&mut self) {
        retire(BudgetFree(self.slab, self.offset));
    }
}

impl Budget {
    fn new() -> Option<Budget> {
        if !budget_pack() {
            let (b, d) = host()?.shared_buffer(BUDGET_SLOT)?;
            return Some(Budget::Own(b, d as usize));
        }
        let mut slabs = BUDGET_SLABS.lock().unwrap_or_else(|e| e.into_inner());
        if slabs.1.is_empty() {
            let (buffer, data) = host()?.shared_buffer(BUDGET_SLAB)?;
            name(&buffer, || "indirect budgets".into());
            let at = slabs.0.len();
            slabs.0.push((buffer, data as usize));
            slabs.1.extend((0..BUDGET_SLAB / BUDGET_SLOT).rev().map(|k| (at, k * BUDGET_SLOT)));
        }
        let (slab, offset) = slabs.1.pop()?;
        let (buffer, data) = &slabs.0[slab];
        let (buffer, data) = (buffer.clone(), data + offset as usize);
        drop(slabs);
        unsafe { std::ptr::write_bytes(data as *mut u8, 0, BUDGET_SLOT as usize) };
        Some(Budget::Packed(BudgetSlot { buffer, slab, offset, data }))
    }

    fn data(&self) -> usize {
        match self {
            Budget::Own(_, data) => *data,
            Budget::Packed(slot) => slot.data,
        }
    }

    fn place(&self) -> (&ID3D12Resource, u64) {
        match self {
            Budget::Own(buffer, _) => (buffer, 0),
            Budget::Packed(slot) => (&slot.buffer, slot.offset),
        }
    }
}

fn close_lean() -> u8 {
    static LEAN: OnceLock<u8> = OnceLock::new();
    *LEAN.get_or_init(|| match std::env::var("LEILA_CLOSE_LEAN").as_deref() {
        Err(_) | Ok("0") => 0,
        Ok("notes") => 1,
        Ok(_) => 2,
    })
}

#[cfg(feature = "diagnostics")]
fn timing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_GPU_TIMING"))
}

#[cfg(feature = "diagnostics")]
fn gpu_times() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_GPU_TIMES"))
}

pub(crate) fn name(object: &impl Interface, text: impl FnOnce() -> String) {
    #[cfg(feature = "diagnostics")]
    if crate::book::on()
        && let Ok(resource) = object.cast::<ID3D12Resource>()
    {
        let text = text();
        crate::book::made(&resource, || text.clone());
        return name_it(object, || text);
    }
    name_it(object, text);
}

fn name_it(object: &impl Interface, text: impl FnOnce() -> String) {
    #[cfg(any(feature = "diagnostics", feature = "record"))]
    if crate::replay::record::on() {
        let text = text();
        crate::replay::record::name(object, &text);
        if dred_any()
            && let Ok(object) = object.cast::<ID3D12Object>()
        {
            let _ = unsafe { object.SetName(&windows::core::HSTRING::from(text)) };
        }
        return;
    }
    if dred_any()
        && let Ok(object) = object.cast::<ID3D12Object>()
    {
        let _ = unsafe { object.SetName(&windows::core::HSTRING::from(text())) };
    }
}

struct Counted {
    fresh: std::sync::atomic::AtomicBool,
}

impl Counted {
    fn new() -> Counted {
        ALIVE[0].fetch_add(1, Ordering::Relaxed);
        LISTS[3].fetch_add(1, Ordering::Relaxed);
        Counted {
            fresh: std::sync::atomic::AtomicBool::new(true),
        }
    }

    fn used(&self) {
        if self.fresh.swap(false, Ordering::Relaxed) {
            LISTS[3].fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        ALIVE[0].fetch_sub(1, Ordering::Relaxed);
        self.used();
    }
}

struct Chunk {
    buffer: ID3D12Resource,
    data: usize,
    gpu: u64,
    wb: bool,
    card: bool,
}

unsafe impl Send for Chunk {}

#[derive(Default)]
struct Scratch {
    chunks: Vec<(Chunk, u64)>,
    current: usize,
    used: u64,
    shared: bool,
}

impl Scratch {
    fn shared() -> Self {
        Scratch {
            chunks: Vec::new(),
            current: 0,
            used: 0,
            shared: true,
        }
    }
}

unsafe impl Send for Scratch {}

impl Drop for Scratch {
    fn drop(&mut self) {
        give_chunks_to(std::mem::take(&mut self.chunks), self.shared);
    }
}

const SCRATCH_CHUNK: u64 = 4 << 20;
const SCRATCH_FIRST: u64 = 256 << 10;
const SPARE_MOST: u64 = 128 << 20;
const SPARE_FLOOR: u64 = 16 << 20;
const SPARE_KEPT: u64 = 1 << 30;
const SPARE_CARD_MOST: u64 = 192 << 20;

fn scratch_pool() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SCRATCH_POOL").is_none_or(|v| v != "0"))
}

fn scratch_at_landing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SCRATCH_AT_LANDING").is_none_or(|v| v != "0"))
}

struct Spare<T> {
    kept: Vec<(T, u64)>,
    bytes: u64,
    low: u64,
}

impl<T> Spare<T> {
    const fn new() -> Self {
        Spare { kept: Vec::new(), bytes: 0, low: 0 }
    }

    fn take(&mut self, size: u64) -> Option<T> {
        self.take_if(size, |_| true)
    }

    fn take_if(&mut self, size: u64, pred: impl Fn(&T) -> bool) -> Option<T> {
        let at = self.kept.iter().rposition(|(t, s)| *s == size && pred(t))?;
        self.bytes -= size;
        self.low = self.low.min(self.bytes);
        Some(self.kept.remove(at).0)
    }

    fn trim(&mut self) -> Vec<(T, u64)> {
        self.trim_above(0)
    }

    fn trim_above(&mut self, floor: u64) -> Vec<(T, u64)> {
        let mut out = Vec::new();
        let mut left = self.low.saturating_sub(floor);
        while let Some(at) = self.kept.iter().position(|(_, s)| *s <= left) {
            let (thing, size) = self.kept.remove(at);
            left -= size;
            self.bytes -= size;
            out.push((thing, size));
        }
        self.low = self.bytes;
        out
    }

    fn trim_to(&mut self, most: u64) -> Vec<(T, u64)> {
        if self.bytes <= most { return Vec::new(); }
        if most == 0 {
            self.bytes = 0;
            self.low = 0;
            return std::mem::take(&mut self.kept);
        }
        let mut count = 0;
        for (_, size) in &self.kept {
            self.bytes -= size;
            count += 1;
            if self.bytes <= most { break; }
        }
        self.low = self.low.min(self.bytes);
        self.kept.drain(..count).collect()
    }

    fn give(&mut self, thing: T, size: u64, most: u64) -> Option<T> {
        if self.bytes + size > most {
            return Some(thing);
        }
        self.bytes += size;
        self.kept.push((thing, size));
        None
    }
}

fn scratch_shared() -> bool {
    crate::toggled!("LEILA_SCRATCH_SHARED")
}

static SPARE: Mutex<Spare<Chunk>> = Mutex::new(Spare::new());
static SPARE_SHARED: Mutex<Spare<Chunk>> = Mutex::new(Spare::new());
static SPARE_CARD: Mutex<Spare<Chunk>> = Mutex::new(Spare::new());
static SPARE_CARD_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn scratch_card(host: &Host) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = match std::env::var_os("LEILA_SCRATCH_CARD") {
            Some(v) if v == "1" => {
                host.discrete_nvidia()
                    && host.mapped_card_memory()
                    && host.video_memory().is_some_and(|v| v[0] >= 12 << 30)
            }
            Some(v) if v == "force" => host.mapped_card_memory(),
            _ => false,
        };
        if on {
            let budget_mb = host.video_memory().map_or(0, |v| v[0] >> 20);
            tracing::info!(
                budget_mb,
                cap_mb = SPARE_CARD_MOST >> 20,
                "list scratch in CPU-mapped card memory (LEILA_SCRATCH_CARD)"
            );
        }
        on
    })
}

pub(crate) fn scratch_wb(host: &Host) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var_os("LEILA_SCRATCH_WB") {
        Some(v) if v == "0" => false,
        Some(_) => true,
        None => host.discrete_nvidia(),
    })
}

#[allow(dead_code)]
fn take_spare_wb<T>(spare: &mut Spare<T>, size: u64, wb: bool, is_wb: impl Fn(&T) -> bool) -> Option<T> {
    spare
        .take_if(size, |t| is_wb(t) == wb)
        .or_else(|| wb.then(|| spare.take(size)).flatten())
}

fn take_chunk(host: &Host, size: u64, wb: bool) -> Option<(Chunk, u64)> {
    take_chunk_kind(host, size, wb, false, false)
}

fn take_chunk_kind(host: &Host, size: u64, wb: bool, shared: bool, card_ok: bool) -> Option<(Chunk, u64)> {
    let any = scratch_any_size();
    if card_ok && !shared {
        if scratch_pool() {
            let mut spare = SPARE_CARD.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((chunk, size)) = take_kept(&mut spare, size, any, |_| true) {
                SPARE_CARD_BYTES.fetch_sub(size, Ordering::Relaxed);
                ALIVE[3].fetch_sub(1, Ordering::Relaxed);
                ALIVE[4].fetch_sub(size, Ordering::Relaxed);
                ALIVE[5].fetch_add(1, Ordering::Relaxed);
                return Some((chunk, size));
            }
        }
        let lane = reserve::chunk_lane(host, size, wb, false, true);
        if let Some(chunk) = lane.and_then(reserve::take_chunk) {
            ALIVE[1].fetch_add(1, Ordering::Relaxed);
            ALIVE[2].fetch_add(size, Ordering::Relaxed);
            return Some((chunk, size));
        }
        let started = Instant::now();
        if let Some(chunk) = new_card_chunk(host, size) {
            if lane.is_some() {
                reserve::made_by_list(started);
            }
            ALIVE[1].fetch_add(1, Ordering::Relaxed);
            ALIVE[2].fetch_add(size, Ordering::Relaxed);
            return Some((chunk, size));
        }
    }
    let pool = if shared { &SPARE_SHARED } else { &SPARE };
    if scratch_pool() {
        let mut spare = pool.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((chunk, size)) = take_kept(&mut spare, size, any, |c| shared || c.wb == wb)
            .or_else(|| (wb && !shared).then(|| take_kept(&mut spare, size, any, |_| true)).flatten())
        {
            ALIVE[3].fetch_sub(1, Ordering::Relaxed);
            ALIVE[4].fetch_sub(size, Ordering::Relaxed);
            ALIVE[5].fetch_add(1, Ordering::Relaxed);
            return Some((chunk, size));
        }
    }
    let lane = reserve::chunk_lane(host, size, wb, shared, false);
    if let Some(chunk) = lane.and_then(reserve::take_chunk) {
        ALIVE[1].fetch_add(1, Ordering::Relaxed);
        ALIVE[2].fetch_add(size, Ordering::Relaxed);
        return Some((chunk, size));
    }
    let started = Instant::now();
    let chunk = new_chunk(host, size, wb, shared, false)?;
    if lane.is_some() {
        reserve::made_by_list(started);
    }
    ALIVE[1].fetch_add(1, Ordering::Relaxed);
    ALIVE[2].fetch_add(size, Ordering::Relaxed);
    Some((chunk, size))
}

fn new_card_chunk(host: &Host, size: u64) -> Option<Chunk> {
    let (buffer, data) = host.mapped_card_buffer(size, false)?;
    name(&buffer, || "list card scratch".into());
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    Some(Chunk {
        buffer,
        data: data as usize,
        gpu,
        wb: false,
        card: true,
    })
}

fn new_chunk(host: &Host, size: u64, wb: bool, shared: bool, card: bool) -> Option<Chunk> {
    if !shared && card && let Some(chunk) = new_card_chunk(host, size) {
        return Some(chunk);
    }
    let (buffer, data, actual_wb) = if shared {
        let (b, d) = host.shared_buffer(size)?;
        crate::cardledger::shared_use(&b, crate::cardledger::Use::ListScratch);
        name(&b, || "list shared scratch".into());
        (b, d, false)
    } else {
        let (b, d, actual_wb) = host.upload_buffer_maybe_wb(size, wb)?;
        crate::cardledger::shared_use(&b, crate::cardledger::Use::ListScratch);
        name(&b, || "list scratch".into());
        (b, d, actual_wb)
    };
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    Some(Chunk {
        buffer,
        data: data as usize,
        gpu,
        wb: actual_wb,
        card: false,
    })
}

fn take_kept<T>(spare: &mut Spare<T>, size: u64, any: bool, fits: impl Fn(&T) -> bool) -> Option<(T, u64)> {
    spare.take_if(size, &fits).map(|c| (c, size)).or_else(|| {
        (any && size == SCRATCH_FIRST)
            .then(|| spare.take_if(SCRATCH_CHUNK, &fits).map(|c| (c, SCRATCH_CHUNK)))
            .flatten()
    })
}

fn scratch_any_size() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SCRATCH_ANY_SIZE").is_none_or(|v| v != "0"))
}

fn give_chunks(chunks: Vec<(Chunk, u64)>) {
    give_chunks_to(chunks, false);
}

fn give_chunks_to(chunks: Vec<(Chunk, u64)>, shared: bool) {
    if chunks.is_empty() {
        return;
    }
    let mut freed = Vec::new();
    let mut card_chunks = Vec::new();
    {
        let pool = if shared { &SPARE_SHARED } else { &SPARE };
        let mut spare = pool.lock().unwrap_or_else(|e| e.into_inner());
        for (chunk, size) in chunks {
            if chunk.card && !shared {
                card_chunks.push((chunk, size));
                continue;
            }
            let back = if scratch_pool() {
                let limit = if keep_freed() && !crate::residency::limited_host_ram() {
                    SPARE_KEPT
                } else {
                    SPARE_MOST
                };
                let host_spare = ALIVE[4]
                    .load(Ordering::Relaxed)
                    .saturating_sub(SPARE_CARD_BYTES.load(Ordering::Relaxed));
                let other = host_spare.saturating_sub(spare.bytes);
                spare.give(chunk, size, limit.saturating_sub(other))
            } else {
                Some(chunk)
            };
            match back {
                None => {
                    ALIVE[3].fetch_add(1, Ordering::Relaxed);
                    ALIVE[4].fetch_add(size, Ordering::Relaxed);
                }
                Some(chunk) => {
                    ALIVE[1].fetch_sub(1, Ordering::Relaxed);
                    ALIVE[2].fetch_sub(size, Ordering::Relaxed);
                    freed.push(chunk);
                }
            }
        }
    }
    if !card_chunks.is_empty() {
        let mut spare = SPARE_CARD.lock().unwrap_or_else(|e| e.into_inner());
        for (chunk, size) in card_chunks {
            let back = if scratch_pool() {
                spare.give(chunk, size, SPARE_CARD_MOST)
            } else {
                Some(chunk)
            };
            match back {
                None => {
                    SPARE_CARD_BYTES.fetch_add(size, Ordering::Relaxed);
                    ALIVE[3].fetch_add(1, Ordering::Relaxed);
                    ALIVE[4].fetch_add(size, Ordering::Relaxed);
                }
                Some(chunk) => {
                    ALIVE[1].fetch_sub(1, Ordering::Relaxed);
                    ALIVE[2].fetch_sub(size, Ordering::Relaxed);
                    freed.push(chunk);
                }
            }
        }
    }
    if allocator_trim().is_some() {
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let now = now_ms();
        let last = LAST.load(Ordering::Relaxed);
        if now >= last + 10_000 && LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            for (pool, is_card) in [(&SPARE, false), (&SPARE_SHARED, false), (&SPARE_CARD, true)] {
                let trimmed = pool.lock().unwrap_or_else(|e| e.into_inner()).trim();
                for (chunk, size) in trimmed {
                    if is_card {
                        SPARE_CARD_BYTES.fetch_sub(size, Ordering::Relaxed);
                    }
                    ALIVE[3].fetch_sub(1, Ordering::Relaxed);
                    ALIVE[4].fetch_sub(size, Ordering::Relaxed);
                    ALIVE[1].fetch_sub(1, Ordering::Relaxed);
                    ALIVE[2].fetch_sub(size, Ordering::Relaxed);
                    SPARE_TRIMMED.fetch_add(size, Ordering::Relaxed);
                    freed.push(chunk);
                }
            }
        }
    }
    drop(freed);
}

fn spare_what_fits(chunks: Vec<(Chunk, u64)>) -> Vec<(Chunk, u64)> {
    let mut kept = Vec::new();
    let mut card_chunks = Vec::new();
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let limit = if keep_freed() && !crate::residency::limited_host_ram() {
            SPARE_KEPT
        } else {
            SPARE_MOST
        };
        for (chunk, size) in chunks {
            if chunk.card {
                card_chunks.push((chunk, size));
                continue;
            }
            match spare.give(chunk, size, limit) {
                None => {
                    ALIVE[3].fetch_add(1, Ordering::Relaxed);
                    ALIVE[4].fetch_add(size, Ordering::Relaxed);
                }
                Some(chunk) => kept.push((chunk, size)),
            }
        }
    }
    if !card_chunks.is_empty() {
        let mut spare = SPARE_CARD.lock().unwrap_or_else(|e| e.into_inner());
        for (chunk, size) in card_chunks {
            match spare.give(chunk, size, SPARE_CARD_MOST) {
                None => {
                    SPARE_CARD_BYTES.fetch_add(size, Ordering::Relaxed);
                    ALIVE[3].fetch_add(1, Ordering::Relaxed);
                    ALIVE[4].fetch_add(size, Ordering::Relaxed);
                }
                Some(chunk) => kept.push((chunk, size)),
            }
        }
    }
    kept
}

pub(crate) static SPARE_TRIMMED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static UPLOAD_SPARE: [Mutex<Spare<Chunk>>; 2] = [const { Mutex::new(Spare::new()) }; 2];

fn upload_pool_most() -> u64 {
    static MB: OnceLock<u64> = OnceLock::new();
    *MB.get_or_init(|| {
        crate::residency::scaled_default(
            std::env::var("LEILA_UPLOAD_POOL_MB").ok().and_then(|v| v.trim().parse().ok()),
            128,
            1024,
        )
    }) << 20
}

fn take_upload(shared: bool, class: u64) -> Option<Chunk> {
    UPLOAD_SPARE[usize::from(shared)].lock().unwrap_or_else(|e| e.into_inner()).take_if(class, |c| !c.wb)
}

fn give_uploads(pooled: Vec<(Chunk, u64, bool)>) {
    if pooled.is_empty() {
        return;
    }
    let most = upload_pool_most();
    let mut freed = Vec::new();
    for (chunk, class, shared) in pooled {
        if let Some(chunk) = UPLOAD_SPARE[usize::from(shared)].lock().unwrap_or_else(|e| e.into_inner()).give(chunk, class, most) {
            freed.push(chunk);
        }
    }
    drop(freed);
}

fn trim_spare_uploads() {
    let critical = crate::residency::critical_commit();
    let most = spare_trim_to(keeps_under_pressure(), critical);
    for spare in &UPLOAD_SPARE {
        let mut s = spare.lock().unwrap_or_else(|e| e.into_inner());
        let freed = if critical {
            s.trim_to(0)
        } else {
            s.trim_above(most)
        };
        drop(s);
        drop(freed);
    }
}

fn spare_trim_to(keeps: bool, critical: bool) -> u64 {
    if keeps {
        SPARE_MOST
    } else if critical {
        0
    } else {
        SPARE_FLOOR
    }
}

fn keeps_under_pressure() -> bool {
    crate::residency::physical_free() >= 8 << 30
}

pub(crate) fn drop_spare_chunks() {
    trim_spare_chunks();
}

fn sweep_spare_chunks() {
    let critical = crate::residency::critical_commit();
    if critical {
        trim_spare_chunks();
        return;
    }
    let mut left = spare_trim_to(keeps_under_pressure(), false);
    let mut freed: Vec<(Chunk, u64)> = Vec::new();
    for pool in [&SPARE, &SPARE_SHARED] {
        let mut spare = pool.lock().unwrap_or_else(|e| e.into_inner());
        freed.extend(spare.trim_above(left));
        left = left.saturating_sub(spare.bytes);
    }
    let card_left = if keeps_under_pressure() {
        SPARE_CARD_MOST.min(64 << 20)
    } else {
        SPARE_FLOOR
    };
    let card_freed: u64 = {
        let mut spare = SPARE_CARD.lock().unwrap_or_else(|e| e.into_inner());
        let trimmed = spare.trim_above(card_left);
        let sum = trimmed.iter().map(|(_, s)| *s).sum();
        freed.extend(trimmed);
        sum
    };
    if freed.is_empty() {
        return;
    }
    let count = freed.len() as u64;
    let bytes: u64 = freed.iter().map(|(_, s)| *s).sum();
    if card_freed > 0 {
        SPARE_CARD_BYTES.fetch_sub(card_freed, Ordering::Relaxed);
    }
    ALIVE[1].fetch_sub(count, Ordering::Relaxed);
    ALIVE[2].fetch_sub(bytes, Ordering::Relaxed);
    ALIVE[3].fetch_sub(count, Ordering::Relaxed);
    ALIVE[4].fetch_sub(bytes, Ordering::Relaxed);
    drop(freed);
}

fn optimize_heaps(now: u64) {
    use std::sync::atomic::AtomicU64;
    static LAST: AtomicU64 = AtomicU64::new(0);
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("LEILA_HEAP_OPTIMIZE").is_none_or(|v| v != "0")) {
        return;
    }
    let last = LAST.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < 10_000 {
        return;
    }
    LAST.store(now.max(1), Ordering::Relaxed);
    #[repr(C)]
    struct Info {
        version: u32,
        flags: u32,
    }
    let info = Info { version: 1, flags: 0 };
    unsafe {
        crate::memcalls::sys::HeapSetInformation(
            std::ptr::null_mut(),
            crate::memcalls::sys::HeapOptimizeResources,
            std::ptr::from_ref(&info).cast(),
            size_of::<Info>(),
        );
    }
}

pub fn trim_spare_chunks() -> u64 {
    uav_pool::trim_uav_spare_pressure();
    let ahead = reserve::let_go_chunks();
    let critical = crate::residency::critical_commit();
    let mut left = spare_trim_to(keeps_under_pressure(), critical);
    let mut freed: Vec<(Chunk, u64)> = Vec::new();
    for pool in [&SPARE, &SPARE_SHARED] {
        let mut spare = pool.lock().unwrap_or_else(|e| e.into_inner());
        if left == 0 {
            spare.bytes = 0;
            spare.low = 0;
            freed.append(&mut spare.kept);
        } else {
            while spare.bytes > left && !spare.kept.is_empty() {
                let (chunk, size) = spare.kept.remove(0);
                spare.bytes -= size;
                freed.push((chunk, size));
            }
            spare.low = spare.low.min(spare.bytes);
            left = left.saturating_sub(spare.bytes);
        }
    }
    let card_left = if critical { 0 } else { SPARE_CARD_MOST.min(64 << 20) };
    let mut card_freed = 0u64;
    {
        let mut spare = SPARE_CARD.lock().unwrap_or_else(|e| e.into_inner());
        if card_left == 0 {
            card_freed = spare.bytes;
            spare.bytes = 0;
            spare.low = 0;
            freed.append(&mut spare.kept);
        } else {
            while spare.bytes > card_left && !spare.kept.is_empty() {
                let (chunk, size) = spare.kept.remove(0);
                spare.bytes -= size;
                card_freed += size;
                freed.push((chunk, size));
            }
            spare.low = spare.low.min(spare.bytes);
        }
    }
    if freed.is_empty() {
        return ahead;
    }
    let count = freed.len() as u64;
    let bytes: u64 = freed.iter().map(|(_, s)| *s).sum();
    if card_freed > 0 {
        SPARE_CARD_BYTES.fetch_sub(card_freed, Ordering::Relaxed);
    }
    ALIVE[1].fetch_sub(count, Ordering::Relaxed);
    ALIVE[2].fetch_sub(bytes, Ordering::Relaxed);
    ALIVE[3].fetch_sub(count, Ordering::Relaxed);
    ALIVE[4].fetch_sub(bytes, Ordering::Relaxed);
    drop(freed);
    bytes + ahead
}

fn free_all_spares() -> u64 {
    let mut chunks: Vec<(Chunk, u64)> = Vec::new();
    let mut card_freed = 0u64;
    for (pool, is_card) in [(&SPARE, false), (&SPARE_CARD, true)] {
        let mut spare = pool.lock().unwrap_or_else(|e| e.into_inner());
        if is_card {
            card_freed += spare.bytes;
        }
        spare.bytes = 0;
        spare.low = 0;
        chunks.extend(std::mem::take(&mut spare.kept));
    }
    let count = chunks.len() as u64;
    let mut bytes: u64 = chunks.iter().map(|(_, s)| *s).sum();
    if card_freed > 0 {
        SPARE_CARD_BYTES.fetch_sub(card_freed, Ordering::Relaxed);
    }
    ALIVE[1].fetch_sub(count, Ordering::Relaxed);
    ALIVE[2].fetch_sub(bytes, Ordering::Relaxed);
    ALIVE[3].fetch_sub(count, Ordering::Relaxed);
    ALIVE[4].fetch_sub(bytes, Ordering::Relaxed);
    bytes += reserve::let_go_chunks();
    let mut uploads = Vec::new();
    for spare in &UPLOAD_SPARE {
        let mut spare = spare.lock().unwrap_or_else(|e| e.into_inner());
        bytes += spare.bytes;
        spare.bytes = 0;
        spare.low = 0;
        uploads.extend(std::mem::take(&mut spare.kept));
    }
    drop(chunks);
    drop(uploads);
    bytes
}

fn make_or_free_and_retry<T>(
    make: impl Fn() -> windows::core::Result<T>,
    free: impl FnOnce() -> u64,
) -> (windows::core::Result<T>, u64) {
    match make() {
        Err(e) if e.code() == windows::Win32::Foundation::E_OUTOFMEMORY => match free() {
            0 => (Err(e), 0),
            freed => (make(), freed),
        },
        made => (made, 0),
    }
}

static UPLOAD_RETRIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static PRELUDE_RETRIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const SNAPSHOT_PIECE: usize = 4 << 20;
static SNAPSHOT_PIECEWISE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct CardShared {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    batch_root: ID3D12RootSignature,
    batch_pso: ID3D12PipelineState,
    jobs: (ID3D12Resource, usize, u64),
    differs: (ID3D12Resource, usize, u64),
    slots: (ID3D12Resource, usize, u64),
    capture: Option<(ID3D12Resource, usize, u64)>,
}

unsafe impl Send for CardShared {}
unsafe impl Sync for CardShared {}

static CARD_SHARED: OnceLock<CardShared> = OnceLock::new();

struct CardWork {
    sync: Vec<Prelude>,
    check: Vec<Prelude>,
    fetch: Prelude,
    jobs_taken: u32,
    fetched: Option<(ID3D12Resource, usize, u64)>,
    fetched_large_at: u64,
    taken: u32,
    out: u32,
    ring: CaptureRing,
    counter: u32,
}

fn land_capture() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LAND_CAPTURE").is_some_and(|v| v == "1") && relay())
}

fn land_capture_bytes() -> u64 {
    static MB: OnceLock<u64> = OnceLock::new();
    *MB.get_or_init(|| std::env::var("LEILA_LAND_CAPTURE_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(128).clamp(4, 2048))
        << 20
}

impl CardShared {
    unsafe fn bind_capture(&self, list: &ID3D12GraphicsCommandList) {
        unsafe {
            let slots = self.slots.0.GetGPUVirtualAddress();
            list.SetComputeRootUnorderedAccessView(4, slots);
            list.SetComputeRootUnorderedAccessView(5, self.capture.as_ref().map_or(slots, |c| c.0.GetGPUVirtualAddress()));
        }
    }
}

static CAPTURE_STATS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

const CAPTURE_SLOT: u64 = 65600;

const CAPTURE_COUNTERS: u32 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Capture {
    counter: u32,
    base: u32,
    limit: u32,
}

impl Capture {
    fn constants(self) -> [u32; 3] {
        [self.counter, self.base, self.limit]
    }
}

#[derive(Default)]
struct CaptureRing {
    held: std::collections::VecDeque<(u32, u32)>,
    head: u32,
}

impl CaptureRing {
    fn take(&mut self, want: u32, slots: u32) -> Option<(u32, u32)> {
        if want == 0 {
            return None;
        }
        let Some(&(tail, _)) = self.held.front() else {
            self.head = 0;
            let n = want.min(slots);
            self.held.push_back((0, n));
            self.head = n;
            return (n > 0).then_some((0, n));
        };
        let (at, room) = if self.head > tail {
            let end = slots - self.head;
            if end >= want || end >= tail { (self.head, end) } else { (0, tail) }
        } else {
            (self.head, tail - self.head)
        };
        let n = want.min(room);
        if n == 0 {
            return None;
        }
        self.held.push_back((at, n));
        self.head = at + n;
        Some((at, n))
    }

    fn give_back(&mut self, run: (u32, u32)) {
        if let Some(i) = self.held.iter().position(|&r| r == run) {
            self.held.remove(i);
        }
    }
}

unsafe impl Send for CardWork {}

static CARD_WORK: Mutex<Option<CardWork>> = Mutex::new(None);

fn take_card_jobs(n: u32, cap: u32, counted: &mut bool) -> Option<u32> {
    let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
    let work = work.as_mut()?;
    if n > cap.saturating_sub(work.jobs_taken) {
        return None;
    }
    if !*counted {
        work.out += 1;
        *counted = true;
    }
    let first = work.jobs_taken;
    work.jobs_taken += n;
    Some(first)
}

pub(crate) const CARD_COMPARE: &str = r#"
#define RS "RootConstants(num32BitConstants=9, b0), SRV(t0), UAV(u0), UAV(u1), UAV(u2), UAV(u3)"
#define SLOT 65600u
cbuffer Span : register(b0) {
    uint first;
    uint skew;
    uint size;
    uint pieces;
    uint out_at;
    uint compare;
    uint cap_counter;
    uint cap_base;
    uint cap_limit;
};
ByteAddressBuffer now : register(t0);
RWByteAddressBuffer hashes : register(u0);
RWByteAddressBuffer differs : register(u1);
RWByteAddressBuffer slots : register(u2);
RWByteAddressBuffer capture : register(u3);
groupshared uint4 parts[64];
groupshared uint taken;
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_GroupID, uint thread : SV_GroupIndex) {
    uint piece = first + id.x;
    uint lo = piece * 65536u;
    lo = lo > skew ? lo - skew : 0u;
    uint hi = min((piece + 1u) * 65536u - skew, size);
    lo = lo & ~15u;
    hi = (hi + 15u) & ~15u;
    uint4 h = uint4(0x9E3779B9u, 0x85EBCA6Bu, 0xC2B2AE35u, 0x27D4EB2Fu) + thread;
    uint at = lo + thread * 16u;
    [loop]
    for (; at + 7168u < hi; at += 8192u) {
        uint4 v0 = now.Load4(at + 0u);
        uint4 v1 = now.Load4(at + 1024u);
        uint4 v2 = now.Load4(at + 2048u);
        uint4 v3 = now.Load4(at + 3072u);
        uint4 v4 = now.Load4(at + 4096u);
        uint4 v5 = now.Load4(at + 5120u);
        uint4 v6 = now.Load4(at + 6144u);
        uint4 v7 = now.Load4(at + 7168u);
        h = (h ^ v0) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v1) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v2) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v3) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v4) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v5) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v6) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v7) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    [loop]
    for (; at < hi; at += 1024u) {
        h = (h ^ now.Load4(at)) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    parts[thread] = h;
    GroupMemoryBarrierWithGroupSync();
    if (thread == 0u) {
        h = parts[0];
        [loop]
        for (uint i = 1u; i < 64u; ++i) {
            h = (h ^ parts[i]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
            h = h.yzwx ^ (h >> 15);
        }
        uint slot = 0u;
        if (compare != 0u) {
            uint folded = h.x ^ (h.y * 3u) ^ (h.z * 5u) ^ (h.w * 7u);
            bool differ = any(h != hashes.Load4(piece * 16u));
            differs.Store(out_at + id.x * 4u, (folded << 1u) | (differ ? 1u : 0u));
            if ((compare & 2u) != 0u) hashes.Store4(piece * 16u, h);
            if ((compare & 4u) != 0u) {
                if (differ) {
                    uint n;
                    slots.InterlockedAdd(cap_counter, 1u, n);
                    if (n < cap_limit) slot = cap_base + n + 1u;
                }
                slots.Store(out_at + id.x * 4u, slot);
            }
        } else {
            hashes.Store4(piece * 16u, h);
        }
        taken = slot;
    }
    if ((compare & 4u) == 0u) return;
    GroupMemoryBarrierWithGroupSync();
    uint slot = taken;
    if (slot == 0u) return;
    uint to = (slot - 1u) * SLOT;
    [loop]
    for (uint a = lo + thread * 16u; a < hi; a += 1024u) {
        capture.Store4(to + (a - lo), now.Load4(a));
    }
}
"#;

#[cfg(test)]
pub(crate) fn piece_hash(bytes: &[u8]) -> u32 {
    torn::hash(bytes)
}

unsafe fn card_pass(list: &ID3D12GraphicsCommandList, span: &crate::shadow::CardSpan, size: u32, at: u32, mode: u32, capture: [u32; 3]) {
    const MOST: u32 = D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
    let mut done = 0;
    while done < span.pieces {
        let n = (span.pieces - done).min(MOST);
        let [counter, base, limit] = capture;
        let constants = [span.first + done, span.skew, size, n, (at + done) * 4, mode, counter, base, limit];
        unsafe {
            list.SetComputeRoot32BitConstants(0, 9, constants.as_ptr().cast(), 0);
            list.Dispatch(n, 1, 1);
        }
        done += n;
    }
}

pub(crate) const CARD_COMPARE_BATCH: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1)"
cbuffer Batch : register(b0) {
    uint skew;
    uint size;
    uint job_base;
    uint compare;
};
ByteAddressBuffer now : register(t0);
ByteAddressBuffer jobs : register(t1);
RWByteAddressBuffer hashes : register(u0);
RWByteAddressBuffer differs : register(u1);
groupshared uint4 parts[64];
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_GroupID, uint thread : SV_GroupIndex) {
    uint2 job = jobs.Load2(job_base + id.x * 8u);
    uint piece = job.x;
    uint out_at = job.y;
    uint lo = piece * 65536u;
    lo = lo > skew ? lo - skew : 0u;
    uint hi = min((piece + 1u) * 65536u - skew, size);
    lo = lo & ~15u;
    hi = (hi + 15u) & ~15u;
    uint4 h = uint4(0x9E3779B9u, 0x85EBCA6Bu, 0xC2B2AE35u, 0x27D4EB2Fu) + thread;
    uint at = lo + thread * 16u;
    [loop]
    for (; at + 7168u < hi; at += 8192u) {
        uint4 v0 = now.Load4(at + 0u);
        uint4 v1 = now.Load4(at + 1024u);
        uint4 v2 = now.Load4(at + 2048u);
        uint4 v3 = now.Load4(at + 3072u);
        uint4 v4 = now.Load4(at + 4096u);
        uint4 v5 = now.Load4(at + 5120u);
        uint4 v6 = now.Load4(at + 6144u);
        uint4 v7 = now.Load4(at + 7168u);
        h = (h ^ v0) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v1) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v2) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v3) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v4) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v5) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v6) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v7) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    [loop]
    for (; at < hi; at += 1024u) {
        h = (h ^ now.Load4(at)) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    parts[thread] = h;
    GroupMemoryBarrierWithGroupSync();
    if (thread != 0u) return;
    h = parts[0];
    [loop]
    for (uint i = 1u; i < 64u; ++i) {
        h = (h ^ parts[i]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    if (compare != 0u) {
        uint folded = h.x ^ (h.y * 3u) ^ (h.z * 5u) ^ (h.w * 7u);
        differs.Store(out_at, (folded << 1u) | (any(h != hashes.Load4(piece * 16u)) ? 1u : 0u));
        if (compare == 2u) hashes.Store4(piece * 16u, h);
    } else {
        hashes.Store4(piece * 16u, h);
    }
}
"#;

fn card_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_CARD_BATCH").is_none_or(|v| v != "0"))
}

unsafe fn card_batch_pass(
    list: &ID3D12GraphicsCommandList,
    skew: u32,
    size: u32,
    first_job: u32,
    count: u32,
    mode: u32,
) -> u64 {
    const MOST: u32 = D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
    let mut done = 0u32;
    let mut dispatches = 0u64;
    while done < count {
        let n = (count - done).min(MOST);
        let constants = [skew, size, (first_job + done) * 8, mode];
        unsafe {
            list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
            list.Dispatch(n, 1, 1);
        }
        done += n;
        dispatches += 1;
    }
    dispatches
}

fn rehash_runs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_CARD_REHASH_RUNS").is_some_and(|v| v == "1"))
}

static CARD_PASSES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn wide_merge() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WIDE_MERGE").is_some_and(|v| v == "1"))
}

struct CardRange {
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    declared: (usize, usize),
    span: crate::shadow::CardSpan,
    at: u32,
    compared: bool,
    picked: bool,
    lazy: bool,
}

impl CardPlan {
    fn lazy_found(&self, differs: &[u32]) {
        for r in self.ranges.iter().filter(|r| r.lazy && r.compared) {
            lazy::found(&r.shadow, &r.span, |p| differs.get((r.at + p) as usize).is_some_and(|&d| torn::flagged(d)));
        }
    }

    fn picked_found(&self, differs: &[u32]) {
        for r in self.ranges.iter().filter(|r| r.picked) {
            let changed = (0..r.span.pieces).find(|p| differs.get((r.at + p) as usize).is_some_and(|&d| torn::flagged(d)));
            if let Some(p) = changed {
                crate::picked::found(&r.shadow, r.shadow.card_piece(&r.span, p).0);
            }
        }
    }

    fn check_gpu_ro(&self, differs: &[u32]) {
        if !crate::shadow::gpu_ro_check() {
            return;
        }
        static WARNED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        for r in self.ranges.iter().filter(|r| !r.picked && r.compared) {
            let (base, shadow_len) = r.shadow.span();
            for p in 0..r.span.pieces {
                if !differs.get((r.at + p) as usize).is_some_and(|&d| torn::flagged(d)) {
                    continue;
                }
                let (lo, hi) = r.shadow.card_piece(&r.span, p);
                let at = base + lo as u64;
                let len = (hi - lo) as u64;
                if crate::shadow::overlaps_gpu_readonly(at, len) {
                    let n = WARNED.fetch_add(1, Ordering::Relaxed) + 1;
                    if n <= 16 || n.is_power_of_two() {
                        tracing::warn!(
                            hit = n,
                            piece = format_args!("{at:#x}..{:#x}", at + len),
                            declared = format_args!("{:#x}..{:#x}", r.declared.0, r.declared.1),
                            shadow = format_args!("{base:#x}+{shadow_len:#x}"),
                            "LEILA_GPU_RO_CHECK: GPU compare saw changed bytes inside a GPU-read-only region"
                        );
                    }
                }
            }
        }
    }
}

struct CardPlan {
    ranges: Vec<CardRange>,
    check: Option<ID3D12CommandList>,
    _synced: Vec<std::sync::Arc<crate::shadow::Shadow>>,
    lists: Vec<(bool, Prelude)>,
    sent_as: u64,
    looks: Option<upcheck::Looks>,
    sends: Option<send::Memory>,
    _fallback_uploads: Vec<ID3D12Resource>,
    upload_slot: Option<upq::Slot>,
    capture: Option<(Capture, (u32, u32))>,
}

enum Step {
    Copy(usize, usize, usize),
    Fill(usize, usize, usize, Option<card_steps::FillTo>),
    Refresh(std::sync::Arc<crate::shadow::Shadow>, usize, usize),
    Run(Box<dyn Fn() + Send>),
    Host(Box<dyn Fn() + Send>, (usize, usize)),
    GpuWrite(std::sync::Arc<crate::shadow::Shadow>, usize, usize),
    GpuOwned(std::sync::Arc<crate::shadow::Shadow>, usize, usize),
    Texture(std::sync::Arc<crate::texture::Staging>),
    Plane((usize, usize), Box<dyn Fn() + Send>),
    Placed(place::Placed),
}

#[derive(Default)]
struct Deferred {
    framegen_camera: crate::streamline::fsr::camera::Recording,
    copies: Vec<Step>,
    uploads: Vec<ID3D12Resource>,
    pooled: Vec<(Chunk, u64, bool)>,
    plane_uploads: Vec<(Chunk, u64)>,
    prelude_uploads: Vec<crate::texture::PreludeUpload>,
    hoisted_uploads: Vec<crate::texture::PreludeUpload>,
    detiles: Vec<std::sync::Arc<crate::texture::Staging>>,
    upload_bytes: u64,
    kept: Vec<windows::core::IUnknown>,
    fg_snapshots: Vec<std::sync::Arc<crate::streamline::FgSnapshot>>,
    bound: std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>,
    refreshed: std::collections::HashSet<(usize, usize, usize), std::hash::BuildHasherDefault<AddressHash>>,
    refreshed_spans: std::collections::HashMap<usize, Vec<(usize, usize)>, std::hash::BuildHasherDefault<AddressHash>>,
    gpu_written: std::collections::HashSet<(usize, usize, usize), std::hash::BuildHasherDefault<AddressHash>>,
    batch_writes: Option<crate::indirect::batch::WriteLog>,
    filled: std::collections::HashMap<(usize, usize), u64, std::hash::BuildHasherDefault<AddressHash>>,
    constants: std::collections::HashMap<(usize, usize), (ID3D12Resource, u64, usize, bool), std::hash::BuildHasherDefault<AddressHash>>,
    textures: std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>,
    writes: Vec<(usize, crate::queue::Written, usize)>,
    backs: Vec<(crate::texback::ReadBack, usize, crate::resource::ReadbackRows)>,
    back_wanted: Vec<crate::texback::Target>,
    texture_backs: Vec<crate::texback::Back>,
    budget_zeroed: bool,
    indirect_readable: usize,
    placed_written: Vec<(usize, usize, std::sync::Arc<crate::shadow::Shadow>)>,
    placed_cbv: Option<(ID3D12Resource, u64, u64)>,
    placed_uavs: Vec<(ID3D12Resource, u64)>,
    placed_done: Vec<(ID3D12Resource, u64)>,
    card_ring: Option<ID3D12Resource>,
    card_used: u64,
    card_copies: Vec<card_copy::CardCopy>,
    card_seen: std::collections::HashMap<(u64, u64), u64>,
    card_written: crate::indirect::batch::WriteLog,
    card_written_any: bool,
    card_copied: Vec<std::sync::Arc<crate::shadow::Shadow>>,
    between_uavs: Vec<(ID3D12Resource, u64)>,
    retired_uavs: Vec<(ID3D12Resource, u64)>,
    held: Vec<Box<dyn Send>>,
}

impl Deferred {
    fn hold_upload(&mut self, buffer: ID3D12Resource, size: u64) {
        ALIVE[6].fetch_add(1, Ordering::Relaxed);
        ALIVE[7].fetch_add(size, Ordering::Relaxed);
        self.upload_bytes += size;
        self.uploads.push(buffer);
    }

    fn title_written(&mut self) {
        self.refreshed.clear();
        self.refreshed_spans.clear();
        self.gpu_written.clear();
        self.filled.clear();
        self.constants.clear();
    }
    fn clear(&mut self) {
        give_chunks(std::mem::take(&mut self.plane_uploads));
        give_uploads(std::mem::take(&mut self.pooled));
        let mut uavs = std::mem::take(&mut self.retired_uavs);
        uavs.append(&mut self.between_uavs);
        uav_pool::retire_uavs(uavs);
        ALIVE[6].fetch_sub(self.uploads.len() as u64, Ordering::Relaxed);
        ALIVE[7].fetch_sub(self.upload_bytes, Ordering::Relaxed);
        self.copies.trim();
        self.uploads.trim();
        self.prelude_uploads.clear();
        self.hoisted_uploads.clear();
        self.upload_bytes = 0;
        self.kept.trim();
        self.bound.trim();
        self.refreshed.trim();
        self.refreshed_spans.trim();
        self.gpu_written.trim();
        self.filled.trim();
        self.constants.trim();
        self.batch_writes = None;
        self.textures.trim();
        self.writes.trim();
        self.backs.trim();
        self.back_wanted.clear();
        self.texture_backs.clear();
        self.budget_zeroed = false;
        self.indirect_readable = 0;
        self.framegen_camera = Default::default();
        self.fg_snapshots.clear();
        self.detiles.clear();
        self.placed_written.trim();
        self.placed_cbv = None;
        self.card_used = 0;
        self.card_copies.clear();
        self.card_seen.clear();
        self.card_written = Default::default();
        self.card_written_any = false;
        self.card_copied.clear();
        self.held.clear();
        self.placed_uavs.clear();
        place::placed_back(std::mem::take(&mut self.placed_done));
    }
}

pub(crate) trait Trim {
    fn trim(&mut self);
}

const TRIM_FLOOR: usize = 64;

const PIPELINE_NAMES_KEPT: usize = 24;

fn trimmed_room(len: usize, room: usize) -> Option<usize> {
    let keep = len.max(TRIM_FLOOR);
    (room > 4 * keep).then_some(2 * keep)
}

impl<T> Trim for Vec<T> {
    fn trim(&mut self) {
        let room = trimmed_room(self.len(), self.capacity());
        self.clear();
        if let Some(room) = room {
            self.shrink_to(room);
        }
    }
}

impl<T: Eq + std::hash::Hash, S: std::hash::BuildHasher> Trim for std::collections::HashSet<T, S> {
    fn trim(&mut self) {
        let room = trimmed_room(self.len(), self.capacity());
        self.clear();
        if let Some(room) = room {
            self.shrink_to(room);
        }
    }
}

impl<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher> Trim for std::collections::HashMap<K, V, S> {
    fn trim(&mut self) {
        let room = trimmed_room(self.len(), self.capacity());
        self.clear();
        if let Some(room) = room {
            self.shrink_to(room);
        }
    }
}

impl Drop for Deferred {
    fn drop(&mut self) {
        give_chunks(std::mem::take(&mut self.plane_uploads));
        give_uploads(std::mem::take(&mut self.pooled));
        let mut uavs = std::mem::take(&mut self.retired_uavs);
        uavs.append(&mut self.between_uavs);
        uav_pool::retire_uavs(uavs);
        self.placed_cbv = None;
        self.placed_uavs.clear();
        place::placed_back(std::mem::take(&mut self.placed_done));
        ALIVE[6].fetch_sub(self.uploads.len() as u64, Ordering::Relaxed);
        ALIVE[7].fetch_sub(self.upload_bytes, Ordering::Relaxed);
    }
}

pub(crate) fn late() -> bool {
    late_stage() > 0
}

fn late_stage() -> u8 {
    static STAGE: OnceLock<u8> = OnceLock::new();
    *STAGE.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if timing() {
            return 0;
        }
        match std::env::var("LEILA_LATE_WAIT").as_deref() {
            Ok("1") => 1,
            Ok("2") => 2,
            Ok("3") => 3,
            Err(_) if crate::shadow::relay() => 3,
            _ => 0,
        }
    })
}

fn late_exact() -> bool {
    late_stage() > 1
}

pub(crate) fn late_free_present() -> bool {
    late_stage() > 2
}

fn sweep_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SWEEP_AHEAD").is_some_and(|v| v == "1"))
}

fn sweep_at_rest() -> bool {
    crate::asked_for!("LEILA_SWEEP_AT_REST")
}

pub(crate) fn relay() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| late_stage() > 0 && crate::shadow::relay())
}

fn relay_exact() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| relay() && std::env::var_os("LEILA_RELAY").is_none_or(|v| v == "2"))
}

fn relay_copy() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_RELAY_COPY").is_some_and(|v| v == "1"))
}

static RELAY_MOVED: std::sync::Condvar = std::sync::Condvar::new();

static LINE_LANDED: std::sync::Condvar = std::sync::Condvar::new();

static QUEUE_ORDER: Mutex<u64> = Mutex::new(0);

static RELAY_STATS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

static RELAY_IDLE_WAITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn landable(line: &[Option<u64>], completed: u64) -> usize {
    if completed == u64::MAX {
        return 0;
    }
    line.iter().position(|f| f.is_some_and(|f| f > completed)).unwrap_or(line.len())
}

#[cfg(test)]
fn flagged_pieces(flags: &[(usize, u32, bool)]) -> Vec<(usize, u32)> {
    let mut pieces: Vec<(usize, u32)> = flags.iter().filter(|f| f.2).map(|f| (f.0, f.1)).collect();
    pieces.sort_unstable();
    pieces.dedup();
    pieces
}

struct FlaggedSpan {
    copy: usize,
    id: u64,
    first: u32,
    pieces: u32,
    at: u32,
    compared: bool,
}

fn collect_flagged_range(
    out: &mut Vec<(usize, u32)>,
    span: FlaggedSpan,
    differs: &[u32],
    suspects: Option<&torn::Suspects>,
) {
    if !span.compared {
        out.extend((0..span.pieces).map(|p| (span.copy, span.first + p)));
        return;
    }
    let start = span.at as usize;
    let count = span.pieces as usize;
    if start + count <= differs.len() {
        let slice = &differs[start..start + count];
        match suspects.filter(|s| !s.is_empty()) {
            None => {
                for (p, &d) in slice.iter().enumerate() {
                    if torn::flagged(d) {
                        out.push((span.copy, span.first + p as u32));
                    }
                }
            }
            Some(s) => {
                for (p, &d) in slice.iter().enumerate() {
                    if s.wanted((span.id, span.first + p as u32), torn::flagged(d)) {
                        out.push((span.copy, span.first + p as u32));
                    }
                }
            }
        }
        return;
    }
    for p in 0..span.pieces {
        let flagged = differs.get((span.at + p) as usize).is_none_or(|&d| torn::flagged(d));
        let wanted = suspects.map_or(flagged, |s| s.wanted((span.id, span.first + p), flagged));
        if wanted {
            out.push((span.copy, span.first + p));
        }
    }
}

fn flagged_in_range(fetched: &[(usize, u32)], copy: usize, first: u32, pieces: u32) -> &[(usize, u32)] {
    if fetched.is_empty() || pieces == 0 {
        return &[];
    }
    let end = first.saturating_add(pieces);
    let lo = fetched.partition_point(|&(c, p)| c < copy || (c == copy && p < first));
    let mut hi = lo;
    while hi < fetched.len() && fetched[hi].0 == copy && fetched[hi].1 < end {
        hi += 1;
    }
    &fetched[lo..hi]
}

#[cfg(test)]
mod relay_tests {
    use super::{CaptureRing, flagged_pieces, landable};

    #[test]
    fn flights_land_in_the_order_they_were_sent() {
        let line = [Some(5), None, None, Some(6), None];
        assert_eq!(landable(&line, 4), 0);
        assert_eq!(landable(&line, 5), 3);
        assert_eq!(landable(&line, 6), 5);
        assert_eq!(landable(&line, u64::MAX), 0);
        assert_eq!(landable(&[None, None], u64::MAX), 0);
        assert_eq!(landable(&[None, None], 0), 2);
        assert_eq!(landable(&[None, Some(9), None], 8), 1);
        assert_eq!(landable(&[], 3), 0);
        assert_eq!(landable(&line[3..], 5), 0);
        assert_eq!(landable(&line[3..], 6), 2);
    }

    #[test]
    fn capture_slots_are_never_taken_twice() {
        let mut ring = CaptureRing::default();
        assert_eq!(ring.take(0, 10), None);
        assert_eq!(ring.take(4, 10), Some((0, 4)));
        assert_eq!(ring.take(4, 10), Some((4, 4)));
        assert_eq!(ring.take(4, 10), Some((8, 2)));
        assert_eq!(ring.take(1, 10), None);
        ring.give_back((0, 4));
        assert_eq!(ring.take(5, 10), Some((0, 4)));
        assert_eq!(ring.take(1, 10), None);
        ring.give_back((4, 4));
        ring.give_back((8, 2));
        assert_eq!(ring.take(3, 10), Some((4, 3)));
        ring.give_back((0, 4));
        assert_eq!(ring.take(3, 10), Some((7, 3)));
        assert_eq!(ring.take(9, 10), Some((0, 4)));
        ring.give_back((4, 3));
        ring.give_back((7, 3));
        ring.give_back((0, 4));
        assert_eq!(ring.take(20, 10), Some((0, 10)));
        let mut ring = CaptureRing::default();
        let mut held: std::collections::VecDeque<(u32, u32)> = Default::default();
        let mut seed = 0x2545_f491_u32;
        for _ in 0..10_000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            if seed.is_multiple_of(3) && !held.is_empty() {
                ring.give_back(held.pop_front().unwrap());
                continue;
            }
            if let Some((at, n)) = ring.take(1 + seed % 40, 100) {
                assert!(at + n <= 100);
                for &(a, m) in &held {
                    assert!(at + n <= a || a + m <= at, "{at}+{n} over {a}+{m}");
                }
                held.push_back((at, n));
            }
        }
    }

    #[test]
    fn a_piece_flagged_under_one_range_is_fetched_under_all() {
        let (a, b) = (0x1000usize, 0x2000usize);
        let flags = [(a, 3, true), (a, 4, false), (a, 3, false), (b, 3, false), (b, 9, true)];
        let fetch = flagged_pieces(&flags);
        assert!(fetch.contains(&(a, 3)));
        assert!(!fetch.contains(&(a, 4)));
        assert!(!fetch.contains(&(b, 3)));
        assert!(fetch.contains(&(b, 9)));
        assert_eq!(fetch.len(), 2);
    }

    #[test]
    fn collect_flagged_range_and_slice_lookup_match_flagged_pieces() {
        let (a, b) = (0x1000usize, 0x2000usize);
        let differs = [0u32, 1, 0, 3, 2, 1, 0];
        let mut collected = Vec::new();
        super::collect_flagged_range(
            &mut collected,
            super::FlaggedSpan { copy: a, id: 1, first: 10, pieces: 4, at: 0, compared: true },
            &differs,
            None,
        );
        super::collect_flagged_range(
            &mut collected,
            super::FlaggedSpan { copy: a, id: 1, first: 11, pieces: 3, at: 4, compared: true },
            &differs,
            None,
        );
        super::collect_flagged_range(
            &mut collected,
            super::FlaggedSpan { copy: b, id: 2, first: 0, pieces: 2, at: 99, compared: false },
            &differs,
            None,
        );
        collected.sort_unstable();
        collected.dedup();
        assert_eq!(collected, vec![(a, 11), (a, 12), (a, 13), (b, 0), (b, 1)]);
        assert_eq!(super::flagged_in_range(&collected, a, 10, 3), &[(a, 11), (a, 12)]);
        assert_eq!(super::flagged_in_range(&collected, a, 14, 5), &[]);
        assert_eq!(super::flagged_in_range(&collected, b, 0, 2), &[(b, 0), (b, 1)]);
    }
}

fn late_most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("LEILA_LATE_WAIT_LISTS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(256).max(1)
    })
}

fn late_writes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LATE_WAIT_WRITES").is_none_or(|v| v != "0"))
}

type Declared = (std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>);

struct Sent {
    number: u64,
    card: Option<CardPlan>,
    back: Vec<Declared>,
    own: Option<card_steps::Taken>,
    texture_back_ranges: Vec<(usize, usize)>,
    writes: Vec<(usize, crate::queue::Written, usize)>,
    handoff: Option<Box<Handoff>>,
}

pub(crate) fn off_line() -> bool {
    crate::asked_for!("LEILA_OFF_LINE") && split_send()
}

fn split_send() -> bool {
    (crate::asked_for!("LEILA_SUBMIT_SPLIT") || split2::on()) && can_publish()
}

fn can_publish() -> bool {
    relay_exact() && relay_copy() && send::own() && host_made().is_some_and(|host| host.relay_copying().is_some())
}

enum CardDeclared<'a> {
    Borrowed(&'a [Declared]),
    Owned(Vec<Declared>),
}

impl CardDeclared<'_> {
    fn len(&self) -> usize {
        match self { Self::Borrowed(slice) => slice.len(), Self::Owned(vec) => vec.len() }
    }

    fn is_empty(&self) -> bool {
        match self {
            Self::Borrowed(slice) => !slice.iter().any(|(shadow, _)| shadow.carded()),
            Self::Owned(vec) => vec.is_empty(),
        }
    }

    fn iter(&self) -> impl Iterator<Item = &Declared> {
        let (slice, filter_carded) = match self {
            Self::Borrowed(slice) => (*slice, true),
            Self::Owned(vec) => (vec.as_slice(), false),
        };
        slice.iter().filter(move |(shadow, _)| !filter_carded || shadow.carded())
    }

    fn contains_shadow(&self, target: &std::sync::Arc<crate::shadow::Shadow>) -> bool {
        self.iter().any(|(s, _)| std::sync::Arc::ptr_eq(s, target))
    }
}

type IdentityIndex = std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>;

fn large_identity_index(declared: usize, looked: usize, keys: impl Iterator<Item = usize>) -> Option<IdentityIndex> {
    (declared > 32 && looked > 8).then(|| keys.collect())
}

enum CardLooked<'a> {
    Borrowed(&'a [crate::picked::Range]),
    Owned(Vec<crate::picked::Range>),
}

impl CardLooked<'_> {
    fn is_empty(&self, declared: &CardDeclared<'_>) -> bool {
        match self {
            Self::Borrowed(_) => self.iter(declared).next().is_none(),
            Self::Owned(vec) => vec.is_empty(),
        }
    }

    fn iter<'b>(&'b self, declared: &'b CardDeclared<'_>) -> impl Iterator<Item = &'b crate::picked::Range> + 'b {
        let (slice, filter_declared) = match self {
            Self::Borrowed(slice) => (*slice, true),
            Self::Owned(vec) => (vec.as_slice(), false),
        };
        let index = if filter_declared {
            large_identity_index(declared.len(), slice.len(), declared.iter().map(|(s, _)| std::sync::Arc::as_ptr(s) as usize))
        } else { None };
        slice.iter().filter(move |l| !filter_declared || !index.as_ref().map_or_else(
            || declared.contains_shadow(&l.0),
            |index| index.contains(&(std::sync::Arc::as_ptr(&l.0) as usize)),
        ))
    }
}

struct CardTake<'a> {
    declared: CardDeclared<'a>,
    looked: CardLooked<'a>,
    sent_as: u64,
    dirty: Vec<(std::sync::Arc<crate::shadow::Shadow>, std::sync::Arc<Vec<(usize, usize)>>)>,
    whole: Vec<std::sync::Arc<crate::shadow::Shadow>>,
    own: Option<send::Own>,
    pages: Vec<(std::sync::Arc<crate::shadow::Shadow>, crate::pagebuf::Plan)>,
    befores: Option<Vec<usize>>,
    sealed: Option<Vec<u8>>,
    sides: Option<Vec<(usize, usize, Vec<u8>)>>,
}

fn normalized_ranges<'a>(
    ranges: &'a [(usize, usize)],
    scratch: &'a mut Vec<(usize, usize)>,
) -> &'a [(usize, usize)] {
    if ranges.windows(2).all(|w| w[0] <= w[1] && w[0].1 < w[1].0) {
        return ranges;
    }
    scratch.clear();
    scratch.extend_from_slice(ranges);
    scratch.sort_unstable();
    let mut write = 0usize;
    for read in 0..scratch.len() {
        let (from, to) = scratch[read];
        if write > 0 && from <= scratch[write - 1].1 {
            scratch[write - 1].1 = scratch[write - 1].1.max(to);
        } else {
            scratch[write] = (from, to);
            write += 1;
        }
    }
    scratch.truncate(write);
    scratch.as_slice()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CardBatchKey {
    buf_gpu: u64,
    before_gpu: u64,
    skew: u32,
    size: u32,
    mode: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CardBatchGroup {
    key: CardBatchKey,
    pieces: u64,
    count: usize,
    head: u32,
    tail: u32,
}

#[derive(Clone, Copy, Debug)]
struct CardBatchNode {
    idx: usize,
    next: u32,
}

const CARD_BATCH_NO_NEXT: u32 = u32::MAX;
const CARD_BATCH_LINEAR_LIMIT: usize = 8;
const CARD_RECORD_SCRATCH_CAP: usize = 4096;

#[derive(Default)]
struct CardBatcher {
    groups: Vec<CardBatchGroup>,
    nodes: Vec<CardBatchNode>,
    index: std::collections::HashMap<CardBatchKey, usize, std::hash::BuildHasherDefault<AddressHash>>,
}

impl CardBatcher {
    fn clear(&mut self) {
        self.groups.clear();
        self.nodes.clear();
        if !self.index.is_empty() {
            self.index.clear();
        }
    }

    fn shrink_if_oversized(&mut self) {
        if self.groups.capacity() > CARD_RECORD_SCRATCH_CAP {
            self.groups = Vec::new();
        }
        if self.nodes.capacity() > CARD_RECORD_SCRATCH_CAP {
            self.nodes = Vec::new();
        }
        if self.index.capacity() > CARD_RECORD_SCRATCH_CAP {
            self.index = Default::default();
        }
    }

    fn push(&mut self, key: CardBatchKey, idx: usize, pieces: u64) {
        debug_assert!(self.nodes.len() < CARD_BATCH_NO_NEXT as usize);
        let node_idx = self.nodes.len() as u32;
        self.nodes.push(CardBatchNode { idx, next: CARD_BATCH_NO_NEXT });
        if let Some(last) = self.groups.last_mut()
            && last.key == key
        {
            self.nodes[last.tail as usize].next = node_idx;
            last.tail = node_idx;
            last.pieces += pieces;
            last.count += 1;
            return;
        }
        let existing = if !self.index.is_empty() {
            self.index.get(&key).copied()
        } else {
            self.groups.iter().position(|g| g.key == key)
        };
        if let Some(g) = existing {
            let group = &mut self.groups[g];
            self.nodes[group.tail as usize].next = node_idx;
            group.tail = node_idx;
            group.pieces += pieces;
            group.count += 1;
        } else {
            let g = self.groups.len();
            self.groups.push(CardBatchGroup {
                key,
                pieces,
                count: 1,
                head: node_idx,
                tail: node_idx,
            });
            if !self.index.is_empty() {
                self.index.insert(key, g);
            } else if self.groups.len() > CARD_BATCH_LINEAR_LIMIT {
                self.index.reserve(self.groups.len() * 2);
                for (gi, grp) in self.groups.iter().enumerate() {
                    self.index.insert(grp.key, gi);
                }
            }
        }
    }

    fn groups(&self) -> &[CardBatchGroup] {
        &self.groups
    }

    fn iter_group(&self, group: &CardBatchGroup) -> CardBatchIter<'_> {
        CardBatchIter {
            nodes: &self.nodes,
            cur: group.head,
        }
    }
}

struct CardBatchIter<'a> {
    nodes: &'a [CardBatchNode],
    cur: u32,
}

impl Iterator for CardBatchIter<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        if self.cur == CARD_BATCH_NO_NEXT {
            return None;
        }
        let node = self.nodes[self.cur as usize];
        self.cur = node.next;
        Some(node.idx)
    }
}

type PreparedCardRange =
    (std::sync::Arc<crate::shadow::Shadow>, usize, usize, crate::shadow::CardSpan, bool, bool, bool);

#[derive(Default)]
struct CardRecordScratch {
    ranges: Vec<(usize, usize)>,
    prepared: Vec<PreparedCardRange>,
    batcher: CardBatcher,
}

impl CardRecordScratch {
    fn reset(&mut self) {
        self.ranges.clear();
        self.prepared.clear();
        self.batcher.clear();
        if self.ranges.capacity() > CARD_RECORD_SCRATCH_CAP {
            self.ranges = Vec::new();
        }
        if self.prepared.capacity() > CARD_RECORD_SCRATCH_CAP {
            self.prepared = Vec::new();
        }
        self.batcher.shrink_if_oversized();
    }
}

thread_local! {
    static CARD_RECORD_SCRATCH: std::cell::Cell<Option<CardRecordScratch>> = const { std::cell::Cell::new(None) };
}

struct CardRecordScratchGuard(CardRecordScratch);

impl CardRecordScratchGuard {
    fn take() -> Self {
        let mut s = CARD_RECORD_SCRATCH.with(|c| c.take()).unwrap_or_default();
        s.ranges.clear();
        s.prepared.clear();
        s.batcher.clear();
        Self(s)
    }
}

impl Drop for CardRecordScratchGuard {
    fn drop(&mut self) {
        self.0.reset();
        CARD_RECORD_SCRATCH.with(|c| c.set(Some(std::mem::take(&mut self.0))));
    }
}

struct Handoff {
    number: u64,
    fence: u64,
    lists: Vec<Option<ID3D12CommandList>>,
    firsts: Vec<usize>,
    parts: Vec<usize>,
    take: Option<CardTake<'static>>,
    flown: bool,
    gpu_owned: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize)>,
    heaps: crate::descriptor::SyncedHeaps,
    slots: Option<card_steps::Slots>,
    fills: Option<Vec<(usize, usize, Vec<u8>)>>,
    twin_needed: u64,
}

unsafe impl Send for Handoff {}

fn present_sent() -> bool {
    crate::asked_for!("LEILA_PRESENT_SENT") && can_publish() && !crate::asked_for!("LEILA_SUBMIT_SPLIT")
}

struct Showing {
    chain: IDXGISwapChain3,
    tearing: bool,
    frame: u64,
    presenting: Option<crate::streamline::Presenting>,
    called: Option<Instant>,
}

unsafe impl Send for Showing {}

enum Published {
    Run(Box<Handoff>),
    Show(Box<Showing>),
}

static SENDS: Mutex<(std::collections::VecDeque<Published>, u64, u64)> =
    Mutex::new((std::collections::VecDeque::new(), 0, 0));
static SENDS_MOVED: std::sync::Condvar = std::sync::Condvar::new();

static SHOWN_SENT: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn sends_pending() -> bool {
    if !EVER_PUBLISHED.load(Ordering::Relaxed) {
        return false;
    }
    let sends = SENDS.lock().unwrap_or_else(|e| e.into_inner());
    sends.1 != sends.2
}

static SEND_STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

fn publish(published: Published) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("leila-send".into()).spawn(sender) {
            fail(format_args!("no thread to send prepared submissions (LEILA_SUBMIT_SPLIT): {e}"));
        }
        tracing::info!("submissions are sent by a thread of their own, the next one prepared meanwhile (LEILA_SUBMIT_SPLIT)");
    });
    EVER_PUBLISHED.store(true, Ordering::Relaxed);
    let mut sends = SENDS.lock().unwrap_or_else(|e| e.into_inner());
    sends.0.push_back(published);
    sends.1 += 1;
    drop(sends);
    SENDS_MOVED.notify_all();
}

static EVER_PUBLISHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn wait_sent() {
    if !EVER_PUBLISHED.load(Ordering::Relaxed) {
        return;
    }
    let mut sends = SENDS.lock().unwrap_or_else(|e| e.into_inner());
    if sends.1 == sends.2 {
        return;
    }
    let waiting = std::time::Instant::now();
    let _waiting = crate::timeline::span("waiting for published submissions to be sent");
    while sends.1 != sends.2 {
        sends = SENDS_MOVED.wait(sends).unwrap_or_else(|e| e.into_inner());
    }
    SEND_STATS[3].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
    split2::add(split2::stat::WAITED_SENT_US, waiting.elapsed().as_micros() as u64);
}

fn sender() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    crate::cores::keep_on_fast_cores("leila-send");
    crate::queue::no_drain_here();
    let Some(host) = host() else {
        return;
    };
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        loop {
            let published = {
                let mut sends = SENDS.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(published) = sends.0.pop_front() {
                        break published;
                    }
                    sends = SENDS_MOVED.wait(sends).unwrap_or_else(|e| e.into_inner());
                }
            };
            match published {
                Published::Run(handoff) => host.send_published(*handoff),
                Published::Show(showing) => host.show_published(*showing),
            }
            SENDS.lock().unwrap_or_else(|e| e.into_inner()).2 += 1;
            SENDS_MOVED.notify_all();
        }
    }));
    if ended.is_err() {
        fail(format_args!("the thread that sends prepared submissions panicked (LEILA_SUBMIT_SPLIT)"));
    }
}

struct Flight {
    number: u64,
    fence: u64,
    lists: Vec<crate::list::Detached>,
    order: Vec<usize>,
    card: Option<CardPlan>,
    back: Vec<Declared>,
    own: Option<card_steps::Taken>,
    texture_back_ranges: Vec<(usize, usize)>,
}

#[allow(clippy::large_enum_variant)]
enum Late {
    Run(Flight),
    Write(usize, crate::queue::Written, usize),
    Signal(crate::fence::FenceRef, u64),
}

struct Line {
    line: Vec<Late>,
    written: Vec<(usize, usize)>,
    narrow: Vec<(usize, usize)>,
    lists: usize,
    target: u64,
    settling: bool,
    poke: bool,
    landed: Vec<(Vec<crate::list::Detached>, Vec<usize>)>,
    in_hand: Vec<(usize, crate::queue::Written, usize)>,
    landing: Vec<card_steps::Writer>,
    landed_items: u64,
    taking: u64,
}

unsafe impl Send for Line {}

static LINE: Mutex<Line> = Mutex::new(Line {
    line: Vec::new(),
    written: Vec::new(),
    narrow: Vec::new(),
    lists: 0,
    target: 0,
    settling: false,
    poke: false,
    landed: Vec::new(),
    in_hand: Vec::new(),
    landing: Vec::new(),
    landed_items: 0,
    taking: 0,
});
static LINE_MOVED: std::sync::Condvar = std::sync::Condvar::new();

fn line() -> std::sync::MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

impl Line {
    fn blocking(&self) -> &Vec<(usize, usize)> {
        if lazy::narrow() { &self.narrow } else { &self.written }
    }

    fn joined(&mut self, back: &[Declared], textures: &[(usize, usize)]) {
        join_ranges(&mut self.written, back.iter().flat_map(|(_, r)| r.iter().copied()).chain(textures.iter().copied()));
        if lazy::narrow() {
            let mut more: Vec<(usize, usize)> = textures.to_vec();
            for (shadow, ranges) in back {
                if lazy::on(shadow) {
                    for &(from, to) in ranges {
                        lazy::hot_within(shadow, from, to, &mut more);
                    }
                } else {
                    more.extend(ranges.iter().copied());
                }
            }
            join_ranges(&mut self.narrow, more);
        }
    }
}

pub(crate) const WHY_SYNC: usize = 2;
const WHY_CARD_DONE: usize = 3;
const WHY_VALUE: usize = 4;
const WHY_STALE: usize = 5;
const WHY_READ: usize = 6;
const WHY_RUN: usize = 7;
const WHY_MOST: usize = 8;
const WHY_WRITES: usize = 9;
const WHY_FENCE: usize = 10;

static LATE_STATS: [std::sync::atomic::AtomicU64; 20] = [const { std::sync::atomic::AtomicU64::new(0) }; 20];

static LATE_WAITED: [std::sync::atomic::AtomicU64; 11] = [const { std::sync::atomic::AtomicU64::new(0) }; 11];

const READ_BUFFER_COPY: usize = 0;
const READ_COPY_PLACED: usize = 1;
const READ_FILL: usize = 2;
const READ_TEXTURE: usize = 3;
const READ_PLANE: usize = 4;
const READ_KINDS: [&str; 5] = [
    "a buffer copy's memory",
    "a buffer copy at its place",
    "a fill of upload memory",
    "a texture's memory",
    "a movie plane",
];

static READ_WAITED: [std::sync::atomic::AtomicU64; READ_KINDS.len()] =
    [const { std::sync::atomic::AtomicU64::new(0) }; READ_KINDS.len()];

thread_local! {
    static READ_KIND: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

fn touches(ranges: &[(usize, usize)], from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    let at = ranges.partition_point(|r| r.1 <= from);
    ranges.get(at).is_some_and(|r| r.0 < to)
}

fn join_ranges(ranges: &mut Vec<(usize, usize)>, more: impl IntoIterator<Item = (usize, usize)>) {
    ranges.extend(more.into_iter().filter(|r| r.0 < r.1));
    ranges.sort_unstable();
    ranges.dedup_by(|next, previous| {
        if next.0 > previous.1 {
            return false;
        }
        previous.1 = previous.1.max(next.1);
        true
    });
}

fn flying() -> bool {
    if !late() {
        return false;
    }
    let line = line();
    line.settling || line.line.iter().any(|l| matches!(l, Late::Run(_)))
}

fn late_blocked(runs: &[&HostList]) -> Option<usize> {
    let (written, copies) = {
        let line = line();
        if line.blocking().is_empty() {
            return None;
        }
        (line.blocking().clone(), card_steps::copies(&line))
    };
    blocked_by(&written, runs, true).or_else(|| card_steps::copied_read(&copies, runs).then_some(WHY_READ))
}

fn fill_is_titles(src: usize, len: usize) -> bool {
    const SMALL: usize = 64 << 10;
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var_os("LEILA_FILL_TITLE").is_some_and(|v| v == "1"));
    on && len <= SMALL && (crate::watch::written_since_taken(src, len) || !crate::watch::landed_lately(src, len, 600))
}

#[cfg(feature = "diagnostics")]
type Blamed = (&'static str, &'static str, usize, usize, usize);
#[cfg(feature = "diagnostics")]
static BLAME: Mutex<Option<std::collections::HashMap<Blamed, (u64, u64, usize)>>> = Mutex::new(None);
#[cfg(feature = "diagnostics")]
static BLAMED: Mutex<(Option<(Blamed, usize)>, &'static str)> = Mutex::new((None, ""));

#[cfg(feature = "diagnostics")]
static WIDE_WRITES: Mutex<Option<std::collections::HashMap<(usize, usize, usize), (u64, String)>>> = Mutex::new(None);

#[cfg(feature = "diagnostics")]
pub(crate) fn wide_write(address: u64, len: u64, pipeline: usize) {
    if len < 1 << 20 {
        return;
    }
    let mut all = WIDE_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let e = all
        .get_or_insert_with(Default::default)
        .entry((address as usize, (address + len) as usize, pipeline))
        .or_insert_with(|| {
            let shaders = match pipeline {
                0 => "a view in a table".into(),
                1 => "a raw address".into(),
                p => crate::pipeline::host_pipeline(p as crate::object::This).map_or_else(String::new, |p| {
                    p.stages.iter().map(|s| s.shader.hash.to_string()).collect::<Vec<_>>().join("+")
                }),
            };
            (0, shaders)
        });
    e.0 += 1;
}

#[cfg(feature = "diagnostics")]
fn blame(kind: &'static str, written: &[(usize, usize)], at: usize, len: usize) {
    let i = written.partition_point(|r| r.1 <= at);
    let (from, to) = written.get(i).copied().unwrap_or((0, 0));
    let mut blamed = BLAMED.lock().unwrap_or_else(|e| e.into_inner());
    let why = blamed.1;
    blamed.0 = Some(((kind, why, len, from, to - from), at));
}

#[cfg(feature = "diagnostics")]
fn refused(why: &'static str) {
    *BLAMED.lock().unwrap_or_else(|e| e.into_inner()) = (None, why);
}

#[cfg(feature = "diagnostics")]
fn blame_stale(stale: &[(std::sync::Arc<crate::shadow::Shadow>, usize, usize)]) {
    if let Some((shadow, from, _)) = stale.first() {
        let (start, len) = shadow.span();
        let key = ("title memory changed under shader writes", crate::shadow::stale_why(), 0, start as usize, len as usize);
        BLAMED.lock().unwrap_or_else(|e| e.into_inner()).0 = Some((key, *from));
    }
}

#[cfg(feature = "diagnostics")]
fn blamed(why: usize, us: u64) {
    let (named, refused) = std::mem::take(&mut *BLAMED.lock().unwrap_or_else(|e| e.into_inner()));
    let (key, at) = match (why, named) {
        (WHY_READ | WHY_STALE, Some(named)) => named,
        (WHY_READ, None) => (("a host copy of what a copy done on the card wrote", refused, 0, 0, 0), 0),
        _ => {
            let kind = match why {
                WHY_SYNC => "a synchronous submission, a present or the sweep",
                WHY_VALUE => "a memory value",
                WHY_STALE => "title memory changed under shader writes",
                WHY_RUN => "a step of ours",
                WHY_MOST => "lists in the air",
                WHY_FENCE => "a blocking fence wait",
                _ => "another reason",
            };
            ((kind, "", 0, 0, 0), 0)
        }
    };
    let mut all = BLAME.lock().unwrap_or_else(|e| e.into_inner());
    let e = all.get_or_insert_with(Default::default).entry(key).or_default();
    *e = (e.0 + 1, e.1 + us, at);
}

#[cfg(feature = "diagnostics")]
fn log_blame(frames: f64) {
    let all = BLAME.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    let wide = WIDE_WRITES.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_unstable_by_key(|(_, (_, us, _))| std::cmp::Reverse(*us));
    for ((kind, why, len, from, size), (n, us, at)) in all.into_iter().take(5) {
        let mut passes: std::collections::BTreeMap<&str, u64> = std::collections::BTreeMap::new();
        for ((a, b, _), (n, shaders)) in &wide {
            if *a < at + len && at < *b {
                *passes.entry(shaders).or_default() += n;
            }
        }
        let mut passes: Vec<(&str, u64)> = passes.into_iter().collect();
        passes.sort_unstable_by_key(|p| std::cmp::Reverse(p.1));
        let passes: Vec<String> =
            passes.into_iter().take(5).map(|(shaders, n)| format!("{shaders} {:.1}x", n as f64 / frames)).collect();
        tracing::info!(
            "waited for flights, per frame: {:.1} ms in {:.2} waits for {kind} +{len:#x} (last at {at:#x}), in shader writes declared \
             over {from:#x}+{size:#x} (declared per frame over a megabyte or more there, by shader: {}){}{why}",
            us as f64 / 1e3 / frames,
            n as f64 / frames,
            passes.join(", "),
            match (why.is_empty(), kind) {
                (true, _) => "",
                (_, "title memory changed under shader writes") => "; not put in under them: ",
                _ => "; not done on the card: ",
            },
        );
    }
}

fn read_blocked(written: &[(usize, usize)], src: usize, len: usize) -> bool {
    touches(written, src, src + len) && !fill_is_titles(src, len)
}

fn copy_blocked(written: &[(usize, usize)], dst: usize, src: usize, len: usize) -> Option<bool> {
    let read = read_blocked(written, src, len);
    (read || touches(written, dst, dst + len)).then_some(read)
}

fn blocked_by(written: &[(usize, usize)], runs: &[&HostList], count: bool) -> Option<usize> {
    blocked_with(written, runs, count, true)
}

fn blocked_with(written: &[(usize, usize)], runs: &[&HostList], count: bool, fills: bool) -> Option<usize> {
    if written.is_empty() {
        return None;
    }
    let mut placed: Vec<(usize, usize)> = Vec::new();
    let forwards = place::forwards(written, runs);
    for (n, list) in runs.iter().enumerate() {
        for (i, step) in list.deferred().copies.iter().enumerate() {
            match step {
                &Step::Copy(dst, src, len) => {
                    if let Some(_read) = copy_blocked(written, dst, src, len) {
                        if count {
                            LATE_STATS[15].fetch_add(1, Ordering::Relaxed);
                            #[cfg(feature = "diagnostics")]
                            if _read {
                                blame("a buffer copy's source", written, src, len);
                            } else {
                                blame("a buffer copy's destination", written, dst, len);
                            }
                        }
                            READ_KIND.with(|k| k.set(READ_BUFFER_COPY));
                        return Some(WHY_READ);
                    }
                }
                &Step::Fill(_, src, len, _) => {
                    if fills && read_blocked(written, src, len) && !place::forwarded(&forwards, n, i) {
                        if count {
                            LATE_STATS[16].fetch_add(1, Ordering::Relaxed);
                            #[cfg(feature = "diagnostics")]
                            blame("a fill of upload memory", written, src, len);
                        }
                            READ_KIND.with(|k| k.set(READ_FILL));
                        return Some(WHY_READ);
                    }
                }
                Step::Texture(staging) => {
                    let (at, len) = staging.memory();
                    if touches(written, at, at + len) {
                        if count {
                            LATE_STATS[17].fetch_add(1, Ordering::Relaxed);
                            #[cfg(feature = "diagnostics")]
                            blame("a texture", written, at, len);
                        }
                            READ_KIND.with(|k| k.set(READ_TEXTURE));
                        return Some(WHY_READ);
                    }
                }
                &Step::Plane((at, len), _) => {
                    if touches(written, at, at.saturating_add(len)) {
                        if count {
                            LATE_STATS[17].fetch_add(1, Ordering::Relaxed);
                            #[cfg(feature = "diagnostics")]
                            blame("a movie plane", written, at, len);
                        }
                            READ_KIND.with(|k| k.set(READ_PLANE));
                        return Some(WHY_READ);
                    }
                }
                Step::Run(_) => return Some(WHY_RUN),
                Step::Placed(p) => match p.waits(written) {
                    place::Waits::No => {}
                    place::Waits::ForReaders => placed.push((p.dst, p.dst + p.len)),
                    place::Waits::Yes => {
                        if count {
                            LATE_STATS[15].fetch_add(1, Ordering::Relaxed);
                            #[cfg(feature = "diagnostics")]
                            blame("a buffer copy at its place", written, p.src, p.len);
                        }
                            READ_KIND.with(|k| k.set(READ_COPY_PLACED));
                        return Some(WHY_READ);
                    }
                },
                Step::Refresh(..) | Step::GpuWrite(..) | Step::GpuOwned(..) | Step::Host(..) => {}
            }
        }
    }
    (!placed.is_empty() && place::read_by(runs, placed, &forwards)).then_some(WHY_READ)
}

fn stale_under_flights(runs: &[&HostList]) -> Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
    stale_of(pending_refresh_spans(runs))
}

fn pending_refresh_spans(runs: &[&HostList]) -> Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
    use std::sync::Arc;
    let mut spans: Vec<(Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    let mut places: ByCopy<usize> = ByCopy::default();
    for list in runs {
        for step in &list.deferred().copies {
            let Step::Refresh(shadow, address, len) = step else { continue };
            if !shadow.writes_pending() {
                continue;
            }
            let place = places.entry(Arc::as_ptr(shadow) as usize).or_insert_with(|| {
                spans.push((shadow.clone(), *address, *address + *len));
                spans.len() - 1
            });
            let s = &mut spans[*place];
            (s.1, s.2) = (s.1.min(*address), s.2.max(*address + *len));
        }
    }
    spans
}

fn stale_of(
    mut spans: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
) -> Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
    if late_exact() {
        let mut runs_left = if card_steps::stage() > 0 { 4096 } else { 512 };
        spans.retain(|(shadow, from, to)| shadow.merge_under_writes(*from, *to - *from, &mut runs_left));
        return spans;
    }
    spans.retain(|(shadow, from, to)| shadow.stale_under_writes(*from, *to - *from));
    spans
}

pub(crate) fn joins() -> (usize, usize) {
    if ahead_of_writes() { joins_asked() } else { (1, 1) }
}

fn joins_asked() -> (usize, usize) {
    static MOST: OnceLock<(usize, usize)> = OnceLock::new();
    let of = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<usize>().ok());
    let (parts, lists) = *MOST.get_or_init(|| (of("LEILA_JOIN_PARTS").unwrap_or(1).max(1), of("LEILA_JOIN_LISTS").unwrap_or(48).max(1)));
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(on) = crate::ab::pick("LEILA_JOIN_PARTS") {
        return (if on { 8 } else { 1 }, lists);
    }
    (parts, lists)
}

fn cut_waiting(runs: &[&HostList], parts: &[usize]) -> Option<usize> {
    if parts.is_empty() || !cut_waiting_on() || !relay_exact() {
        return None;
    }
    let (written, copies) = {
        let line = line();
        if line.written.is_empty() {
            return None;
        }
        (line.written.clone(), card_steps::copies(&line))
    };
    let why = |runs: &[&HostList]| blocked_by(&written, runs, false).or_else(|| card_steps::copied_read(&copies, runs).then_some(WHY_READ));
    let mut cut = 0;
    for &end in parts.iter().chain(std::iter::once(&runs.len())) {
        match why(&runs[cut..end]) {
            None => cut = end,
            Some(WHY_READ) => break,
            Some(_) => return None,
        }
    }
    if cut == 0 || cut == runs.len() || why(&runs[..cut]).is_some() {
        return None;
    }
    LATE_STATS[19].fetch_add(1, Ordering::Relaxed);
    Some(cut)
}

fn cut_waiting_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_CUT_WAITING"))
}

pub(crate) fn joinable<'a>(ahead: impl Iterator<Item = &'a HostList>, next: &[&HostList]) -> bool {
    if next.iter().any(|l| l.deferred().copies.iter().any(|s| matches!(s, Step::Copy(..) | Step::Run(_)))) {
        return false;
    }
    let ahead: Vec<&HostList> = ahead.collect();
    let mut written: Vec<(usize, usize)> = declared_writes(&ahead).into_iter().flat_map(|(_, ranges)| ranges).collect();
    for list in &ahead {
        let deferred = list.deferred();
        written.extend(deferred.writes.iter().map(|&(at, _, bytes)| (at, at + bytes)));
        written.extend(deferred.backs.iter().map(|&(_, at, shape)| (at, at + shape.guest_bytes())));
        written.extend(deferred.texture_backs.iter().map(crate::texback::Back::range));
    }
    let mut joined = Vec::new();
    join_ranges(&mut joined, written);
    blocked_by(&joined, next, false).is_none()
}

pub(crate) fn will_meet(list: &HostList, wait: &crate::list::ValueWait) -> bool {
    let (address, bytes) = wait.place();
    let deferred = list.deferred();
    let last = deferred.writes.iter().rev().find(|(at, _, n)| *at < address + bytes && address < *at + *n);
    matches!(last, Some((at, crate::queue::Written::Value(v), n)) if *at == address && *n >= bytes && wait.holds_for(*v))
}

fn send_free_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_SEND_FREE_FIRST"))
}

static FREE_FIRST: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn free_cut(runs: &[&HostList]) -> Option<usize> {
    if !send_free_first() || runs.len() < 2 {
        return None;
    }
    let (written, copies) = {
        let line = line();
        if line.written.is_empty() {
            return None;
        }
        (line.written.clone(), card_steps::copies(&line))
    };
    let cut = (0..runs.len()).find(|&n| blocked_by(&written, &runs[n..=n], false).is_some())?;
    let ahead = &runs[..cut];
    if cut == 0 || blocked_by(&written, ahead, false).is_some() || card_steps::copied_read(&copies, ahead) {
        return None;
    }
    FREE_FIRST[0].fetch_add(1, Ordering::Relaxed);
    FREE_FIRST[1].fetch_add(cut as u64, Ordering::Relaxed);
    FREE_FIRST[2].fetch_add(runs.len() as u64, Ordering::Relaxed);
    Some(cut)
}

fn snap_beside() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_SNAP_BESIDE"))
}

type Run<T> = (Vec<T>, Vec<usize>);

fn split<T>(lists: Vec<T>, order: Vec<usize>, cut: usize) -> Result<[Run<T>; 2], Run<T>> {
    let (first, second) = order.split_at(cut);
    if first.is_empty() || second.is_empty() || first.iter().any(|i| second.contains(i)) {
        return Err((lists, order));
    }
    let behind: Vec<bool> = (0..lists.len()).map(|i| second.contains(&i)).collect();
    let place = |i: usize| behind[..i].iter().filter(|&&b| b == behind[i]).count();
    let orders = [first, second].map(|half| half.iter().map(|&i| place(i)).collect::<Vec<_>>());
    let mut halves: [Vec<T>; 2] = [Vec::new(), Vec::new()];
    for (list, behind) in lists.into_iter().zip(&behind) {
        halves[usize::from(*behind)].push(list);
    }
    let [a, b] = halves;
    let [x, y] = orders;
    Ok([(a, x), (b, y)])
}

pub(crate) fn late_signal(fence: crate::object::This, value: u64) -> bool {
    if !late() {
        return false;
    }
    let mut line = line();
    if line.line.is_empty() && !line.settling {
        return false;
    }
    line.line.push(Late::Signal(crate::fence::FenceRef::retain(fence), value));
    LATE_STATS[14].fetch_add(1, Ordering::Relaxed);
    drop(line);
    LINE_MOVED.notify_one();
    RELAY_MOVED.notify_one();
    true
}

pub(crate) fn late_met(wait: &crate::list::ValueWait) -> bool {
    if let Some(met) = late_met_known(wait) {
        return met;
    }
    settle_now(WHY_VALUE);
    wait.met()
}

pub(crate) fn late_met_known(wait: &crate::list::ValueWait) -> Option<bool> {
    let (address, bytes) = wait.place();
    {
        let line = line();
        if line.line.is_empty() && line.in_hand.is_empty() {
            return Some(false);
        }
        let mut unsure = touches(&line.written, address, address + bytes);
        let writes = line.in_hand.iter().map(|(at, what, n)| (at, what, n)).chain(line.line.iter().filter_map(|item| match item {
            Late::Write(at, what, n) => Some((at, what, n)),
            _ => None,
        }));
        for (at, what, n) in writes {
            if *at >= address + bytes || address >= *at + *n {
                continue;
            }
            match what {
                crate::queue::Written::Value(v) if *at == address && *n >= bytes => {
                    if wait.holds_for(*v) {
                        LATE_STATS[13].fetch_add(1, Ordering::Relaxed);
                        return Some(true);
                    }
                }
                _ => unsure = true,
            }
        }
        if !unsure {
            return Some(false);
        }
    }
    None
}

pub(crate) fn late_met_by(wait: &crate::list::ValueWait) -> Option<u64> {
    if !late() || wait.met() {
        return None;
    }
    let (address, bytes) = wait.place();
    let line = line();
    let mut flight = None;
    for item in &line.line {
        match item {
            Late::Run(f) => flight = Some(f.number),
            Late::Write(at, crate::queue::Written::Value(v), n) if *at == address && *n >= bytes && wait.holds_for(*v) => {
                return flight;
            }
            _ => {}
        }
    }
    None
}

pub(crate) fn tiles_mapped_on(queue: &ID3D12CommandQueue) {
    if two_queues::on() && host().is_some_and(|h| h.queue.as_raw() == queue.as_raw()) {
        two_queues::tiles_mapped();
    }
}

pub(crate) fn settle_now(why: usize) {
    if !late() {
        return;
    }
    let Some(host) = host() else {
        return;
    };
    if relay() && settle_unlocked() {
        let mark = {
            let line = line();
            line.landed_items + line.taking + line.line.len() as u64
        };
        relay_wait(why, |line| line.landed_items >= mark);
        return;
    }
    let mut submitted = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
    host.settle(&mut submitted, why);
}

fn settle_unlocked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SETTLE_UNLOCKED").is_some_and(|v| v == "1"))
}

fn lands_before_remap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LAND_BEFORE_REMAP").is_none_or(|v| v != "0"))
}

pub(crate) fn land_before_remap(address: u64, len: u64) {
    if !late() || len == 0 || !lands_before_remap() {
        return;
    }
    let (from, to) = (address as usize, address.saturating_add(len) as usize);
    let pending = {
        let line = line();
        touches(&line.written, from, to)
    };
    if !pending {
        return;
    }
    LATE_STATS[18].fetch_add(1, Ordering::Relaxed);
    if relay() {
        relay_wait(WHY_SYNC, |line| !touches(&line.written, from, to));
    } else {
        settle_now(WHY_SYNC);
    }
}

pub(crate) fn settle_for_present() {
    settle_now(WHY_SYNC);
}
pub(crate) fn settle_for_fence() {
    settle_now(WHY_FENCE);
}

fn land() {
    let landed: Vec<_> = {
        let mut line = line();
        let n = line.landed.len().saturating_sub(bury_lag() as usize);
        line.landed.drain(..n).collect()
    };
    for (lists, order) in landed {
        crate::list::recycle(lists, &order);
    }
}

#[cfg(test)]
#[test]
fn host_fence_completion_rejects_removed_device() {
    assert!(!fence_reached(u64::MAX, 1));
    assert!(!fence_reached(6, 7));
    assert!(fence_reached(7, 7));
    assert!(fence_reached(8, 7));
}

#[cfg(test)]
#[test]
fn a_lost_device_is_named_not_its_fence_value() {
    let lost = fence_short("relay", u64::MAX, 312_701);
    assert!(lost.starts_with("relay: the device was lost before fence value 312701"), "{lost}");
    assert!(!lost.contains("18446744073709551615"), "{lost}");
    assert_eq!(fence_short("relay", 6, 7), "relay: fence 6 did not reach 7");
}

fn fence_reached(completed: u64, target: u64) -> bool {
    completed != u64::MAX && completed >= target
}

fn fence_short(context: &str, completed: u64, target: u64) -> String {
    if completed == u64::MAX {
        format!("{context}: the device was lost before fence value {target} was reached (once it is, every fence reads u64::MAX)")
    } else {
        format!("{context}: fence {completed} did not reach {target}")
    }
}

unsafe fn wait_host_fence(fence: &ID3D12Fence, target: u64, event: HANDLE, context: &str) {
    if let Err(e) = unsafe { fence.SetEventOnCompletion(target, event) } {
        fail(format_args!(
            "{context}: SetEventOnCompletion({target}) failed: {e}"
        ));
    }
    let status = unsafe { WaitForSingleObject(event, INFINITE) };
    if status != WAIT_OBJECT_0 {
        fail(format_args!("{context}: fence wait failed: {status:?}"));
    }
    let completed = unsafe { fence.GetCompletedValue() };
    if !fence_reached(completed, target) {
        fail(format_args!("{}", fence_short(context, completed, target)));
    }
}

static LATE_HELPER_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn async_land() -> bool {
    crate::toggled!("LEILA_ASYNC_LAND")
}

fn helper_handles_landing(apart: bool, relay_on: bool, helper_up: bool, async_on: bool) -> bool {
    apart || (relay_on && helper_up && async_on)
}

fn late_helper() {
    crate::cores::keep_on_fast_cores("leila-late-wait");
    let Some(host) = host() else {
        return;
    };
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        tracing::warn!("no event for the thread that settles submissions sent ahead");
        return;
    };
    LATE_HELPER_UP.store(true, Ordering::Release);
    loop {
        let target = {
            let mut line = line();
            loop {
                if line.poke {
                    line.poke = false;
                    break None;
                }
                if !relay() && !line.line.is_empty() && !line.settling {
                    break Some(line.target);
                }
                line = LINE_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Some(target) = target else {
            let mut helping = crate::timeline::span("helper: landed lists reset and given back");
            land();
            bury(FINISHED.load(Ordering::Acquire));
            helping.next("helper: looking at what queues hold");
            crate::queue::release_held(false);
            continue;
        };
        #[cfg(feature = "diagnostics")]
        let _card = crate::timeline::card_wait(Some(target));
        unsafe { wait_host_fence(&host.fence, target, event, "late helper") };
        {
            let mut submitted = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
            if line().target != target {
                continue;
            }
            host.settle(&mut submitted, WHY_CARD_DONE);
        }
        land();
        bury(FINISHED.load(Ordering::Acquire));
        crate::queue::release_held(false);
    }
}

fn late_threads() {
    static HELPER: std::sync::Once = std::sync::Once::new();
    HELPER.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("leila-late-wait".into()).spawn(late_helper) {
            tracing::warn!(error = %e, "no thread to settle submissions sent ahead: they are settled by the calls that follow");
        }
        tracing::info!(
            most = late_most(),
            writes = late_writes(),
            "submissions are sent to the card without a wait for each (LEILA_LATE_WAIT=1)"
        );
        if relay() {
            if let Err(e) = std::thread::Builder::new().name("leila-relay".into()).spawn(relay_worker) {
                fail(format_args!("no thread to land submissions sent ahead (LEILA_RELAY=1): {e}"));
            }
            tracing::info!(
                exact = relay_exact(),
                "what shaders wrote is copied back by a thread of its own, beside the submitting thread (LEILA_RELAY=1)"
            );
        }
    });
}

fn relay_wait(why: usize, done: impl Fn(&Line) -> bool) {
    let mut line = line();
    if done(&line) {
        return;
    }
    LATE_STATS[1].fetch_add(1, Ordering::Relaxed);
    LATE_STATS[why].fetch_add(1, Ordering::Relaxed);
    let was_working = working(false);
    let waiting = std::time::Instant::now();
    let _waiting = crate::timeline::span(match why {
        WHY_SYNC => "waiting for landings: everything (a present, the sweep)",
        WHY_VALUE => "waiting for landings: a memory value",
        WHY_STALE => "waiting for landings: title memory changed under shader writes",
        WHY_READ => "waiting for landings: title memory read",
        WHY_MOST => "waiting for landings: lists in the air",
        WHY_FENCE => "waiting for landings: a blocking fence wait",
        _ => "waiting for landings: another reason",
    });
    while !done(&line) {
        if line.line.is_empty() && !line.settling {
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            RELAY_IDLE_WAITS.fetch_add(1, Ordering::Relaxed);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::warn!(why, "a wait for landings found the line empty and its wait not met; given up (counted in idle waits)");
            }
            break;
        }
        line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    drop(line);
    stood(waiting);
    working(was_working);
    let us = waiting.elapsed().as_micros() as u64;
    LATE_STATS[12].fetch_add(us, Ordering::Relaxed);
    LATE_WAITED[why.min(10)].fetch_add(us, Ordering::Relaxed);
    if why == WHY_READ {
        let kind = READ_KIND.with(std::cell::Cell::take);
        if kind < READ_KINDS.len() {
            READ_WAITED[kind].fetch_add(us, Ordering::Relaxed);
        }
    } else {
        READ_KIND.with(|k| k.set(usize::MAX));
    }
    SUBMISSION_US[1].fetch_add(us, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    blamed(why, us);
}

mod beside {
    use super::*;
    use std::sync::atomic::AtomicU64;

    struct Job {
        fills: Vec<(usize, usize, usize)>,
        value: u64,
    }

    struct Beside {
        fence: ID3D12Fence,
        jobs: Mutex<std::sync::mpsc::Sender<Job>>,
        sent: AtomicU64,
    }

    struct Fence(ID3D12Fence);

    unsafe impl Send for Beside {}
    unsafe impl Sync for Beside {}
    unsafe impl Send for Fence {}

    static STATS: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

    fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| relay_exact() && relay_copy() && std::env::var_os("LEILA_TEAM_FAST").is_some_and(|v| v == "1"))
    }

    fn get(device: &ID3D12Device) -> Option<&'static Beside> {
        static BESIDE: OnceLock<Option<Beside>> = OnceLock::new();
        BESIDE
            .get_or_init(|| {
                let fence: ID3D12Fence = match unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) } {
                    Ok(fence) => fence,
                    Err(e) => {
                        tracing::warn!(error = %e, "no fence for fills beside submissions: they wait as before");
                        return None;
                    }
                };
                let (jobs, receiver) = std::sync::mpsc::channel::<Job>();
                let theirs = Fence(fence.clone());
                let spawned = std::thread::Builder::new().name("leila fills beside".into()).spawn(move || {
                    let fence = theirs;
                    for job in receiver {
                        made(&fence.0, job);
                    }
                });
                if let Err(e) = spawned {
                    tracing::warn!(error = %e, "no thread for fills beside submissions: they wait as before");
                    return None;
                }
                tracing::info!("fills of upload memory that wait for flights are made beside the submission (LEILA_TEAM_FAST=1)");
                Some(Beside {
                    fence,
                    jobs: Mutex::new(jobs),
                    sent: AtomicU64::new(0),
                })
            })
            .as_ref()
    }

    fn made(fence: &ID3D12Fence, job: Job) {
        let waiting = std::time::Instant::now();
        let mut line = line();
        while job.fills.iter().any(|&(_, src, len)| read_blocked(&line.written, src, len)) {
            line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
        }
        drop(line);
        let us = waiting.elapsed().as_micros() as u64;
        for &(dst, src, len) in &job.fills {
            copy_mapped(dst as *mut u8, src as *const u8, len, false);
        }
        if let Err(e) = unsafe { fence.Signal(job.value) } {
            fail(format_args!("fills made beside a submission could not be signalled ({e})"));
        }
        let jobs = STATS[0].fetch_add(1, Ordering::Relaxed) + 1;
        let fills = STATS[1].fetch_add(job.fills.len() as u64, Ordering::Relaxed) + job.fills.len() as u64;
        let waited = STATS[2].fetch_add(us, Ordering::Relaxed) + us;
        if jobs.is_power_of_two() || jobs.is_multiple_of(1000) {
            tracing::info!(
                submissions = jobs,
                fills,
                waited_ms = waited / 1000,
                last_ms = us / 1000,
                "fills made beside submissions"
            );
        }
    }

    pub(super) fn steps(device: &ID3D12Device, runs: &[&HostList]) -> Option<Vec<(usize, usize)>> {
        if !on() || get(device).is_none() {
            return None;
        }
        let line = line();
        if card_steps::copied_read(&card_steps::copies(&line), runs) || blocked_with(&line.written, runs, false, false).is_some() {
            return None;
        }
        let mut steps = Vec::new();
        for list in runs {
            for (i, step) in list.deferred().copies.iter().enumerate() {
                if let &Step::Fill(_, src, len, _) = step
                    && read_blocked(&line.written, src, len)
                {
                    steps.push((std::ptr::from_ref::<HostList>(list) as usize, i));
                }
            }
        }
        drop(line);
        steps.sort_unstable();
        (!steps.is_empty()).then_some(steps)
    }

    pub(super) fn has(steps: &[(usize, usize)], list: &HostList, i: usize) -> bool {
        !steps.is_empty() && steps.binary_search(&(std::ptr::from_ref(list) as usize, i)).is_ok()
    }

    pub(super) fn send(device: &ID3D12Device, queue: &ID3D12CommandQueue, runs: &[&HostList], steps: &[(usize, usize)]) {
        let Some(beside) = get(device) else {
            return;
        };
        let mut fills = Vec::with_capacity(steps.len());
        for list in runs {
            for (i, step) in list.deferred().copies.iter().enumerate() {
                if let &Step::Fill(dst, src, len, _) = step
                    && has(steps, list, i)
                {
                    fills.push((dst, src, len));
                }
            }
        }
        let value = beside.sent.fetch_add(1, Ordering::Relaxed) + 1;
        let jobs = beside.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if jobs.send(Job { fills, value }).is_err() {
            fail(format_args!("the thread that makes fills beside submissions is gone"));
        }
        drop(jobs);
        if let Err(e) = unsafe { queue.Wait(&beside.fence, value) } {
            fail(format_args!("a submission could not wait for its fills made beside ({e})"));
        }
    }
}

fn sender_wait(done: impl Fn(&Line) -> bool) {
    let mut line = line();
    if done(&line) {
        return;
    }
    let _waiting = crate::timeline::span("waiting for landings: lists in the air");
    while !done(&line) {
        line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
    }
}

struct RelayFetch {
    list: Prelude,
    queue: Option<ID3D12CommandQueue>,
    fence: ID3D12Fence,
    event: HANDLE,
    sent: u64,
    buffer: Option<(ID3D12Resource, usize, u64)>,
    buffer_large_at: u64,
    suspects: torn::Suspects,
    had: crate::land::Had,
}

fn relay_timing() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var_os("LEILA_RELAY_TIMING").is_some_and(|v| v == "1")
    });
    *ON
}

fn relay_worker() {
    crate::cores::keep_on_fast_cores("leila-relay");
    let Some(host) = host() else {
        return;
    };
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        fail(format_args!("no event for the thread that lands submissions sent ahead (LEILA_RELAY=1)"));
    };
    let mut fetch: Option<RelayFetch> = None;
    loop {
        let next = {
            let mut line = line();
            loop {
                if line.line.is_empty() {
                    line = RELAY_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                let fences: Vec<Option<u64>> = line
                    .line
                    .iter()
                    .map(|l| match l {
                        Late::Run(flight) => Some(flight.fence),
                        _ => None,
                    })
                    .collect();
                let completed = unsafe { host.fence.GetCompletedValue() };
                if completed == u64::MAX {
                    break Err(u64::MAX);
                }
                let n = landable(&fences, completed);
                if n == 0 {
                    break Err(fences[0].unwrap_or(0));
                }
                line.settling = true;
                let items: Vec<Late> = line.line.drain(..n).collect();
                line.taking = n as u64;
                line.in_hand = items
                    .iter()
                    .filter_map(|l| match l {
                        Late::Write(at, what, bytes) => Some((*at, *what, *bytes)),
                        _ => None,
                    })
                    .collect();
                if card_steps::stage() > 0 {
                    line.landing = card_steps::writers(&items);
                }
                break Ok(items);
            }
        };
        match next {
            Ok(items) => host.relay_land(items, &mut fetch),
            Err(u64::MAX) => fail(format_args!("relay: device lost before publishing queued GPU work")),
            Err(target) => {
                let waiting = std::time::Instant::now();
                #[cfg(feature = "diagnostics")]
                let _card = crate::timeline::card_wait(Some(target));
                unsafe { wait_host_fence(&host.fence, target, event, "relay") };
                let fence_us = waiting.elapsed().as_micros() as u64;
                RELAY_STATS[2].fetch_add(fence_us, Ordering::Relaxed);
                if fence_us >= 5_000 && relay_timing() {
                    tracing::info!(target, fence_us, "slow relay fence wait");
                }
            }
        }
    }
}

struct RelayBack {
    work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    found: Option<Vec<Vec<(usize, usize)>>>,
}

fn relay_hand_back(back: &[Declared]) -> RelayBack {
    let mut work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    for (shadow, declared) in back {
        if shadow.carded() {
            continue;
        }
        let mut spans: Vec<(usize, usize)> = Vec::new();
        join_ranges(&mut spans, declared.iter().copied());
        for &(from, to) in &spans {
            shadow.relay_compared(from, to - from);
        }
        work.extend(spans.into_iter().map(|(from, to)| (shadow.clone(), from, to)));
    }
    RelayBack { work, found: None }
}

impl RelayBack {
    fn look(&mut self, stat: usize) {
        if self.work.is_empty() || self.found.is_some() {
            return;
        }
        let scanning = std::time::Instant::now();
        self.found = Some(crate::shadow::find_all(&self.work));
        crate::land::spent(stat, scanning);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackScanUs, scanning.elapsed().as_micros() as u64);
    }

    fn merge(mut self) {
        use crate::land;
        self.look(land::stat::SCAN);
        let Some(found) = self.found else {
            return;
        };
        let merging = std::time::Instant::now();
        let mut written: Vec<u64> = Vec::new();
        if land::on() {
            let pieces: Vec<(usize, usize, usize)> =
                found.iter().enumerate().flat_map(|(i, found)| found.iter().map(move |&(at, n)| (i, at, n))).collect();
            let start = |i: usize| self.work[i].0.span().0 as usize;
            let mut order: Vec<usize> = (0..pieces.len()).collect();
            order.sort_by_key(|&p| (start(pieces[p].0) + pieces[p].1) / crate::land::BLOCK);
            let cut: Vec<(usize, usize)> = order.iter().map(|&p| (start(pieces[p].0) + pieces[p].1, pieces[p].2)).collect();
            let jobs = land::jobs(&cut);
            let put: Vec<std::sync::atomic::AtomicU64> = self.work.iter().map(|_| Default::default()).collect();
            let job_notes: Vec<Mutex<land::Notes>> = (0..jobs.len()).map(|_| Default::default()).collect();
            land::each(jobs.len(), &|j| {
                let working = std::time::Instant::now();
                let mut notes = land::Notes::default();
                for &p in &order[jobs[j].clone()] {
                    let (i, at, n) = pieces[p];
                    put[i].fetch_add(self.work[i].0.land_back(at, n, &mut notes), Ordering::Relaxed);
                }
                *job_notes[j].lock().unwrap_or_else(|e| e.into_inner()) = notes;
                land::spent(land::stat::BACK_ALL, working);
            });
            let mut all_notes: Vec<land::Notes> =
                job_notes.into_iter().map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner())).collect();
            land::Notes::flush_all(&mut all_notes);
            land::count(land::stat::JOBS, jobs.len() as u64);
            written.extend(put.iter().map(|p| p.load(Ordering::Relaxed)));
        } else {
            let (mut now, mut title) = (Vec::new(), Vec::new());
            for ((shadow, ..), found) in self.work.iter().zip(found) {
                let merge = |(at, n)| shadow.relay_merge(at, n, &mut now, &mut title) as u64;
                written.push(found.into_iter().map(merge).sum());
            }
        }
        land::spent(land::stat::BACK, merging);
        for ((_, from, to), written) in self.work.iter().zip(written) {
            COPY_BACK[1].fetch_add(written, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(*from, to - from, written as usize);
            let _ = (from, to);
        }
    }
}

fn late_line(frames: f64) {
    if !late() {
        return;
    }
    let sends: Vec<f64> = SEND_STATS.iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    let [shows, show_us, behind] = [0, 1, 2].map(|i| SHOWN_SENT[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if shows > 0.0 {
        tracing::info!(
            "presents called by the thread that sends, per frame (LEILA_PRESENT_SENT=1): {shows:.2}, {:.2} ms in the call and \
             what follows it; {behind:.1} submissions prepared meanwhile and published behind one",
            show_us / 1000.0
        );
    }
    if sends[0] > 0.0 || split_send() {
        tracing::info!(
            "the thread that sends prepared submissions, per frame (LEILA_SUBMIT_SPLIT): {:.1} sent, it worked {:.1} ms, \
             {:.1} of them waiting for landings; other submissions waited {:.1} ms for it",
            sends[0],
            sends[1] / 1000.0,
            sends[2] / 1000.0,
            sends[3] / 1000.0
        );
    }
    let s: Vec<f64> =
        LATE_STATS.iter().zip(&LATE_STATS_TAKEN).map(|(s, t)| take(s, t) as f64 / frames).collect();
    tracing::info!(
        "submissions sent ahead per frame: {:.1} in {:.1} settles ({:.1} flights each time), {:.1} ms waiting for the card in them; \
         settled for: a synchronous submission or present {:.1} (pages remapped under flights' writes {:.1}), the card had run them {:.1}, a wait for a memory value {:.1}, \
         title memory changed under shader writes {:.1}, title memory read {:.1} (by a buffer copy {:.1}, a fill of upload memory {:.1}, \
         a texture {:.1}), a step of ours {:.1}, {} lists in the air {:.1}, \
         bottom-of-pipe writes (LEILA_LATE_WAIT_WRITES=0) {:.1}, a blocking fence wait {:.1}; \
         {:.1} waits for memory values met by a flight's bottom-of-pipe write, {:.1} fence signals set behind flights",
        s[0],
        s[1],
        if s[1] > 0.0 { s[11] / s[1] } else { 0.0 },
        s[12] / 1000.0,
        s[WHY_SYNC],
        s[18],
        s[WHY_CARD_DONE],
        s[WHY_VALUE],
        s[WHY_STALE],
        s[WHY_READ],
        s[15],
        s[16],
        s[17],
        s[WHY_RUN],
        late_most(),
        s[WHY_MOST],
        s[WHY_WRITES],
        s[WHY_FENCE],
        s[13],
        s[14],
    );
    if send_free_first() {
        let f: Vec<f64> = FREE_FIRST.iter().map(|f| f.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::info!(
            "submissions cut in front of their first list that waits for flights, per frame (LEILA_SEND_FREE_FIRST=1): {:.1},              {:.1} lists sent in front of {:.1}",
            f[0],
            f[1],
            f[2]
        );
    }
    if cut_waiting_on() {
        tracing::info!("joined submissions cut before a part that waits for flights, per frame (LEILA_CUT_WAITING=1): {:.1}", s[19]);
    }
    {
        let w: Vec<f64> = LATE_WAITED.iter().map(|w| w.swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames).collect();
        tracing::info!(
            "of the waiting for the card in settles, per frame, by what settled: a synchronous submission or present {:.1} ms, \
             the card had run them {:.1}, a wait for a memory value {:.1}, title memory changed under shader writes {:.1}, \
             title memory read {:.1}, a step of ours {:.1}, lists in the air {:.1}, bottom-of-pipe writes {:.1}, a blocking fence wait {:.1}, \
             a reason with no place of its own: {:.1} and {:.1} (a wait that landed outside the WHY_ places above; \
             they were counted in the total but never named until now)",
            w[WHY_SYNC],
            w[WHY_CARD_DONE],
            w[WHY_VALUE],
            w[WHY_STALE],
            w[WHY_READ],
            w[WHY_RUN],
            w[WHY_MOST],
            w[WHY_WRITES],
            w[WHY_FENCE],
            w[0],
            w[1],
        );
        let reads: Vec<f64> = READ_WAITED.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames).collect();
        let named: f64 = reads.iter().sum();
        tracing::info!(
            "of the title memory read wait, per frame, by what was read: {} ({} in all, against {:.1} ms for why read)",
            READ_KINDS
                .iter()
                .zip(&reads)
                .map(|(name, ms)| format!("{name} {ms:.1} ms"))
                .collect::<Vec<_>>()
                .join(", "),
            format!("{named:.1} ms"),
            w[WHY_READ],
        );
    }
    if relay() {
        let r: Vec<f64> = RELAY_STATS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::info!(
            "the relay per frame (LEILA_RELAY=1): {:.1} flights landed in {:.1} landings by the thread that copies back, \
             beside the submitting thread; that thread waited {:.1} ms for the card with nothing to land and {:.1} ms for \
             fetches of card copies' pieces, and was {:.1} ms landing in all (the frame line's \"copying back\" is its time; \
             \"settles\" above are waits of other threads for it)",
            r[1],
            r[0],
            r[2] / 1000.0,
            r[3] / 1000.0,
            r[4] / 1000.0,
        );
        let idle = RELAY_IDLE_WAITS.load(Ordering::Relaxed);
        if idle > 0 {
            tracing::info!("waits for landings given up with nothing left to land: {idle} since the start");
        }
        if land_capture() {
            let c: Vec<f64> = CAPTURE_STATS.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
            tracing::info!(
                "pieces captured by the compares per frame (LEILA_LAND_CAPTURE=1): {:.1} merged without a fetch, {:.1} MB; \
                 {:.1} found differing by a plan with slots and fetched all the same",
                c[0],
                c[1] / 1e6,
                c[2],
            );
        }
        if send::own() {
            let private_mib = crate::shadow::PRIVATE_CPU_BYTES.load(Ordering::Relaxed) >> 20;
            if private_mib != 0 {
                tracing::info!(private_mib, "CPU mirrors in pageable process memory");
            }
            let file_mib = crate::shadow::FILE_CPU_BYTES.load(Ordering::Relaxed) >> 20;
            if file_mib != 0 {
                tracing::info!(file_mib, "CPU mirrors in temporary file-backed memory");
            }
            let t: Vec<f64> = send::STATS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
            tracing::info!(
                "bytes of submissions' own sent up per frame (LEILA_SEND_OWN): {:.1} MB in {:.0} runs, {:.0} words in scatters; {:.2} ms \
                 taking them out of the CPU sides",
                t[0] / (1 << 20) as f64,
                t[1],
                t[2],
                t[3] / 1000.0,
            );
        }
        let t: Vec<f64> = torn::STATS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        if t[0] > 0.0 {
            tracing::info!(
                "fetched pieces checked per frame (LEILA_FETCH_CHECK): {:.1}, of which {:.2} were not what their flight ended                  with (caught while a later flight was at them, or title bytes went up meanwhile); {:.2} were found whole when                  fetched again",
                t[0],
                t[1],
                t[2],
            );
        }
    }
    crate::land::log(frames);
    crate::readwatch::log(frames);
    if place::on() {
        let t: Vec<f64> = place::STATS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        let constants = place::CONSTANTS.swap(0, Ordering::Relaxed) as f64 / frames;
        tracing::info!(
            "title buffer copies at their place in the lists, per frame (LEILA_COPIES_IN_PLACE): {:.1} of {:.1} KB, {:.1} of them out \
             of what shaders wrote; {:.2} copies into textures out of what shaders wrote; {:.1} constants read in place; {:.2} fills \
             that took a copy's bytes (LEILA_FORWARD_PLACED={})",
            t[0],
            t[1] / 1024.0,
            t[2],
            t[3],
            constants,
            t[4],
            u8::from(place::forward_on()),
        );
    }
    place::log_narrow(frames);
    card_steps::log(frames);
    crate::barstat::log(frames);
    crate::port::log(frames);
    crate::port_cbv::log(frames);
    card_copy::log(frames);
    crate::picked::log(frames);
    #[cfg(feature = "diagnostics")]
    log_blame(frames);
    #[cfg(feature = "diagnostics")]
    fill_wait::log(frames);
    if late_exact() {
        let [pages, runs, bytes] = crate::shadow::merged_stats().map(|n| n as f64 / frames);
        tracing::info!(
            "title bytes put in under flights' shader writes per frame (LEILA_LATE_WAIT=2): {pages:.0} pages looked at, \
             {runs:.0} changed runs, {:.2} MB",
            bytes / (1 << 20) as f64
        );
    }
}

pub(crate) mod aside;
mod frame_log;
pub(crate) mod awake;
#[cfg(test)]
mod bus;
pub(crate) mod card_copy;
mod card_steps;
#[cfg(feature = "diagnostics")]
mod fill_wait;
pub(crate) mod heap_order;
#[cfg(feature = "diagnostics")]
pub(crate) mod indirects;
mod font;
mod lazy;
#[cfg(test)]
mod membench;
pub(crate) mod gaps;
mod hdr;
pub use hdr::hdr_display_info;
pub(crate) use hdr::{hdr_active, paper_white, set_plane_color_space};
mod menu;
pub use menu::{settings_pad_capture, settings_pad_key};
mod splash;
pub(crate) mod leila;
pub(crate) mod music;
pub(crate) mod aurora;
mod pace;
mod low_commit;
mod panel;
mod overlay;
mod specs;
pub(crate) mod place;
mod pacing;
mod smooth;
#[cfg(any(test, feature = "diagnostics"))]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
mod flicker;
mod recycle;
mod reserve;

fn recycled(
    kind: recycle::Kind,
    size: u64,
    make: impl FnOnce(u64) -> Option<(ID3D12Resource, *mut u8)>,
) -> Option<(ID3D12Resource, *mut u8)> {
    let Some(class) = recycle::class(size).filter(|_| recycle::on()) else {
        return make(size);
    };
    if let Some(taken) = recycle::take(kind, class) {
        return Some(taken);
    }
    let (buffer, data) = make(class)?;
    recycle::keep(kind, class, &buffer, data);
    Some((buffer, data))
}
mod send;
pub(crate) mod split2;
pub(crate) use send::{goes_as_words, own as own_sends, words_under};
#[cfg(feature = "diagnostics")]
pub(crate) mod spans;
pub(crate) mod sweeper;
mod torn;
#[cfg(feature = "diagnostics")]
mod traffic;
pub(crate) mod two_queues;
pub(crate) mod upcheck;
mod uav_pool;
mod upq;
pub(crate) mod watch_pipe;
#[cfg(feature = "diagnostics")]
mod stamps;
#[cfg(feature = "diagnostics")]
pub(crate) use stamps::{timeline_ready, timeline_restart, timeline_stamps};

#[cfg(test)]
mod late_tests {
    use super::{continues, helper_handles_landing, join_ranges, touches};

    #[test]
    fn helper_handles_landing_requires_relay_and_live_helper_unless_split() {
        assert!(helper_handles_landing(true, false, false, false));
        assert!(helper_handles_landing(false, true, true, true));
        assert!(!helper_handles_landing(false, true, true, false));
        assert!(!helper_handles_landing(false, true, false, true));
        assert!(!helper_handles_landing(false, false, true, true));
    }

    #[test]
    fn joining_flight_ranges_reuses_storage_and_keeps_covering_later_ranges() {
        let mut ranges = Vec::with_capacity(16);
        ranges.extend([(10, 40), (60, 70), (80, 110)]);
        let storage = ranges.as_ptr();
        join_ranges(&mut ranges, [(35, 64), (86, 90), (40, 42), (69, 80), (0, 0), (100, 90), (120, 130)]);
        assert_eq!(ranges, [(10, 110), (120, 130)]);
        assert_eq!(ranges.as_ptr(), storage);
    }

    #[test]
    fn only_pending_refreshes_of_the_same_copy_join_across_lists() {
        use super::{Step, pending_refresh_spans};
        use crate::shadow::Shadow;
        use std::sync::Arc;

        let Some(host) = super::host() else { return };
        let first = host.new_list().unwrap();
        let second = host.new_list().unwrap();
        let start = 0x1_0000_0000;
        let a = Shadow::unbacked(start, std::ptr::null_mut(), 4096, true);
        let b = Shadow::unbacked(start, std::ptr::null_mut(), 4096, true);
        let clean = Shadow::unbacked(start, std::ptr::null_mut(), 4096, true);
        let start = start as usize;
        a.writing(start, 256);
        b.writing(start, 256);
        first.deferred().copies.extend([
            Step::Refresh(clean.clone(), start, 256),
            Step::Refresh(b.clone(), start + 32, 16),
            Step::Refresh(a.clone(), start + 96, 32),
        ]);
        second.deferred().copies.extend([
            Step::Refresh(a.clone(), start + 8, 16),
            Step::Refresh(clean, start, 4096),
            Step::Refresh(b.clone(), start + 64, 8),
        ]);
        let spans = pending_refresh_spans(&[&first, &second]);
        assert_eq!(spans.len(), 2);
        assert!(Arc::ptr_eq(&spans[0].0, &b));
        assert_eq!((spans[0].1, spans[0].2), (start + 32, start + 72));
        assert!(Arc::ptr_eq(&spans[1].0, &a));
        assert_eq!((spans[1].1, spans[1].2), (start + 8, start + 128));
    }

    #[test]
    fn copies_join_only_end_to_end_and_apart() {
        assert!(continues((1000, 5000, 16), (1016, 5016, 32)));
        assert!(continues((5000, 1000, 16), (5016, 1016, 32)));
        assert!(!continues((1000, 5000, 16), (1020, 5016, 32)));
        assert!(!continues((1000, 5000, 16), (1016, 5020, 32)));
        assert!(!continues((1000, 5000, 16), (1000, 5000, 16)));
        assert!(!continues((1000, 1016, 16), (1016, 1032, 16)));
        assert!(!continues((1016, 1000, 16), (1032, 1016, 16)));
        assert!(continues((1000, 1032, 16), (1016, 1048, 16)));
        assert!(!continues((usize::MAX - 8, 0, 8), (0, 8, 8)));
    }

    #[test]
    fn ranges_touch_where_they_overlap() {
        let mut ranges = Vec::new();
        join_ranges(&mut ranges, [(40, 50), (10, 20), (20, 25), (45, 60), (7, 7)]);
        assert_eq!(ranges, [(10, 25), (40, 60)]);
        join_ranges(&mut ranges, [(25, 40)]);
        assert_eq!(ranges, [(10, 60)]);
        let ranges = [(10usize, 25usize), (40, 60), (100, 101)];
        for (from, to, hit) in [
            (0, 10, false),
            (0, 11, true),
            (24, 25, true),
            (25, 40, false),
            (25, 41, true),
            (59, 200, true),
            (60, 100, false),
            (100, 101, true),
            (101, 500, false),
            (30, 30, false),
            (50, 50, false),
        ] {
            assert_eq!(touches(&ranges, from, to), hit, "{from}..{to}");
        }
        assert!(!touches(&[], 0, usize::MAX));
    }
}

fn join_copies() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_JOIN_COPIES").is_some_and(|v| v == "1"))
}

static COPIES_JOINED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn continues(last: (usize, usize, usize), next: (usize, usize, usize)) -> bool {
    let ((d, s, n), (dst, src, len)) = (last, next);
    let Some(all) = n.checked_add(len) else {
        return false;
    };
    d.checked_add(n) == Some(dst)
        && s.checked_add(n) == Some(src)
        && (d.checked_add(all).is_some_and(|end| end <= s) || s.checked_add(all).is_some_and(|end| end <= d))
}

fn declare_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_DECLARE_ONCE").map_or(true, |v| v != "0"))
}

fn cbv_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_CBV_ONCE"))
}

#[derive(Default)]
struct DeclaredScratch {
    places: ByCopy<usize>,
    seen: std::collections::HashSet<(usize, usize, usize), std::hash::BuildHasherDefault<AddressHash>>,
}

thread_local! {
    static SPARE_DECLARED: std::cell::Cell<Option<DeclaredScratch>> = const { std::cell::Cell::new(None) };
}

fn declared_writes(runs: &[&HostList]) -> Vec<Declared> {
    let mut back: Vec<Declared> = Vec::new();
    let mut scratch = SPARE_DECLARED.take().unwrap_or_default();
    for list in runs {
        for step in &list.deferred().copies {
            if let Step::GpuWrite(shadow, address, len) = step {
                let key = std::sync::Arc::as_ptr(shadow) as usize;
                if !scratch.seen.insert((key, *address, *len)) {
                    continue;
                }
                let i = *scratch.places.entry(key).or_insert_with(|| {
                    back.push((shadow.clone(), Vec::new()));
                    back.len() - 1
                });
                back[i].1.push((*address, *address + *len));
            }
        }
    }
    scratch.places.clear();
    scratch.seen.clear();
    SPARE_DECLARED.set(Some(scratch));
    back
}

pub(crate) fn walls_trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WALLS_TRACE").is_some_and(|v| v == "1" || v == "2"))
}

fn read_backs(list: &HostList) {
    for back in &list.deferred().texture_backs {
        crate::texback::land(back);
    }
    for (buffer, at, shape) in &list.deferred().backs {
        let crate::resource::ReadbackRows { row, rows, depth, pitch, slice_pitch } = *shape;
        let stride = row.next_multiple_of(256);
        let needed = (rows * depth - 1) * stride + row;
        if needed > buffer.capacity() as usize {
            continue;
        }
        let from = buffer.data();
        unsafe {
            for slice in 0..depth {
                for line in 0..rows {
                    let source = from.add((slice * rows + line) * stride);
                    let destination = (*at as *mut u8).add(slice * slice_pitch + line * pitch);
                    std::ptr::copy_nonoverlapping(source, destination, row);
                }
            }
            if crate::clobber::on() && depth == 1 && rows == 1 && (4..=96).contains(&row) {
                let mut values = [0f32; 24];
                std::ptr::copy_nonoverlapping(from, values.as_mut_ptr().cast::<u8>(), row & !3);
                crate::clobber::read_back(*at, &values[..row / 4]);
            }
            if walls_trace() && depth == 1 && rows == 1 && row <= 96 {
                let mut values = [0f32; 24];
                std::ptr::copy_nonoverlapping(from, values.as_mut_ptr().cast::<u8>(), row & !3);
                tracing::info!(
                    frame = crate::frame::current(),
                    to = format_args!("{:#x}", *at),
                    bytes = row,
                    values = ?&values[..row / 4],
                    "walls trace: a read-back lands in title memory"
                );
            }
        }
    }
}

fn hand_back(back: &[Declared]) {
    if crate::shadow::wide_back() {
        let mut work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
        for (shadow, declared) in back {
            if shadow.carded() {
                continue;
            }
            let mut sorted = declared.clone();
            sorted.sort_unstable();
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for (from, to) in sorted {
                match spans.last_mut() {
                    Some(last) if from <= last.1 => last.1 = last.1.max(to),
                    _ => spans.push((from, to)),
                }
            }
            work.extend(spans.into_iter().map(|(from, to)| (shadow.clone(), from, to)));
        }
        #[cfg(feature = "diagnostics")]
        let scanning = std::time::Instant::now();
        let found = crate::shadow::find_all(&work);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackScanUs, scanning.elapsed().as_micros() as u64);
        for ((shadow, from, to), found) in work.iter().zip(found) {
            let written = shadow.copy_back_with(*from, to - from, Some(found));
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(*from, to - from, written);
        }
        for (shadow, declared) in back {
            shadow.copy_back_done(declared);
        }
        return;
    }
    for (shadow, declared) in back {
        if shadow.carded() {
            shadow.copy_back_done(declared);
            continue;
        }
        let mut sorted = declared.clone();
        sorted.sort_unstable();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for (from, to) in sorted {
            match spans.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => spans.push((from, to)),
            }
        }
        for (from, to) in spans {
            let written = shadow.copy_back(from, to - from);
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(from, to - from, written);
        }
        shadow.copy_back_done(declared);
    }
}

impl Host {
    pub(crate) fn mesh_shaders(&self) -> bool {
        static MESH: OnceLock<bool> = OnceLock::new();
        *MESH.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
            let mut model = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: D3D_SHADER_MODEL_6_6,
            };
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS7,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
                    && self
                        .device
                        .CheckFeatureSupport(
                            D3D12_FEATURE_SHADER_MODEL,
                            (&raw mut model).cast(),
                            size_of_val(&model) as u32,
                        )
                        .is_ok()
            };
            let mesh = ok
                && options.MeshShaderTier != D3D12_MESH_SHADER_TIER_NOT_SUPPORTED
                && model.HighestShaderModel.0 >= D3D_SHADER_MODEL_6_6.0;
            tracing::info!(mesh, "host mesh shader support");
            mesh
        })
    }

    pub(crate) fn depth_bounds(&self) -> bool {
        static BOUNDS: OnceLock<bool> = OnceLock::new();
        *BOUNDS.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS2::default();
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS2,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
            };
            let supported = ok && options.DepthBoundsTestSupported.as_bool();
            tracing::info!(supported, "host depth bounds support");
            supported
        })
    }

    pub(crate) fn new_list(&self) -> windows::core::Result<HostList> {
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let before = private_bytes();
        let list = self.make_list();
        LISTS[0].fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        LISTS[2].fetch_add(private_bytes().wrapping_sub(before), Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, add};
            add(C::HostLists, 1);
            add(C::HostListNs, started.elapsed().as_nanos() as u64);
        }
        list
    }

    fn make_prelude(&self) -> Option<Prelude> {
        let made: windows::core::Result<Prelude> = unsafe {
            (|| {
                let allocator: ID3D12CommandAllocator =
                    self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                let list: ID3D12GraphicsCommandList =
                    self.device
                        .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                list.Close()?;
                Ok((allocator, list))
            })()
        };
        LISTS[1].fetch_add(1, Ordering::Relaxed);
        match made {
            Ok(prelude) => {
                PRELUDES_ALIVE.fetch_add(1, Ordering::Relaxed);
                Some(prelude)
            }
            Err(e) => {
                tracing::warn!(error = %e, "no host list for a prelude");
                None
            }
        }
    }

    fn make_list(&self) -> windows::core::Result<HostList> {
        unsafe {
            let allocator: ID3D12CommandAllocator = self
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocator,
                None,
            )?;
            let prelude = Mutex::new(None);
            if !lazy_prelude() {
                *prelude.lock().unwrap_or_else(|e| e.into_inner()) = self.make_prelude().map(|p| (p, now_ms()));
            }
            #[cfg(feature = "diagnostics")]
            let notes = std::sync::Arc::<Mutex<Vec<Note>>>::default();
            let pipelines = std::sync::Arc::<Mutex<std::collections::BTreeSet<String>>>::default();
            #[cfg(feature = "diagnostics")]
            let indirects = indirects::Shared::default();
            #[cfg(feature = "diagnostics")]
            if dred_on() || dred_light() {
                static NUMBER: AtomicU32 = AtomicU32::new(0);
                let number = NUMBER.fetch_add(1, Ordering::Relaxed);
                name(&list, || format!("leila host list {number}"));
                let mut all = LIST_NOTES.lock().unwrap_or_else(|e| e.into_inner());
                if number.is_multiple_of(256) {
                    all.retain(|_, l| l.0.strong_count() > 0);
                }
                all.insert(
                    number,
                    (
                        std::sync::Arc::downgrade(&notes),
                        std::sync::Arc::downgrade(&pipelines),
                        std::sync::Arc::downgrade(&indirects),
                    ),
                );
            }
            let meter = crate::cardmeter::begin(&list, crate::cardmeter::Kind::Lists).raw();
            Ok(HostList {
                allocator: Mutex::new((allocator, now_ms())),
                list7: list.cast::<ID3D12GraphicsCommandList7>().ok(),
                list,
                deferred: Mutex::default(),
                scratch: Mutex::default(),
                shared_scratch: Mutex::new(Scratch::shared()),
                states: Mutex::default(),
                twins: Mutex::default(),
                alias_tracker: Mutex::new(
                    crate::alias_rt::ListAliasTracker::new(crate::alias_rt::strict())
                        .with_reads(crate::alias_rt::strict() || crate::alias_rt::check() != 0),
                ),
                activations: Mutex::default(),
                has_prelude_uploads: std::sync::atomic::AtomicBool::new(false),
                has_twins: std::sync::atomic::AtomicBool::new(false),
                prelude,
                pipelines,
                #[cfg(feature = "diagnostics")]
                indirects,
                budget: OnceLock::new(),
                card_budget: OnceLock::new(),
                queries: Mutex::default(),
                query_readback: OnceLock::new(),
                indirect_args: Mutex::default(),
                batch_args: Mutex::default(),
                coming: Mutex::default(),
                epoch: std::sync::atomic::AtomicU64::new(next_epoch()),
                title_calls: std::sync::atomic::AtomicU64::new(0),
                twin_seq: std::sync::atomic::AtomicU64::new(0),
                indirect_run: Mutex::default(),
                holding: std::sync::atomic::AtomicBool::new(false),
                has_placed: std::sync::atomic::AtomicBool::new(false),
                upscale: std::sync::atomic::AtomicU64::new(0),
                hudless: std::sync::atomic::AtomicU64::new(0),
                left_open: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
                mesh_bound: std::sync::atomic::AtomicBool::new(false),
                rests: std::sync::atomic::AtomicU64::new(0),
                _alive: Counted::new(),
                meter: AtomicU32::new(meter),
                pipeline_meter: AtomicU32::new(u32::MAX),
                pipeline_cmds: AtomicU32::new(0),
                #[cfg(feature = "diagnostics")]
                notes,
                #[cfg(feature = "diagnostics")]
                stamps: OnceLock::new(),
            })
        }
    }

    fn card_clock(&self) -> Option<&'static CardClock> {
        static CLOCK: OnceLock<Option<CardClock>> = OnceLock::new();
        static WATCH: std::sync::Once = std::sync::Once::new();
        let clock = CLOCK
            .get_or_init(|| {
                let fence = unsafe { self.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
                Some(CardClock {
                    fence,
                    state: Mutex::new((0, None)),
                    sent: std::sync::Condvar::new(),
                })
            })
            .as_ref()?;
        WATCH.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("leila-card-clock".into()).spawn(move || card_clock_watch(clock)) {
                tracing::warn!(error = %e, "no thread for the card's clock: the frame line's idle times stay 0");
            }
        });
        Some(clock)
    }

    fn card_sent(&self) {
        let Some(clock) = self.card_clock() else {
            return;
        };
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        state.0 += 1;
        let target = state.0;
        let _ = unsafe { self.queue.Signal(&clock.fence, target) };
        if let Some((since, worked_then)) = state.1.take() {
            if crate::bench::on() {
                IDLE_SINCE_US.store(0, Ordering::Relaxed);
            }
            gaps::change(gaps::Change::Empty(false));
            crate::timeline::point("queue empty interval ends", target);
            CARD_CLOCK_US[0].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
            CARD_CLOCK_US[1].fetch_add(worked().saturating_sub(worked_then), Ordering::Relaxed);
        }
        drop(state);
        clock.sent.notify_one();
    }

    pub(crate) fn card_ready(&self) -> bool {
        static READY: OnceLock<Option<()>> = OnceLock::new();
        static ASKED: std::sync::Once = std::sync::Once::new();
        made_aside(&READY, &ASKED, "leila-card-compare", || match host()?.make_card_work() {
            Ok((shared, work)) => {
                let _ = CARD_SHARED.set(shared);
                *CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()) = Some(work);
                Some(())
            }
            Err(e) => {
                tracing::warn!(error = %e, "no host copies in the card's memory: the compare could not be made");
                None
            }
        })
        .is_some()
    }

    fn make_card_work(&self) -> windows::core::Result<(CardShared, CardWork)> {
        let code = crate::hlsl::compile_for("card compare", CARD_COMPARE, "main", "cs_5_1")?;
        let batch_code = crate::hlsl::compile_for("card compare batch", CARD_COMPARE_BATCH, "main", "cs_5_1")?;
        let list = || self.make_prelude().ok_or_else(windows::core::Error::empty);
        const RESULTS: u64 = 1 << 20;
        const JOBS: u64 = RESULTS * 2;
        let (differs, data) = self.shared_buffer(RESULTS).ok_or_else(windows::core::Error::empty)?;
        name(&differs, || "card compare results".into());
        let (jobs, jobs_data) = self.upload_buffer_own(JOBS).ok_or_else(windows::core::Error::empty)?;
        name(&jobs, || "card compare batch jobs".into());
        let slots_bytes = RESULTS + u64::from(CAPTURE_COUNTERS) * 4;
        let (slots, slots_data) = self.shared_buffer(slots_bytes).ok_or_else(windows::core::Error::empty)?;
        name(&slots, || "card compare capture slots".into());
        let capture = land_capture()
            .then(|| {
                let bytes = land_capture_bytes() / CAPTURE_SLOT * CAPTURE_SLOT;
                let made = self.shared_buffer(bytes);
                if made.is_none() {
                    tracing::warn!(bytes, "no memory for the compare's capture (LEILA_LAND_CAPTURE): pieces are fetched as before");
                }
                made.map(|(buffer, data)| {
                    name(&buffer, || "card compare capture".into());
                    (buffer, data as usize, bytes)
                })
            })
            .flatten();
        unsafe {
            let bytes = code.as_slice();
            let root: ID3D12RootSignature = self.device.CreateRootSignature(0, bytes)?;
            let pso: ID3D12PipelineState = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: bytes.as_ptr().cast(),
                    BytecodeLength: bytes.len(),
                },
                ..Default::default()
            })?;
            let batch_bytes = batch_code.as_slice();
            let batch_root: ID3D12RootSignature = self.device.CreateRootSignature(0, batch_bytes)?;
            let batch_pso: ID3D12PipelineState = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&batch_root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: batch_bytes.as_ptr().cast(),
                    BytecodeLength: batch_bytes.len(),
                },
                ..Default::default()
            })?;
            #[cfg(feature = "diagnostics")]
            name(&pso, || crate::replay::play::COMPARE.into());
            #[cfg(feature = "diagnostics")]
            name(&batch_pso, || crate::replay::play::COMPARE_BATCH.into());
            Ok((
                CardShared {
                    root,
                    pso,
                    batch_root,
                    batch_pso,
                    jobs: (jobs, jobs_data as usize, JOBS),
                    differs: (differs, data as usize, RESULTS),
                    slots: (slots, slots_data as usize, slots_bytes),
                    capture,
                },
                CardWork {
                    sync: vec![list()?],
                    check: vec![list()?],
                    fetch: list()?,
                    fetched: None,
                    fetched_large_at: 0,
                    jobs_taken: 0,
                    taken: 0,
                    out: 0,
                    ring: CaptureRing::default(),
                    counter: 0,
                },
            ))
        }
    }

    fn card_before(&self, declared: &[Declared], picked: &crate::picked::Ranges, flown: bool) -> Option<CardPlan> {
        if !crate::shadow::cards() {
            return None;
        }
        let mut order = relay().then(|| QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
        let card_declared = if crate::picked::lands() && !picked.written.is_empty() {
            let owned: Vec<Declared> = declared.iter().filter(|(shadow, _)| shadow.carded()).cloned().collect();
            CardDeclared::Owned(crate::picked::with(owned, &picked.written))
        } else {
            CardDeclared::Borrowed(declared)
        };
        let looked = CardLooked::Borrowed(&picked.looked);
        let take = self.card_take_prepared(card_declared, looked, order.as_deref_mut())?;
        self.card_record(take, order, flown)
    }

    fn card_take(&self, declared: &[Declared], picked: &crate::picked::Ranges, order: Option<&mut u64>) -> Option<CardTake<'static>> {
        if !crate::shadow::cards() {
            return None;
        }
        let owned: Vec<Declared> = declared.iter().filter(|(shadow, _)| shadow.carded()).cloned().collect();
        let owned = if crate::picked::lands() && !picked.written.is_empty() {
            crate::picked::with(owned, &picked.written)
        } else {
            owned
        };
        let card_declared = CardDeclared::Owned(owned);
        let looked = if picked.looked.is_empty() {
            CardLooked::Owned(Vec::new())
        } else {
            CardLooked::Owned(
                CardLooked::Borrowed(&picked.looked).iter(&card_declared).cloned().collect(),
            )
        };
        self.card_take_prepared(card_declared, looked, order)
    }

    fn card_take_prepared<'a>(
        &self,
        declared: CardDeclared<'a>,
        looked: CardLooked<'a>,
        order: Option<&mut u64>,
    ) -> Option<CardTake<'a>> {
        use std::sync::Arc;
        let sent_as = match order {
            Some(order) => {
                *order += 1;
                *order
            }
            None => 0,
        };
        let gathering = crate::timeline::span("copies in the card's memory: what changed");
        let (mut dirty, pages) = crate::shadow::card_dirty(sent_as);
        gathering.end();
        if declared.is_empty() && dirty.is_empty() && looked.is_empty(&declared) {
            return None;
        }
        if !self.card_ready() {
            return None;
        }
        let mut whole: Vec<Arc<crate::shadow::Shadow>> = Vec::new();
        let mut in_dirty: Option<AddressSet> = None;
        for shadow in declared.iter().map(|d| &d.0).chain(looked.iter(&declared).map(|l| &l.0)) {
            if shadow.card_make_before(|size| {
                let bytes = crate::shadow::card_hash_bytes(size);
                if crate::pack::on()
                    && let Some(slot) = crate::pack::BEFORE.take(self, bytes)
                {
                    return Some(crate::shadow::BeforeSide::Packed(slot));
                }
                let before = self.uav_buffer(bytes)?;
                name(&before, || "title buffer on the card, hashes of its pieces".into());
                crate::cardledger::retag(&before, crate::cardledger::Kind::BeforeTwin);
                Some(crate::shadow::BeforeSide::Own(before))
            }) {
                whole.push(shadow.clone());
                let set = in_dirty.get_or_insert_with(|| dirty.iter().map(|(s, _)| Arc::as_ptr(s) as usize).collect());
                if set.insert(Arc::as_ptr(shadow) as usize) {
                    dirty.push((shadow.clone(), Arc::new(Vec::new())));
                }
            }
        }
        let taking = crate::timeline::span("copies in the card's memory: taken");
        let own = if send::own() { send::take(self, &dirty) } else { None };
        taking.end();
        let befores = (split2::careful() || split2::check()).then(|| {
            let mut had: Vec<usize> = dirty
                .iter()
                .map(|(s, _)| s)
                .chain(declared.iter().map(|d| &d.0))
                .chain(looked.iter(&declared).map(|l| &l.0))
                .filter(|s| s.card_has_before())
                .map(|s| Arc::as_ptr(s) as usize)
                .collect();
            had.sort_unstable();
            had.dedup();
            had
        });
        let (sealed, sides) = if split2::check() {
            match &own {
                Some(own) => (own.seal(), None),
                None => {
                    let mut sides = Vec::new();
                    for (i, (shadow, ranges)) in dirty.iter().enumerate() {
                        for &(a, b) in ranges.iter() {
                            let mut bytes = vec![0u8; b - a];
                            unsafe { shadow.read_side(a, bytes.as_mut_ptr(), b - a) };
                            sides.push((i, a, bytes));
                        }
                    }
                    (None, Some(sides))
                }
            }
        } else {
            (None, None)
        };
        Some(CardTake {
            declared,
            looked,
            sent_as,
            dirty,
            whole,
            own,
            pages,
            befores,
            sealed,
            sides,
        })
    }

    fn card_record(&self, take: CardTake<'_>, order: Option<std::sync::MutexGuard<'_, u64>>, flown: bool) -> Option<CardPlan> {
        use std::sync::Arc;
        let CardTake {
            declared,
            looked,
            sent_as,
            dirty,
            whole,
            own,
            pages,
            befores,
            sealed,
            sides,
        } = take;
        let had = |shadow: &crate::shadow::Shadow| -> bool {
            let now = shadow.card_has_before();
            let Some(befores) = &befores else {
                return now;
            };
            let then = befores.binary_search(&(std::ptr::from_ref(shadow) as usize)).is_ok();
            if now != then {
                split2::add(split2::stat::BEFORES_LATE, 1);
            }
            if split2::careful() { then && now } else { now }
        };
        let shared = CARD_SHARED.get()?;
        let mut used: Vec<(bool, Prelude)> = Vec::new();
        let mut looks = None;
        let mut upload_slot = None;
        let mut out_counted = false;
        let mut fallback_uploads = Vec::new();
        if !dirty.is_empty() {
            let sync = CARD_WORK
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
                .and_then(|w| w.sync.pop())
                .or_else(|| self.make_prelude());
            let Some(sync) = sync else {
                fail(format_args!("no host list to bring host copies in the card's memory up to date"));
            };
            let _recording = crate::timeline::span("copies in the card's memory: the list");
            let (allocator, list) = &sync;
            let recorded = unsafe {
                (|| -> windows::core::Result<()> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    let timed = crate::cardmeter::begin(list, crate::cardmeter::Kind::Sync);
                    if upcheck::on() {
                        looks = upcheck::record(self, list, &dirty);
                    }
                    let mut sent = Vec::new();
                    let mut transitioned = AddressSet::default();
                    if let Some(own) = &own {
                        if upq::on() && looks.is_none() {
                            let (source, used) = own.source();
                            if upq::wants(used) {
                                upload_slot = upq::send(self, &self.queue, source, used);
                                if upload_slot.is_none() && used != 0 {
                                    upq::fallback();
                                }
                            }
                        }
                        own.record(self, list, &dirty, |shadow| looks.as_ref().is_some_and(|l| l.hold(shadow)),
                            upload_slot.as_ref().and_then(upq::Slot::bounce), |shadow| had(shadow));
                    }
                    for (dirty_at, (shadow, ranges)) in dirty.iter().enumerate() {
                        let Some((staging, before, _)) = shadow.card_sides() else {
                            continue;
                        };
                        let before = before.filter(|_| had(shadow));
                        if own.is_none() && !ranges.is_empty() {
                            if let Some(staging) = staging {
                                for &(a, b) in ranges.iter() {
                                    { let _m = crate::marks::copy(&*list, "ours: buffer refresh from staging"); list.CopyBufferRegion(&shadow.buffer, a as u64, staging, a as u64, (b - a) as u64); }
                                }
                            } else {
                                self.snapshot_private_ranges(list, &shadow.buffer, |a, to, n| {
                                    shadow.read_side(a, to, n);
                                    if let Some(sides) = &sides {
                                        let now = std::slice::from_raw_parts(to.cast_const(), n);
                                        split2::side_check(sides, dirty_at, shadow.span().0 as usize, a, now, sent_as);
                                    }
                                }, ranges, &mut fallback_uploads);
                            }
                        }
                        let bytes: u64 = ranges.iter().map(|&(a, b)| (b - a) as u64).sum();
                        crate::shadow::CARD_STATS[0].fetch_add(bytes, Ordering::Relaxed);
                        crate::shadow::CARD_STATS[1].fetch_add(ranges.len() as u64, Ordering::Relaxed);
                        #[cfg(feature = "diagnostics")]
                        traffic::moved(traffic::UP, shadow.span(), ranges.iter().copied());
                        if own.is_none() && before.is_some() && !ranges.is_empty() {
                            let raw = shadow.buffer.as_raw();
                            if transitioned.insert(raw as usize) {
                                sent.push(transition(
                                    &shadow.buffer,
                                    D3D12_RESOURCE_STATE_COPY_DEST,
                                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                                ));
                            }
                        }
                    }
                    for (shadow, plan) in &pages {
                        for copy in &plan.hot_copies {
                            list.CopyBufferRegion(&shadow.buffer, copy.dst, &copy.src, copy.src_offset, copy.len);
                        }
                    }
                    if !sent.is_empty() {
                        crate::barstat::rb(list, &sent);
                    }
                    let mut bound_batch: Option<bool> = None;
                    let batch_enabled = card_batch();
                    let differs_gpu = shared.differs.0.GetGPUVirtualAddress();
                    let jobs_gpu = shared.jobs.0.GetGPUVirtualAddress();
                    let jobs_cap = (shared.jobs.2 / 8) as u32;
                    let whole_set: AddressSet = whole.iter().map(|s| Arc::as_ptr(s) as usize).collect();
                    for (shadow, ranges) in &dirty {
                        let (Some(before_gpu), size) = (shadow.card_before_gpu().filter(|_| had(shadow)), shadow.card_hash_size()) else {
                            continue;
                        };
                        let joins = rehash_runs() || own.is_some();
                        let is_whole = whole_set.contains(&(Arc::as_ptr(shadow) as usize));
                        let runs: Vec<crate::shadow::CardSpan> = if is_whole {
                            vec![shadow.card_run(0, usize::MAX)]
                        } else if joins {
                            shadow.card_piece_runs(ranges)
                        } else {
                            ranges.iter().map(|&(a, b)| shadow.card_run(a, b)).collect()
                        };
                        let runs = if lazy::on(shadow) && !is_whole { lazy::hold_back(shadow, runs) } else { runs };
                        if runs.is_empty() {
                            continue;
                        }
                        let total_pieces_u64: u64 = runs.iter().map(|r| u64::from(r.pieces)).sum();
                        if total_pieces_u64 == 0 {
                            continue;
                        }
                        CARD_PASSES[1].fetch_add(total_pieces_u64, Ordering::Relaxed);
                        let batch_pieces = (batch_enabled && runs.len() > 1)
                            .then(|| u32::try_from(total_pieces_u64).ok())
                            .flatten()
                            .and_then(|t| Some((t, take_card_jobs(t, jobs_cap, &mut out_counted)?)));
                        if let Some((total_pieces, first_job)) = batch_pieces {
                            if bound_batch != Some(true) {
                                list.SetComputeRootSignature(&shared.batch_root);
                                list.SetPipelineState(&shared.batch_pso);
                                list.SetComputeRootShaderResourceView(2, jobs_gpu);
                                list.SetComputeRootUnorderedAccessView(4, differs_gpu);
                                bound_batch = Some(true);
                            }
                            list.SetComputeRootShaderResourceView(1, shadow.buffer_gpu());
                            list.SetComputeRootUnorderedAccessView(3, before_gpu);
                            let mut out = (shared.jobs.1 as *mut [u32; 2]).add(first_job as usize);
                            for run in &runs {
                                for p in 0..run.pieces {
                                    out.write([run.first + p, 0]);
                                    out = out.add(1);
                                }
                            }
                            let dispatches = card_batch_pass(list, runs[0].skew, size as u32, first_job, total_pieces, 0);
                            CARD_PASSES[0].fetch_add(dispatches, Ordering::Relaxed);
                        } else {
                            if bound_batch != Some(false) {
                                list.SetComputeRootSignature(&shared.root);
                                list.SetPipelineState(&shared.pso);
                                list.SetComputeRootUnorderedAccessView(3, differs_gpu);
                                shared.bind_capture(list);
                                bound_batch = Some(false);
                            }
                            list.SetComputeRootShaderResourceView(1, shadow.buffer_gpu());
                            list.SetComputeRootUnorderedAccessView(2, before_gpu);
                            CARD_PASSES[0].fetch_add(runs.len() as u64, Ordering::Relaxed);
                            for run in runs {
                                card_pass(list, &run, size as u32, 0, 0, [0; 3]);
                            }
                        }
                    }
                    crate::cardmeter::end(list, timed);
                    list.Close()?;
                    if let Some(own) = &own {
                        own.copied();
                        if let Some(sealed) = &sealed {
                            split2::add(split2::stat::CHECKED, 1);
                            if let Some((at, n)) = own.changed_since(sealed, &dirty) {
                                split2::mismatch(split2::stat::MISMATCH_SENDS, || match at {
                                    Some((i, offset)) => format!(
                                        "{n} bytes sent up (take {sent_as}) changed after the take; the first to the copy at {:#x}, title address {:#x}",
                                        dirty[i].0.span().0,
                                        dirty[i].0.span().0 as usize + offset
                                    ),
                                    None => format!("{n} bytes sent up (take {sent_as}) changed after the take"),
                                });
                            }
                        }
                    }
                    before_send(&self.queue);
                    for (shadow, plan) in &pages {
                        shadow.pages_map(&self.queue, &self.device, plan);
                    }
                    self.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                    Ok(())
                })()
            };
            if let Err(e) = recorded {
                fail(format_args!("host copies in the card's memory could not be brought up to date ({e})"));
            }
            used.push((false, sync));
        }
        drop(order);
        let mut plan = CardPlan {
            ranges: Vec::new(),
            check: None,
            _synced: dirty.into_iter().map(|(shadow, _)| shadow).collect(),
            lists: used,
            sent_as,
            looks,
            sends: own.map(send::Own::memory),
            _fallback_uploads: fallback_uploads,
            upload_slot,
            capture: None,
        };
        let mut scratch = CardRecordScratchGuard::take();
        for (shadow, ranges) in declared.iter() {
            if ranges.is_empty() {
                continue;
            }
            let twin = had(shadow);
            let lazy_copy = twin && lazy::on(shadow);
            let start = shadow.span().0 as usize;
            for &(from, to) in normalized_ranges(ranges, &mut scratch.0.ranges) {
                let Some(span) = shadow.card_span(from, to) else {
                    continue;
                };
                if lazy_copy {
                    for (i0, i1) in lazy::select(shadow, &span) {
                        let (lo, hi) = (shadow.card_piece(&span, i0).0, shadow.card_piece(&span, i1 - 1).1);
                        if lo >= hi {
                            continue;
                        }
                        let span = shadow.card_run(lo, hi);
                        scratch.0.prepared.push((shadow.clone(), start + lo, start + hi, span, true, false, true));
                    }
                    continue;
                }
                scratch.0.prepared.push((shadow.clone(), from, to, span, twin, false, false));
            }
        }
        if lazy::min().is_some() {
            let mut copies: Vec<&Arc<crate::shadow::Shadow>> = Vec::new();
            for shadow in declared.iter().map(|d| &d.0).chain(plan._synced.iter()) {
                if lazy::on(shadow)
                    && shadow.card_sides().is_some_and(|(_, before, _)| before.is_some())
                    && had(shadow)
                    && !copies.iter().any(|s| Arc::ptr_eq(s, shadow))
                {
                    copies.push(shadow);
                }
            }
            for shadow in copies {
                let start = shadow.span().0 as usize;
                for span in lazy::sweep(shadow) {
                    let (from, to) = (start + span.from as usize, start + span.to as usize);
                    scratch.0.prepared.push((shadow.clone(), from, to, span, true, false, true));
                }
            }
        }
        for (shadow, from, len) in looked.iter(&declared) {
            let twin = had(shadow);
            if twin && let Some(span) = shadow.card_span(*from, from + len) {
                scratch.0.prepared.push((shadow.clone(), *from, from + len, span, true, true, false));
            }
        }
        let check_prelude = {
            let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
            let work = work.as_mut()?;
            let mut at = work.taken;
            let mut any_compared = false;
            plan.ranges.reserve(scratch.0.prepared.len());
            for (shadow, from, to, span, twin, picked_range, lazy) in scratch.0.prepared.drain(..) {
                let fits = u64::from(at + span.pieces) * 4 <= shared.differs.2;
                if picked_range && !fits {
                    continue;
                }
                let compared = twin && fits;
                plan.ranges.push(CardRange {
                    shadow,
                    declared: (from, to),
                    span,
                    at,
                    compared,
                    picked: picked_range,
                    lazy,
                });
                if compared {
                    at += span.pieces;
                    any_compared = true;
                }
            }
            work.taken = at;
            if flown && any_compared && let Some((_, _, bytes)) = &shared.capture {
                let want: u32 = plan.ranges.iter().filter(|r| r.compared && !r.picked).map(|r| r.span.pieces).sum();
                let slots = (*bytes / CAPTURE_SLOT) as u32;
                if work.out < CAPTURE_COUNTERS
                    && let Some(run) = work.ring.take(want.min(slots / 8), slots)
                {
                    let counter = ((shared.differs.2 / 4) as u32 + work.counter) * 4;
                    work.counter = (work.counter + 1) % CAPTURE_COUNTERS;
                    unsafe { (shared.slots.1 as *mut u32).add(counter as usize / 4).write_volatile(0) };
                    plan.capture = Some((Capture { counter, base: run.0, limit: run.1 }, run));
                }
            }
            if !out_counted {
                work.out += 1;
                out_counted = true;
            }
            any_compared.then(|| work.check.pop())
        };
        if let Some(cached_check) = check_prelude {
            let Some(check) = cached_check.or_else(|| self.make_prelude()) else {
                fail(format_args!("no host list for the compare of host copies in the card's memory"));
            };
            let (allocator, list) = &check;
            let recorded = unsafe {
                (|| -> windows::core::Result<ID3D12CommandList> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    let timed = crate::cardmeter::begin(list, crate::cardmeter::Kind::Check);
                    let mut uav_targets: Vec<&ID3D12Resource> = Vec::new();
                    for r in &plan.ranges {
                        if !r.compared || r.span.pieces == 0 {
                            continue;
                        }
                        let Some((_, Some(before), _)) = r.shadow.card_sides() else {
                            continue;
                        };
                        uav_targets.push(&r.shadow.buffer);
                        uav_targets.push(before);
                    }
                    if !uav_targets.is_empty() {
                        uav_targets.push(&shared.differs.0);
                        let uav = scoped_uav_barriers(uav_targets);
                        crate::barstat::rb(list, &uav);
                    }
                    let differs_gpu = shared.differs.0.GetGPUVirtualAddress();
                    let capture = plan.capture.map(|(c, _)| c);
                    if card_batch() && capture.is_none() {
                        let batcher = &mut scratch.0.batcher;
                        for (idx, r) in plan.ranges.iter().enumerate() {
                            if !r.compared || r.span.pieces == 0 {
                                continue;
                            }
                            let (Some(before_gpu), size) = (r.shadow.card_before_gpu(), r.shadow.card_hash_size()) else {
                                continue;
                            };
                            let mode = if r.lazy || flown && !r.picked { 2 } else { 1 };
                            let key = CardBatchKey {
                                buf_gpu: r.shadow.buffer_gpu(),
                                before_gpu,
                                skew: r.span.skew,
                                size: size as u32,
                                mode,
                            };
                            batcher.push(key, idx, u64::from(r.span.pieces));
                        }
                        let jobs_gpu = shared.jobs.0.GetGPUVirtualAddress();
                        let jobs_cap = (shared.jobs.2 / 8) as u32;
                        let mut bound_batch: Option<bool> = None;
                        let mut last_bound = (0u64, 0u64);
                        for group in batcher.groups() {
                            let key = group.key;
                            let batch_pieces = (group.count > 1)
                                .then(|| u32::try_from(group.pieces).ok())
                                .flatten()
                                .and_then(|t| Some((t, take_card_jobs(t, jobs_cap, &mut out_counted)?)));
                            if let Some((total_pieces, first_job)) = batch_pieces {
                                if bound_batch != Some(true) {
                                    list.SetComputeRootSignature(&shared.batch_root);
                                    list.SetPipelineState(&shared.batch_pso);
                                    list.SetComputeRootShaderResourceView(2, jobs_gpu);
                                    list.SetComputeRootUnorderedAccessView(4, differs_gpu);
                                    bound_batch = Some(true);
                                    last_bound = (0, 0);
                                }
                                if last_bound != (key.buf_gpu, key.before_gpu) {
                                    list.SetComputeRootShaderResourceView(1, key.buf_gpu);
                                    list.SetComputeRootUnorderedAccessView(3, key.before_gpu);
                                    last_bound = (key.buf_gpu, key.before_gpu);
                                }
                                let mut out = (shared.jobs.1 as *mut [u32; 2]).add(first_job as usize);
                                for idx in batcher.iter_group(group) {
                                    let r = &plan.ranges[idx];
                                    for p in 0..r.span.pieces {
                                        out.write([r.span.first + p, (r.at + p) * 4]);
                                        out = out.add(1);
                                    }
                                }
                                let dispatches =
                                    card_batch_pass(list, key.skew, key.size, first_job, total_pieces, key.mode);
                                CARD_PASSES[2].fetch_add(dispatches, Ordering::Relaxed);
                            } else {
                                if bound_batch != Some(false) {
                                    list.SetComputeRootSignature(&shared.root);
                                    list.SetPipelineState(&shared.pso);
                                    list.SetComputeRootUnorderedAccessView(3, differs_gpu);
                                    shared.bind_capture(list);
                                    bound_batch = Some(false);
                                    last_bound = (0, 0);
                                }
                                if last_bound != (key.buf_gpu, key.before_gpu) {
                                    list.SetComputeRootShaderResourceView(1, key.buf_gpu);
                                    list.SetComputeRootUnorderedAccessView(2, key.before_gpu);
                                    last_bound = (key.buf_gpu, key.before_gpu);
                                }
                                for idx in batcher.iter_group(group) {
                                    let r = &plan.ranges[idx];
                                    card_pass(list, &r.span, key.size, r.at, key.mode, [0; 3]);
                                    CARD_PASSES[2].fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }
                    } else {
                        list.SetComputeRootSignature(&shared.root);
                        list.SetPipelineState(&shared.pso);
                        list.SetComputeRootUnorderedAccessView(3, differs_gpu);
                        shared.bind_capture(list);
                        let mut last_bound = (0u64, 0u64);
                        for r in plan.ranges.iter().filter(|r| r.compared) {
                            let (Some(before_gpu), size) = (r.shadow.card_before_gpu(), r.shadow.card_hash_size()) else {
                                continue;
                            };
                            let buf_gpu = r.shadow.buffer_gpu();
                            if last_bound != (buf_gpu, before_gpu) {
                                list.SetComputeRootShaderResourceView(1, buf_gpu);
                                list.SetComputeRootUnorderedAccessView(2, before_gpu);
                                last_bound = (buf_gpu, before_gpu);
                            }
                            let (mode, cap) = match (flown && !r.picked, capture) {
                                (true, Some(c)) => (6, c.constants()),
                                (true, None) => (2, [0; 3]),
                                (false, _) => (if r.lazy { 2 } else { 1 }, [0; 3]),
                            };
                            card_pass(list, &r.span, size as u32, r.at, mode, cap);
                            CARD_PASSES[2].fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    crate::cardmeter::end(list, timed);
                    list.Close()?;
                    list.cast()
                })()
            };
            match recorded {
                Ok(list) => plan.check = Some(list),
                Err(e) => fail(format_args!("the compare of host copies in the card's memory could not be recorded ({e})")),
            }
            plan.lists.push((true, check));
        }
        Some(plan)
    }

    unsafe fn snapshot_private_ranges(&self, list: &ID3D12GraphicsCommandList, destination: &ID3D12Resource,
        source: impl Fn(usize, *mut u8, usize), ranges: &[(usize, usize)], uploads: &mut Vec<ID3D12Resource>) {
        let bytes = ranges.iter().map(|&(a, b)| b - a).sum::<usize>();
        if let Some((upload, mapped)) = self.upload_buffer(bytes as u64) {
            let mut offset = 0;
            for &(a, b) in ranges {
                unsafe {
                    source(a, mapped.add(offset), b - a);
                    { let _m = crate::marks::copy(list, "ours: private ranges snapshot"); list.CopyBufferRegion(destination, a as u64, &upload, offset as u64, (b - a) as u64); }
                }
                offset += b - a;
            }
            uploads.push(upload);
            return;
        }
        SNAPSHOT_PIECEWISE.fetch_add(1, Ordering::Relaxed);
        tracing::warn!(bytes, piece = SNAPSHOT_PIECE, "a snapshot refused whole for want of memory goes in pieces");
        let mut pieces: Vec<(usize, usize)> = Vec::new();
        for &(a, b) in ranges {
            let mut at = a;
            while at < b {
                let end = b.min(at + SNAPSHOT_PIECE);
                pieces.push((at, end));
                at = end;
            }
        }
        let mut i = 0;
        while i < pieces.len() {
            let mut j = i;
            let mut size = 0;
            while j < pieces.len() && size + (pieces[j].1 - pieces[j].0) <= SNAPSHOT_PIECE {
                size += pieces[j].1 - pieces[j].0;
                j += 1;
            }
            let (upload, mapped) = self.upload_buffer(size as u64).unwrap_or_else(|| {
                fail(format_args!("could not snapshot {bytes} dirty bytes from a private CPU mirror (a piece of {size} refused)"))
            });
            let mut offset = 0;
            for &(a, b) in &pieces[i..j] {
                unsafe {
                    source(a, mapped.add(offset), b - a);
                    { let _m = crate::marks::copy(list, "ours: private ranges snapshot"); list.CopyBufferRegion(destination, a as u64, &upload, offset as u64, (b - a) as u64); }
                }
                offset += b - a;
            }
            uploads.push(upload);
            i = j;
        }
    }

    fn card_results_low(&self) -> bool {
        let Some(shared) = CARD_SHARED.get() else {
            return false;
        };
        CARD_WORK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|work| u64::from(work.taken) * 8 > shared.differs.2)
    }

    fn card_done(&self, plan: CardPlan) {
        if let Some(slot) = plan.upload_slot {
            upq::give_back(slot);
        }
        if let Some(looks) = plan.looks {
            looks.read();
        }
        if let Some(memory) = plan.sends {
            send::give_back(memory);
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        for (check, list) in plan.lists {
            if check { work.check.push(list) } else { work.sync.push(list) }
        }
        if let Some((_, run)) = plan.capture {
            work.ring.give_back(run);
        }
        work.out = work.out.saturating_sub(1);
        if !relay() || work.out == 0 {
            work.taken = 0;
            work.jobs_taken = 0;
        }
    }

    fn relay_copying(&self) -> Option<&(Prelude, ID3D12CommandQueue)> {
        self.relay_copying
            .get_or_init(|| {
                let made = unsafe {
                    (|| -> windows::core::Result<(Prelude, ID3D12CommandQueue)> {
                        let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
                        let list: ID3D12GraphicsCommandList =
                            self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
                        list.Close()?;
                        let queue: ID3D12CommandQueue = self.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                            Type: D3D12_COMMAND_LIST_TYPE_COPY,
                            Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                            ..Default::default()
                        })?;
                        Ok(((allocator, list), queue))
                    })()
                };
                made.inspect_err(|e| {
                    tracing::warn!(error = %e, "no copy queue: what shaders wrote to the card's memory is fetched on the drawing queue");
                })
                .ok()
            })
            .as_ref()
    }

    fn make_relay_fetch(&self) -> Option<RelayFetch> {
        let copying = if relay_copy() { self.relay_copying() } else { None };
        let (list, queue) = match copying {
            Some((list, queue)) => (list.clone(), Some(queue.clone())),
            None => (self.make_prelude()?, None),
        };
        unsafe {
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
            let event = CreateEventW(None, false, false, None).ok()?;
            Some(RelayFetch {
                list,
                queue,
                fence,
                event,
                sent: 0,
                buffer: None,
                buffer_large_at: 0,
                suspects: torn::Suspects::default(),
                had: crate::land::Had::default(),
            })
        }
    }

    fn resize_fetch(
        &self,
        buffer: &mut Option<(ID3D12Resource, usize, u64)>,
        large_at: &mut u64,
        needed: u64,
    ) {
        let now = now_ms();
        let capacity = buffer.as_ref().map_or(0, |b| b.2);
        let wanted = needed.next_multiple_of(16 << 20);
        let grow = needed > capacity;
        if wanted >= capacity {
            *large_at = now;
        }
        let shrink = idle_reclaim() && crate::residency::pressured()
            && wanted < capacity && now.saturating_sub(*large_at) >= 2_000;
        if grow || shrink {
            if wanted == 0 {
                *buffer = None;
            } else if grow {
                *buffer = None;
                *buffer = self.fetch_buffer(needed);
            } else if let Some(replacement) = self.shared_buffer(wanted).map(|(b, p)| {
                crate::cardledger::shared_use(&b, crate::cardledger::Use::Fetch);
                (b, p as usize, wanted)
            }) {
                *buffer = Some(replacement);
            }
            *large_at = now;
        }
    }

    fn land_captured(&self, taken: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, usize, u64)>) {
        use crate::land;
        let merging = std::time::Instant::now();
        let _merging = crate::timeline::span("landing: merging captured pieces");
        let bytes: u64 = taken.iter().map(|t| (t.2 - t.1) as u64).sum();
        CAPTURE_STATS[0].fetch_add(taken.len() as u64, Ordering::Relaxed);
        CAPTURE_STATS[1].fetch_add(bytes, Ordering::Relaxed);
        let mut written = 0;
        if land::on() {
            let keys: Vec<land::Piece> = taken.iter().map(|(s, lo, hi, _, _)| (s.id(), s.span().0 as usize + lo, hi - lo)).collect();
            let taken: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, usize, u64)> = land::ordered(&keys)
                .into_iter()
                .map(|(i, title, len)| {
                    let (shadow, lo, _, at, after) = &taken[i];
                    let from = title - shadow.span().0 as usize;
                    (shadow.clone(), from, from + len, at + (from - lo), *after)
                })
                .collect();
            let titles: Vec<(usize, usize)> = taken.iter().map(|(s, lo, hi, _, _)| (s.span().0 as usize + lo, hi - lo)).collect();
            let jobs = land::jobs(&titles);
            let put = std::sync::atomic::AtomicU64::new(0);
            land::each(jobs.len(), &|j| {
                let working = std::time::Instant::now();
                let mut notes = land::Notes::default();
                for run in taken[jobs[j].clone()].chunk_by(|a, b| std::sync::Arc::ptr_eq(&a.0, &b.0) && a.4 == b.4) {
                    let addressed: Vec<(usize, usize, usize)> = run.iter().map(|(_, lo, hi, at, _)| (*lo, *hi, *at)).collect();
                    let landed = unsafe { run[0].0.land_card(&addressed, run[0].4, &mut notes) };
                    put.fetch_add(landed, Ordering::Relaxed);
                }
                notes.flush();
                land::spent(land::stat::CARD_ALL, working);
            });
            land::count(land::stat::JOBS, jobs.len() as u64);
            written = put.into_inner();
        } else {
            let mut title = Vec::new();
            for (shadow, lo, hi, at, after) in &taken {
                let gpu = unsafe { std::slice::from_raw_parts(*at as *const u8, hi - lo) };
                let merged = shadow.card_merge_relay(*lo, gpu, *after, &mut title);
                shadow.walls_merged(gpu.len(), merged);
                written += merged as u64;
            }
        }
        land::spent(land::stat::CARD, merging);
        COPY_BACK[1].fetch_add(written, Ordering::Relaxed);
    }

    fn relay_card_back(
        &self,
        plans: &[(&CardPlan, u64)],
        fetch: &mut Option<RelayFetch>,
        meanwhile: &mut dyn FnMut(),
        fetch_fence_time: Option<&mut Duration>,
    ) {
        use crate::land;
        let gathering = std::time::Instant::now();
        let shared = CARD_SHARED.get();
        let differs = shared.map(|s| (s.differs.1, (s.differs.2 / 4) as usize));
        let slots = shared.map(|s| s.slots.1);
        let capture = shared.and_then(|s| s.capture.as_ref().map(|c| (c.1, c.2)));
        let mut pieces: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, u64)> = Vec::new();
        let mut taken: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        if let (Some(fetch), Some(first)) = (fetch.as_mut(), plans.iter().map(|p| p.1).min()) {
            fetch.had.landing(first);
        }
        let differs = differs.map(|(differs, dwords)| unsafe { std::slice::from_raw_parts(differs as *const u32, dwords) });
        let slots = slots.zip(differs).map(|(slots, d)| unsafe { std::slice::from_raw_parts(slots as *const u32, d.len()) });
        let mut captured: std::collections::HashMap<(usize, u32), Option<(usize, u64)>> = std::collections::HashMap::new();
        if let (Some(differs), Some(slots), Some((data, bytes))) = (differs, slots, capture) {
            let at = |slot: u32| {
                let at = u64::from(slot.checked_sub(1)?) * CAPTURE_SLOT;
                (at + CAPTURE_SLOT <= bytes).then(|| data + at as usize)
            };
            for &(plan, _) in plans {
                let mut this: std::collections::HashMap<(usize, u32), Option<(usize, u64)>> = std::collections::HashMap::new();
                for r in plan.ranges.iter().filter(|r| !r.picked) {
                    for p in 0..r.span.pieces {
                        let i = (r.at + p) as usize;
                        if r.compared && !differs.get(i).is_none_or(|&d| torn::flagged(d)) {
                            continue;
                        }
                        let slot = if r.compared && plan.capture.is_some() { slots.get(i).copied().unwrap_or(0) } else { 0 };
                        let found = at(slot).map(|a| (a, plan.sent_as));
                        let key = (std::sync::Arc::as_ptr(&r.shadow) as usize, r.span.first + p);
                        if !matches!(this.get(&key), Some(Some(_))) {
                            this.insert(key, found);
                        }
                        if plan.capture.is_some() && r.compared && found.is_none() {
                            CAPTURE_STATS[2].fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                captured.extend(this);
            }
        }
        if let Some(differs) = differs {
            let suspects = fetch.as_ref().map(|f| &f.suspects);
            let mut seen = std::collections::HashSet::new();
            let mut fetched: Vec<(usize, u32)> = Vec::new();
            for &(plan, behind) in plans {
                plan.picked_found(differs);
                plan.lazy_found(differs);
                plan.check_gpu_ro(differs);
                fetched.clear();
                for r in plan.ranges.iter().filter(|r| !r.picked) {
                    collect_flagged_range(
                        &mut fetched,
                        FlaggedSpan {
                            copy: std::sync::Arc::as_ptr(&r.shadow) as usize,
                            id: r.shadow.id(),
                            first: r.span.first,
                            pieces: r.span.pieces,
                            at: r.at,
                            compared: r.compared,
                        },
                        differs,
                        suspects,
                    );
                }
                fetched.sort_unstable();
                fetched.dedup();
                for r in plan.ranges.iter().filter(|r| !r.picked) {
                    let copy = std::sync::Arc::as_ptr(&r.shadow) as usize;
                    if upcheck::on() {
                        upcheck::declared(r.shadow.id(), r.span.from as usize, r.span.to as usize);
                    }
                    for &(_, piece) in flagged_in_range(&fetched, copy, r.span.first, r.span.pieces) {
                        let p = piece - r.span.first;
                        let (lo, hi) = r.shadow.card_piece(&r.span, p);
                        if lo < hi && !seen.contains(&(copy, lo, hi)) {
                            let key = (r.shadow.id(), r.shadow.span().0 as usize + lo, hi - lo);
                            if fetch.as_ref().is_some_and(|f| f.had.holds(behind, key)) {
                                land::count(land::stat::HAD, 1);
                                land::count(land::stat::HAD_BYTES, (hi - lo) as u64);
                                if land::skip_on() {
                                    continue;
                                }
                            }
                            if land::leave::on() && land::leave::leaves(key.1, key.2) {
                                continue;
                            }
                            if upcheck::on() {
                                upcheck::fetched(r.shadow.id(), lo);
                            }
                            seen.insert((copy, lo, hi));
                            let piece = r.span.first + p;
                            let (from, to) = r.shadow.card_hashed(piece);
                            match captured.get(&(copy, piece)) {
                                Some(&Some((bytes, after))) if from <= lo && hi <= to => {
                                    taken.push((r.shadow.clone(), lo, hi, bytes + (lo - from), after));
                                }
                                _ => {
                                    pieces.push((r.shadow.clone(), lo, hi, total));
                                    total += (hi - lo) as u64;
                                }
                            }
                        }
                    }
                    crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
                }
            }
        }
        if land::on() {
            let keys: Vec<land::Piece> =
                pieces.iter().map(|(shadow, lo, hi, _)| (shadow.id(), shadow.span().0 as usize + lo, hi - lo)).collect();
            total = 0;
            pieces = land::ordered(&keys)
                .into_iter()
                .map(|(i, title, len)| {
                    let shadow = &pieces[i].0;
                    let lo = title - shadow.span().0 as usize;
                    let at = total;
                    total += len as u64;
                    (shadow.clone(), lo, lo + len, at)
                })
                .collect();
        }
        land::spent(land::stat::GATHER, gathering);
        if !taken.is_empty() {
            self.land_captured(taken);
        }
        if fetch.is_none() {
            *fetch = self.make_relay_fetch();
        }
        let check = (torn::on() && fetch.as_ref().is_some_and(|f| f.queue.is_some()))
            .then(|| torn::Check::new(plans.iter().map(|p| p.0), differs.unwrap_or_default(), &mut pieces));
        if let Some(check) = &check {
            total = check.total;
        }
        #[cfg(feature = "diagnostics")]
        for (shadow, lo, hi, _) in &pieces {
            traffic::moved(traffic::FETCHED, shadow.span(), std::iter::once((*lo, *hi)));
        }
        let behind = plans.iter().map(|p| p.0.sent_as).max().unwrap_or(0);
        let noted = |after: u64| if land_capture() { after.min(behind) } else { after };
        if let Some(f) = fetch.as_mut() {
            self.resize_fetch(&mut f.buffer, &mut f.buffer_large_at, total);
            #[cfg(test)]
            membench::RELAY_FETCH.store(f.buffer.as_ref().map_or(0, |b| b.2), Ordering::Relaxed);
        }
        if pieces.is_empty() {
            let after = match fetch.as_ref().is_some_and(|f| f.queue.is_some()) {
                true => behind,
                false => *QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()),
            };
            crate::shadow::relay_fetched(noted(after));
            return;
        }
        let Some(f) = fetch.as_mut() else {
            fail(format_args!("no list, fence or event to fetch what shaders wrote to the card's memory (LEILA_RELAY=1)"));
        };
        let Some((buffer, data, _)) = f.buffer.clone() else {
            if !crate::fetchmem::on() {
                fail(format_args!("no memory to fetch what shaders wrote to the card's memory ({total} bytes, LEILA_RELAY=1)"));
            }
            crate::fetchmem::skipped("relay", total, pieces.len());
            let after = match f.queue.is_some() {
                true => behind,
                false => *QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()),
            };
            crate::shadow::relay_fetched(noted(after));
            return;
        };
        f.sent += 1;
        let ((allocator, list), fence, event, sent) = (f.list.clone(), f.fence.clone(), f.event, f.sent);
        let copy_queue = f.queue.clone();
        let waiting = std::time::Instant::now();
        let ahead = match copy_queue {
            Some(_) => 0,
            None => line().target,
        };
        let wait_for_fetch = || {
            let waiting = fetch_fence_time.is_some().then(Instant::now);
            unsafe { WaitForSingleObject(event, INFINITE) };
            if let (Some(waiting), Some(elapsed)) = (waiting, fetch_fence_time) {
                *elapsed = waiting.elapsed();
            }
        };
        let ran = unsafe {
            (|| -> windows::core::Result<u64> {
                allocator.Reset()?;
                list.Reset(&allocator, None)?;
                for (shadow, lo, hi, at) in check.as_ref().map_or(&pieces, |c| &c.copies) {
                    { let _m = crate::marks::copy(&*list, "ours: relay card back"); list.CopyBufferRegion(&buffer, *at, &shadow.buffer, *lo as u64, (*hi - *lo) as u64); }
                }
                list.Close()?;
                let lists = [Some(list.cast::<ID3D12CommandList>()?)];
                let _fetching = crate::timeline::span("landing: fetching pieces");
                if let Some(queue) = &copy_queue {
                    before_send(queue);
                    queue.ExecuteCommandLists(&lists);
                    queue.Signal(&fence, sent)?;
                    meanwhile();
                    fence.SetEventOnCompletion(sent, event)?;
                    #[cfg(feature = "diagnostics")]
                    let _card = crate::timeline::card_wait(None);
                    wait_for_fetch();
                    return Ok(behind);
                }
                let order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                before_send(&self.queue);
                self.queue.ExecuteCommandLists(&lists);
                let after = *order;
                drop(order);
                self.card_sent();
                self.queue.Signal(&fence, sent)?;
                meanwhile();
                fence.SetEventOnCompletion(sent, event)?;
                #[cfg(feature = "diagnostics")]
                let _card = crate::timeline::card_wait(None);
                wait_for_fetch();
                Ok(after)
            })()
        };
        let after = match ran {
            Ok(after) => after,
            Err(e) => fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e}, LEILA_RELAY=1)")),
        };
        let us = waiting.elapsed().as_micros() as u64;
        RELAY_STATS[3].fetch_add(us, Ordering::Relaxed);
        {
            use crate::shadow::CARD_STATS;
            CARD_STATS[3].fetch_add(pieces.len() as u64, Ordering::Relaxed);
            CARD_STATS[4].fetch_add(total, Ordering::Relaxed);
            CARD_STATS[5].fetch_add(1, Ordering::Relaxed);
            CARD_STATS[6].fetch_add(us, Ordering::Relaxed);
        }
        let merging = std::time::Instant::now();
        let _merging = crate::timeline::span("landing: merging fetched pieces");
        let mut written = 0;
        if land::on() {
            let titles: Vec<(usize, usize)> =
                pieces.iter().map(|(shadow, lo, hi, _)| (shadow.span().0 as usize + lo, hi - lo)).collect();
            let jobs = land::jobs(&titles);
            let put = std::sync::atomic::AtomicU64::new(0);
            let job_notes: Vec<Mutex<land::Notes>> = (0..jobs.len()).map(|_| Default::default()).collect();
            land::each(jobs.len(), &|j| {
                let working = std::time::Instant::now();
                if let Some(check) = &check {
                    for i in jobs[j].clone() {
                        unsafe { check.look(i, data) };
                    }
                }
                let mut notes = land::Notes::default();
                for run in pieces[jobs[j].clone()].chunk_by(|a, b| std::sync::Arc::ptr_eq(&a.0, &b.0)) {
                    let addressed: Vec<(usize, usize, usize)> =
                        run.iter().map(|(_, lo, hi, at)| (*lo, *hi, data + *at as usize)).collect();
                    put.fetch_add(unsafe { run[0].0.land_card(&addressed, after, &mut notes) }, Ordering::Relaxed);
                }
                *job_notes[j].lock().unwrap_or_else(|e| e.into_inner()) = notes;
                land::spent(land::stat::CARD_ALL, working);
            });
            let mut all_notes: Vec<land::Notes> =
                job_notes.into_iter().map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner())).collect();
            land::Notes::flush_all(&mut all_notes);
            land::count(land::stat::JOBS, jobs.len() as u64);
            written = put.into_inner();
        } else {
            let mut title = Vec::new();
            for (i, (shadow, lo, hi, at)) in pieces.iter().enumerate() {
                if let Some(check) = &check {
                    unsafe { check.look(i, data) };
                }
                let gpu = unsafe { std::slice::from_raw_parts((data + *at as usize) as *const u8, hi - lo) };
                let merged = shadow.card_merge_relay(*lo, gpu, after, &mut title);
                shadow.walls_merged(gpu.len(), merged);
                written += merged as u64;
            }
        }
        land::spent(land::stat::CARD, merging);
        COPY_BACK[1].fetch_add(written, Ordering::Relaxed);
        if let Some(f) = fetch.as_mut() {
            if let Some(check) = &check {
                check.done(&mut f.suspects);
            }
            f.had.fetched(
                ahead,
                pieces.iter().map(|(shadow, lo, hi, _)| (shadow.id(), shadow.span().0 as usize + lo, hi - lo)),
            );
        }
        crate::shadow::relay_fetched(noted(after));
    }

    fn relay_land(&self, mut items: Vec<Late>, fetch: &mut Option<RelayFetch>) {
        let landing = std::time::Instant::now();
        let trace = relay_timing();
        let mut fetch_fence_time = Duration::ZERO;
        let item_count = items.len();
        let chain_frames: Vec<u64> = if crate::chain::on() {
            let mut running = crate::chain::landed_frame();
            items
                .iter()
                .map(|l| {
                    if let Late::Run(flight) = l {
                        running = crate::chain::card_done(flight.fence);
                    }
                    running
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut stage = crate::timeline::span("landing: what is to be looked through");
        {
            let mut flights: Vec<&mut Flight> = items
                .iter_mut()
                .filter_map(|l| match l {
                    Late::Run(flight) => Some(flight),
                    _ => None,
                })
                .collect();
            if !flights.is_empty() {
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    let runs: Vec<&HostList> = flights.iter().flat_map(|f| f.order.iter().map(|&i| f.lists[i].host())).collect();
                    fail(format_args!(
                        "host GPU device removed after {} submissions sent ahead (LEILA_RELAY=1) of {} lists{}{}",
                        flights.len(),
                        runs.len(),
                        self.removal_data(&runs),
                        last_notes(&runs)
                    ));
                }
                for flight in &mut flights {
                    for detached in &mut flight.lists {
                        detached.release_landed_slots();
                    }
                }
                let plans: Vec<(&CardPlan, u64)> = flights.iter().filter_map(|f| Some((f.card.as_ref()?, f.fence))).collect();
                let mut back: Vec<Declared> = Vec::new();
                for flight in &flights {
                    for (shadow, ranges) in flight.back.iter().filter(|(shadow, _)| !shadow.carded()) {
                        match back.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
                            Some((_, all)) => all.extend_from_slice(ranges),
                            None => back.push((shadow.clone(), ranges.clone())),
                        }
                    }
                }
                let mut hand_back = relay_hand_back(&back);
                stage.next("landing: copies in the card's memory");
                self.relay_card_back(
                    &plans,
                    fetch,
                    &mut || {
                        if crate::land::on() {
                            let _looking = crate::timeline::span("landing: looking through copies, beside the fetch");
                            hand_back.look(crate::land::stat::SCAN_BESIDE);
                        }
                    },
                    trace.then_some(&mut fetch_fence_time),
                );
                stage.next("landing: copies in the PC's memory");
                hand_back.merge();
                stage.next("landing: ranges done with");
                let finishing = std::time::Instant::now();
                for flight in &flights {
                    for (shadow, ranges) in &flight.back {
                        shadow.copy_back_done(ranges);
                    }
                }
                crate::land::spent(crate::land::stat::DONE, finishing);
                COPY_BACK[0].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
                RELAY_STATS[0].fetch_add(1, Ordering::Relaxed);
                RELAY_STATS[1].fetch_add(flights.len() as u64, Ordering::Relaxed);
            }
        }
        stage.next("landing: read-backs, telling the title");
        let mut last = 0;
        let mut landed = Vec::new();
        let mut telling = std::time::Instant::now();
        let copy_back_time = trace.then(|| telling.duration_since(landing));
        for (i, item) in items.into_iter().enumerate() {
            if matches!(item, Late::Write(..) | Late::Signal(..)) {
                crate::chain::told(chain_frames.get(i).copied().unwrap_or(0), landing.elapsed().as_micros() as u64);
            }
            telling = match item {
                Late::Run(mut flight) => {
                    last = flight.number;
                    for &i in &flight.order {
                        read_backs(flight.lists[i].host());
                    }
                    if let Some(card) = flight.card {
                        self.card_done(card);
                    }
                    if let Some(own) = flight.own {
                        own.landed();
                    }
                    for detached in &mut flight.lists {
                        detached.release_tables();
                        detached.release_scratch();
                        detached.host().recycle_read_backs();
                    }
                    landed.push((flight.lists, flight.order));
                    crate::land::spent(crate::land::stat::READ_BACKS, telling)
                }
                Late::Write(at, what, bytes) => {
                    what.write(at as *mut u8, bytes);
                    crate::land::spent(crate::land::stat::TOLD, telling)
                }
                Late::Signal(fence, value) => {
                    crate::fence::set(fence.as_this(), value);
                    crate::land::spent(crate::land::stat::TOLD, telling)
                }
            };
        }
        let retire_started = trace.then(Instant::now);
        if last > 0 {
            FINISHED.store(last, Ordering::Release);
            uav_pool::drain_retired_uavs(last);
        }
        let retire_time = retire_started.map(|start| start.elapsed());
        stage.next("landing: the rest");
        self.log_messages();
        crate::land::spent(crate::land::stat::REST, telling);
        RELAY_STATS[4].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
        let line_started = trace.then(Instant::now);
        {
            let mut line = line();
            let Line {
                line: items,
                written,
                narrow,
                lists,
                settling,
                poke,
                landed: kept,
                in_hand,
                landing,
                landed_items,
                taking,
                ..
            } = &mut *line;
            kept.extend(landed);
            *landed_items += std::mem::take(taking);
            in_hand.clear();
            landing.clear();
            written.clear();
            narrow.clear();
            *lists = 0;
            let mut ranges = Vec::new();
            let mut narrowed = Vec::new();
            for item in items.iter() {
                if let Late::Run(flight) = item {
                    *lists += flight.order.len().max(1);
                    ranges.extend(flight.back.iter().flat_map(|(_, r)| r.iter().copied()));
                    ranges.extend(flight.texture_back_ranges.iter().copied());
                    if lazy::narrow() {
                        narrowed.extend(flight.texture_back_ranges.iter().copied());
                        for (shadow, r) in &flight.back {
                            if lazy::on(shadow) {
                                for &(from, to) in r {
                                    lazy::hot_within(shadow, from, to, &mut narrowed);
                                }
                            } else {
                                narrowed.extend(r.iter().copied());
                            }
                        }
                    }
                }
            }
            join_ranges(written, ranges);
            join_ranges(narrow, narrowed);
            *settling = false;
            *poke = true;
        }
        LINE_MOVED.notify_all();
        LINE_LANDED.notify_all();
        if let (Some(copy_back_time), Some(retire_time), Some(line_started)) =
            (copy_back_time, retire_time, line_started)
        {
            let finished = Instant::now();
            let total = finished.duration_since(landing);
            if total >= Duration::from_millis(5) {
                tracing::info!(
                    items = item_count,
                    last_flight = last,
                    total_us = total.as_micros() as u64,
                    copy_back_cpu_us = copy_back_time.saturating_sub(fetch_fence_time).as_micros() as u64,
                    fetch_fence_us = fetch_fence_time.as_micros() as u64,
                    publish_us = total.saturating_sub(copy_back_time).as_micros() as u64,
                    retire_us = retire_time.as_micros() as u64,
                    line_update_us = finished.duration_since(line_started).as_micros() as u64,
                    "slow relay landing"
                );
            }
        }
    }

    fn card_back(
        &self,
        plan: &CardPlan,
        submitted: &mut u64,
        seen: &mut std::collections::HashSet<(usize, usize, usize)>,
    ) {
        if plan.ranges.is_empty() {
            return;
        }
        let Some(shared) = CARD_SHARED.get() else {
            return;
        };
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        let differs = unsafe { std::slice::from_raw_parts(shared.differs.1 as *const u32, (shared.differs.2 / 4) as usize) };
        let mut pieces: Vec<(usize, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        plan.picked_found(differs);
        plan.lazy_found(differs);
        plan.check_gpu_ro(differs);
        for (i, r) in plan.ranges.iter().enumerate().filter(|(_, r)| !r.picked) {
            for p in 0..r.span.pieces {
                if r.compared && !torn::flagged(differs[(r.at + p) as usize]) {
                    continue;
                }
                let (lo, hi) = r.shadow.card_piece(&r.span, p);
                if lo < hi && seen.insert((std::sync::Arc::as_ptr(&r.shadow) as usize, lo, hi)) {
                    pieces.push((i, lo, hi, total));
                    total += (hi - lo) as u64;
                }
            }
            crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
        }
        let mut written = vec![0usize; plan.ranges.len()];
        self.resize_fetch(&mut work.fetched, &mut work.fetched_large_at, total);
        if !pieces.is_empty() {
            let Some((fetched, data, _)) = &work.fetched else {
                if !crate::fetchmem::on() {
                    fail(format_args!("no memory to fetch what shaders wrote to the card's memory ({total} bytes)"));
                }
                crate::fetchmem::skipped("card back", total, pieces.len());
                return;
            };
            let waiting = std::time::Instant::now();
            let (allocator, list) = &work.fetch;
            let ran = unsafe {
                (|| -> windows::core::Result<()> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    for &(i, lo, hi, at) in &pieces {
                        { let _m = crate::marks::copy(&*list, "ours: card back"); list.CopyBufferRegion(fetched, at, &plan.ranges[i].shadow.buffer, lo as u64, (hi - lo) as u64); }
                    }
                    list.Close()?;
                    before_send(&self.queue);
                    self.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                    self.card_sent();
                    *submitted += 1;
                    self.queue.Signal(&self.fence, *submitted)?;
                    self.fence.SetEventOnCompletion(*submitted, self.event)?;
                    let was_working = working(false);
                    WaitForSingleObject(self.event, INFINITE);
                    stood(waiting);
                    working(was_working);
                    Ok(())
                })()
            };
            if let Err(e) = ran {
                fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e})"));
            }
            {
                use crate::shadow::CARD_STATS;
                CARD_STATS[3].fetch_add(pieces.len() as u64, Ordering::Relaxed);
                CARD_STATS[4].fetch_add(total, Ordering::Relaxed);
                CARD_STATS[5].fetch_add(1, Ordering::Relaxed);
                CARD_STATS[6].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            if wide_merge() && pieces.len() >= 8 {
                let fetched = *data;
                let counts: std::sync::Arc<Vec<std::sync::atomic::AtomicUsize>> =
                    std::sync::Arc::new((0..plan.ranges.len()).map(|_| std::sync::atomic::AtomicUsize::new(0)).collect());
                let each = pieces.len().div_ceil(8);
                let jobs: Vec<Box<dyn FnOnce() + Send>> = pieces
                    .chunks(each)
                    .map(|chunk| {
                        let chunk: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, usize, u64)> =
                            chunk.iter().map(|&(i, lo, hi, at)| (plan.ranges[i].shadow.clone(), i, lo, hi, at)).collect();
                        let counts = counts.clone();
                        Box::new(move || {
                            let mut title = Vec::new();
                            for (shadow, i, lo, hi, at) in chunk {
                                let gpu = unsafe { std::slice::from_raw_parts((fetched + at as usize) as *const u8, hi - lo) };
                                let merged = shadow.card_merge(lo, gpu, &mut title);
                                shadow.walls_merged(gpu.len(), merged);
                                counts[i].fetch_add(merged, Ordering::Relaxed);
                            }
                        }) as Box<dyn FnOnce() + Send>
                    })
                    .collect();
                crate::shadow::wide_run(jobs);
                for (written, count) in written.iter_mut().zip(counts.iter()) {
                    *written += count.load(Ordering::Relaxed);
                }
            } else {
                let mut title = Vec::new();
                for &(i, lo, hi, at) in &pieces {
                    let gpu = unsafe { std::slice::from_raw_parts((*data + at as usize) as *const u8, hi - lo) };
                    let merged = plan.ranges[i].shadow.card_merge(lo, gpu, &mut title);
                    plan.ranges[i].shadow.walls_merged(gpu.len(), merged);
                    written[i] += merged;
                }
            }
        }
        for (r, written) in plan.ranges.iter().zip(written) {
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            let (from, to) = r.declared;
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(from, to - from, written);
            let _ = (from, to);
        }
    }

    pub(crate) fn execute(&self, runs: &[&HostList]) {
        crate::queue::before_sync();
        let _ = self.submit(runs, &[], false, false);
    }

    pub(crate) fn execute_sync_internal(&self, list: &HostList) {
        let _ = self.submit(&[list], &[], false, false);
    }

    pub(crate) fn execute_unwaited(&self, list: &HostList, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
        let _order = self.submitted.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            self.queue.ExecuteCommandLists(&[Some(list.list.cast()?)]);
            if let Err(e) = self.queue.Signal(fence, value) {
                fail(format_args!("combined SR: queue Signal({value}) failed after submission: {e}"));
            }
            Ok(())
        }
    }

    pub(crate) fn execute_late(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>) {
        self.execute_parts(lists, order, &[]);
    }

    pub(crate) fn execute_parts(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>, parts: &[usize]) {
        if order.is_empty() {
            crate::list::recycle(lists, &order);
            return;
        }
        late_threads();
        if let Some(cut) = {
            let runs: Vec<&HostList> = order.iter().map(|&i| lists[i].host()).collect();
            card_steps::cut_for(&runs).or_else(|| free_cut(&runs)).or_else(|| cut_waiting(&runs, parts))
        } {
            match split(lists, order, cut) {
                Ok([(lists, order), (more, behind)]) => {
                    let first: Vec<usize> = parts.iter().copied().filter(|&p| p < cut).collect();
                    let second: Vec<usize> = parts.iter().filter(|&&p| p > cut).map(|p| p - cut).collect();
                    self.execute_parts(lists, order, &first);
                    self.execute_parts(more, behind, &second);
                }
                Err((lists, order)) => self.send_late(lists, order, parts),
            }
            return;
        }
        self.send_late(lists, order, parts);
    }

    fn send_late(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>, parts: &[usize]) {
        let behind_present = !split_send() && present_sent() && sends_pending();
        if behind_present {
            SHOWN_SENT[2].fetch_add(1, Ordering::Relaxed);
        }
        let apart = split_send() || behind_present;
        let sent = {
            let runs: Vec<&HostList> = order.iter().map(|&i| lists[i].host()).collect();
            self.submit(&runs, parts, true, apart)
        };
        let Some((mut submitted, sent)) = sent else {
            crate::list::recycle(lists, &order);
            return;
        };
        let after = std::time::Instant::now();
        let told = !sent.writes.is_empty();
        let sizes = crate::memory::asked_sizes(order.iter().map(|&i| lists[i].host()));
        let most = {
            let mut line = line();
            line.joined(&sent.back, &sent.texture_back_ranges);
            let Line { line: items, lists: flying, target, .. } = &mut *line;
            *flying += order.len();
            *target = *submitted;
            crate::chain::flight(*target);
            items.push(Late::Run(Flight {
                number: sent.number,
                fence: *target,
                lists,
                order,
                card: sent.card,
                back: sent.back,
                own: sent.own,
                texture_back_ranges: sent.texture_back_ranges,
            }));
            items.extend(sent.writes.into_iter().map(|(at, what, bytes)| Late::Write(at, what, bytes)));
            *flying >= late_most()
        };
        if let Some(handoff) = sent.handoff {
            publish(Published::Run(handoff));
        }
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        RELAY_MOVED.notify_one();
        if told && !late_writes() {
            self.settle(&mut submitted, WHY_WRITES);
        } else if sizes {
            self.settle(&mut submitted, WHY_READ);
        } else if most && relay_exact() {
            relay_wait(WHY_MOST, |line| line.lists < late_most());
        } else if most {
            self.settle(&mut submitted, WHY_MOST);
        } else {
            LINE_MOVED.notify_one();
        }
        drop(submitted);
        if !helper_handles_landing(apart, relay(), LATE_HELPER_UP.load(Ordering::Acquire), async_land()) {
            let _landing = crate::timeline::span("landed lists reset and given back");
            land();
            bury(FINISHED.load(Ordering::Acquire));
        }
        AFTER_SEND.fetch_add(after.elapsed().as_nanos() as u64, Ordering::Relaxed);
        if apart || split2::check() || split2::lane_pairs() {
            split2::maybe_line();
        }
    }

    fn execute_own(&self, list: &HostList) -> u64 {
        late_threads();
        let Some((submitted, sent)) = self.submit(&[list], &[], true, false) else {
            return 0;
        };
        let number = sent.number;
        {
            let mut line = line();
            line.joined(&sent.back, &sent.texture_back_ranges);
            let Line { line: items, lists: flying, target, .. } = &mut *line;
            *flying += 1;
            *target = *submitted;
            crate::chain::flight(*target);
            items.push(Late::Run(Flight {
                number,
                fence: *target,
                lists: Vec::new(),
                order: Vec::new(),
                card: sent.card,
                back: sent.back,
                own: sent.own,
                texture_back_ranges: sent.texture_back_ranges,
            }));
            items.extend(sent.writes.into_iter().map(|(at, what, bytes)| Late::Write(at, what, bytes)));
        }
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        LINE_MOVED.notify_one();
        RELAY_MOVED.notify_one();
        drop(submitted);
        number
    }

    fn show_published(&self, s: Showing) {
        let began = std::time::Instant::now();
        let _showing = crate::timeline::span("the host's Present call");
        let Showing { chain, tearing, frame, presenting, called } = s;
        let called = called.map(|_| std::time::Instant::now());
        let shown = unsafe { chain.Present(0, if tearing { DXGI_PRESENT_ALLOW_TEARING } else { DXGI_PRESENT(0) }) };
        let retry = (shown.is_err() && tearing).then(|| unsafe { chain.Present(0, DXGI_PRESENT(0)) }.0);
        crate::streamline::present_returned(called);
        crate::streamline::present_ends(presenting);
        crate::streamline::fsr::presented(&chain, frame);
        SHOWN_SENT[1].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        let mut presentation = self.presenter.lock().unwrap_or_else(|e| e.into_inner());
        let Some(p) = presentation.presenter.as_mut() else {
            return;
        };
        if retry.is_some() {
            tracing::warn!(code = %shown, frame, "a present shown at once was refused; presenting at the next refresh for the rest of the run");
            p.presents_tearing = false;
        } else if shown.is_err() && !p.present_refused {
            p.present_refused = true;
            tracing::warn!(code = %shown, frame, "a present was refused (logged once)");
        }
        p.shown(shown.0, retry, frame, Some(began.elapsed().as_micros() as u64));
    }

    fn send_published(&self, mut h: Handoff) {
        let began = std::time::Instant::now();
        let split = Split::begin_sending();
        let mut stage = crate::timeline::span("sending: copies in the card's memory");
        if h.flown && self.card_results_low() {
            let waiting = std::time::Instant::now();
            sender_wait(|line| !line.settling && !line.line.iter().any(|l| matches!(l, Late::Run(f) if f.fence < h.fence)));
            SEND_STATS[2].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        let card = h.take.take().and_then(|take| self.card_record(take, None, h.flown));
        if let Some(check) = card.as_ref().and_then(|c| c.check.clone()) {
            h.lists.push(Some(check));
        }
        if let Some(card) = card {
            let mut line = line();
            match line.line.iter_mut().find_map(|l| match l {
                Late::Run(f) if f.number == h.number => Some(f),
                _ => None,
            }) {
                Some(flight) => flight.card = Some(card),
                None => fail(format_args!("a published submission is not in the line (LEILA_SUBMIT_SPLIT)")),
            }
        }
        split.part(4);
        stage.next("sending: waiting for the heaps' records");
        let heaps_began = std::time::Instant::now();
        drop(h.heaps);
        if crate::heap_marks::on() {
            crate::heap_marks::heaps_waited(heaps_began.elapsed().as_nanos() as u64);
        }
        crate::descriptor::make_waiting();
        crate::heap_twin::sync(h.twin_needed);
        if let Some(slots) = h.slots.take() {
            stage.next("sending: the slots steps on the card fill");
            slots.write();
        }
        split.part(15);
        stage.next("sending: the lists");
        #[cfg(feature = "diagnostics")]
        let stamp = stamps::take();
        #[cfg(feature = "diagnostics")]
        if let Some((ahead, behind)) = stamp.and_then(stamps::lists) {
            h.lists.insert(0, Some(ahead));
            h.lists.push(Some(behind));
            h.firsts.iter_mut().for_each(|first| *first += 1);
        }
        #[cfg(feature = "diagnostics")]
        let sending = crate::timeline::ticks();
        #[cfg(feature = "diagnostics")]
        if let Some([front, behind]) = self.span_lists(h.fence) {
            h.lists.insert(0, Some(front));
            h.lists.push(Some(behind));
            h.firsts.iter_mut().for_each(|first| *first += 1);
        }
        let cuts: Vec<usize> = h.parts.iter().filter_map(|&n| h.firsts.get(n).copied()).collect();
        if let Some(fills) = h.fills.take() {
            for (dst, src, was) in fills {
                let now = unsafe { std::slice::from_raw_parts(dst as *const u8, was.len()) };
                if let Some((first, n)) = split2::differing(&was, now) {
                    split2::mismatch(split2::stat::MISMATCH_FILLS, || {
                        format!(
                            "submission {}: {n} of {} bytes of a fill (title memory {src:#x}) changed between publishing and sending, \
                             first at {:#x} of its upload memory",
                            h.number,
                            was.len(),
                            dst + first
                        )
                    });
                }
            }
        }
        let _gpu_owned = crate::gpu_owned::arm(&h.gpu_owned, h.fence);
        let signalled = unsafe {
            let mut from = 0;
            for to in cuts.into_iter().chain([h.lists.len()]) {
                before_send(&self.queue);
                self.queue.ExecuteCommandLists(&h.lists[from..to]);
                from = to;
            }
            self.queue.Signal(&self.fence, h.fence)
        };
        awake::sent(&self.device);
        #[cfg(feature = "diagnostics")]
        crate::timeline::sent(sending, h.fence, stamp, two_queues::title_kind() == Some(two_queues::COMPUTE));
        self.card_sent();
        if let Err(e) = signalled {
            fail(format_args!("a submission sent ahead could not be followed by a signal ({e})"));
        }
        split.part(5);
        SEND_STATS[0].fetch_add(1, Ordering::Relaxed);
        SEND_STATS[1].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        split2::add(split2::stat::SENDER_US, began.elapsed().as_micros() as u64);
    }

    fn settle(&self, submitted: &mut u64, why: usize) {
        if !late() {
            return;
        }
        if watch_pipe::epoch_on() {
            watch_pipe::bump_settle_gen();
        }
        if relay() {
            relay_wait(why, |line| line.line.is_empty() && !line.settling);
            bury(FINISHED.load(Ordering::Acquire));
            return;
        }
        let was_working = working(true);
        let _settling = crate::timeline::span("settling flights");
        let mut counted = false;
        loop {
            let items = {
                let mut line = line();
                if line.line.is_empty() {
                    line.settling = false;
                    break;
                }
                line.settling = true;
                line.written.clear();
                line.narrow.clear();
                line.lists = 0;
                std::mem::take(&mut line.line)
            };
            let flights = items.iter().filter(|i| matches!(i, Late::Run(_))).count();
            if !counted {
                counted = true;
                LATE_STATS[1].fetch_add(1, Ordering::Relaxed);
                LATE_STATS[why].fetch_add(1, Ordering::Relaxed);
            }
            LATE_STATS[11].fetch_add(flights as u64, Ordering::Relaxed);
            if flights > 0 {
                submitting(2, flights);
                let waiting = std::time::Instant::now();
                unsafe {
                    match self.fence.SetEventOnCompletion(*submitted, self.event) {
                        Ok(()) => {
                            working(false);
                            #[cfg(feature = "diagnostics")]
                            let _card = crate::timeline::card_wait(Some(*submitted));
                            WaitForSingleObject(self.event, INFINITE);
                            stood(waiting);
                            working(true);
                        }
                        Err(e) => tracing::warn!(error = %e, "submissions sent ahead not waited for"),
                    }
                }
                let gpu = waiting.elapsed();
                LATE_STATS[12].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
                LATE_WAITED[why.min(10)].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
                SUBMISSION_US[1].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
                #[cfg(feature = "diagnostics")]
                crate::copystat::card_waited(gpu.as_micros() as u64, || {
                    format!("{flights} submissions sent ahead, settled together")
                });
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    let runs: Vec<&HostList> = items
                        .iter()
                        .filter_map(|i| match i {
                            Late::Run(f) => Some(f),
                            _ => None,
                        })
                        .flat_map(|f| f.order.iter().map(|&i| f.lists[i].host()))
                        .collect();
                    fail(format_args!(
                        "host GPU device removed after {flights} submissions sent ahead (LEILA_LATE_WAIT=1) of {} lists{}{}",
                        runs.len(),
                        self.removal_data(&runs),
                        last_notes(&runs)
                    ));
                }
                submitting(3, flights);
                let copying = std::time::Instant::now();
                let mut seen = std::collections::HashSet::new();
                let mut back: Vec<Declared> = Vec::new();
                for item in &items {
                    let Late::Run(flight) = item else {
                        continue;
                    };
                    if let Some(card) = &flight.card {
                        self.card_back(card, submitted, &mut seen);
                    }
                    for (shadow, ranges) in &flight.back {
                        match back.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
                            Some((_, all)) => {
                                for range in ranges {
                                    if !all.contains(range) {
                                        all.push(*range);
                                    }
                                }
                            }
                            None => back.push((shadow.clone(), ranges.clone())),
                        }
                    }
                }
                hand_back(&back);
                COPY_BACK[0].fetch_add(copying.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            let mut last = 0;
            let mut landed = Vec::new();
            for item in items {
                match item {
                    Late::Run(mut flight) => {
                        last = flight.number;
                        for &i in &flight.order {
                            read_backs(flight.lists[i].host());
                        }
                        if let Some(card) = flight.card {
                            self.card_done(card);
                        }
                        for detached in &mut flight.lists {
                            detached.release_tables();
                            detached.release_scratch();
                        }
                        landed.push((flight.lists, flight.order));
                    }
                    Late::Write(at, what, bytes) => what.write(at as *mut u8, bytes),
                    Late::Signal(fence, value) => crate::fence::set(fence.as_this(), value),
                }
            }
            if last > 0 {
                FINISHED.store(last, Ordering::Release);
                bury(last);
            }
            line().landed.extend(landed);
        }
        if counted {
            self.log_messages();
            submitting(0, 0);
            if why != WHY_CARD_DONE {
                line().poke = true;
                LINE_MOVED.notify_one();
            }
        }
        working(was_working);
    }

    fn settle_stale(
        &self,
        submitted: &mut u64,
        runs: &[&HostList],
        mut stale: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
        ranges: &[(usize, usize)],
    ) {
        if relay_exact() && card_steps::stage() > 0 {
            for _ in 0..3 {
                #[cfg(feature = "diagnostics")]
                blame_stale(&stale);
                relay_wait(WHY_STALE, |_| stale.iter().all(|(shadow, from, to)| !shadow.writes_pending_in(*from, *to)));
                if watch_pipe::epoch_on() {
                    watch_pipe::bump_settle_gen();
                }
                crate::askline::fresh(true);
                crate::watch::ask_once(ranges);
                crate::askline::fresh(false);
                stale = stale_under_flights(runs);
                if stale.is_empty() {
                    return;
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        blame_stale(&stale);
        self.settle(submitted, WHY_STALE);
        crate::askline::fresh(true);
        crate::watch::ask_once(ranges);
        crate::askline::fresh(false);
    }

    fn submit<'a>(
        &'a self,
        runs: &[&HostList],
        parts: &[usize],
        late: bool,
        publish: bool,
    ) -> Option<(std::sync::MutexGuard<'a, u64>, Sent)> {
        if coming_at_submit() {
            for list in runs {
                list.take_coming();
            }
        }
        let called = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_begins();
        let mut stage = crate::timeline::span("submit: the submission lock");
        let mut sub_timing = (late && submission_timing()).then(|| SubmissionTiming::new(called, runs.len(), parts.len() + 1));
        let mut next = |name| {
            stage.next(name);
            if let Some(timing) = &mut sub_timing {
                timing.next(name);
            }
        };
        let mut submitted = self.submitted.lock().unwrap_or_else(|e| e.into_inner());
        if !publish {
            wait_sent();
        }
        if let Some(first) = runs.first()
            && heap_order::on()
        {
            heap_order::take_into(first);
        }
        next("submit: upscaling bookkeeping");
        for run in runs {
            let id = run.take_upscale();
            if crate::streamline::fsr::ml_active() {
                let camera = std::mem::take(&mut run.deferred().framegen_camera);
                crate::streamline::submitted(id, Some(camera));
            } else if id != 0 {
                crate::streamline::submitted(id, None);
            }
            let id = run.take_hudless();
            if id != 0 {
                crate::streamline::hudless_submitted(id);
            }
        }
        let was_working = working(true);
        submitting(1, runs.len());
        let heaps_mark = if late { crate::heap_marks::needed() } else { 0 };
        let first_heaps = (late && heaps_mark == 0 && heap_sync_first()).then(crate::descriptor::begin_sync_heaps);
        let ahead = Split::begin();
        SPLIT[11].fetch_add(called.elapsed().as_nanos() as u64, Ordering::Relaxed);
        let mut batch = Batch::reused();
        let pipe_early = late && watch_pipe::on() && crate::watch::once() && !upcheck::on();
        let mut early_watch = if pipe_early {
            batch.copy_spans(runs);
            let Batch { spans, ranges, .. } = &mut batch;
            ranges.clear();
            ranges.extend(spans.iter().filter(|s| s.0.asked_ahead()).map(|s| (s.1, s.2)));
            let first_ranges = ranges.clone();
            SPLIT[8].fetch_add(ahead.so_far(), Ordering::Relaxed);
            let ticket = watch_pipe::begin_ask_once(first_ranges);
            ahead.part(0);
            ticket
        } else {
            watch_pipe::WatchTicket::empty()
        };
        let asked_first = (!pipe_early && late && crate::watch::first() && !upcheck::on()).then(|| {
            batch.copy_spans(runs);
            let Batch { spans, ranges, .. } = &mut batch;
            ranges.clear();
            ranges.extend(spans.iter().filter(|s| s.0.asked_ahead()).map(|s| (s.1, s.2)));
            let first_ranges = ranges.clone();
            SPLIT[8].fetch_add(ahead.so_far(), Ordering::Relaxed);
            let first = crate::watch::ask_first(first_ranges);
            ahead.part(0);
            first
        });
        let mut settled_for_sweep = false;
        next("submit: steps given to the card");
        let mut own = if late { self.card_steps(runs, publish && off_line()) } else { None };
        let later_slots = own.as_mut().and_then(card_steps::Taken::slots);
        ahead.part(12);
        next("submit: waiting for flights it reads from");
        let mut waited_for_flights = false;
        let mut put_beside: Vec<(usize, usize)> = Vec::new();
        if !late {
            self.settle(&mut submitted, WHY_SYNC);
        } else if own.is_none()
            && let Some(why) = late_blocked(runs)
        {
            waited_for_flights = true;
            #[cfg(feature = "diagnostics")]
            let seen = if fill_wait::on() { fill_wait::before(&line().written.clone(), runs) } else { Vec::new() };
            if relay_exact()
                && why == WHY_READ
                && let Some(steps) = beside::steps(&self.device, runs)
            {
                put_beside = steps;
            } else if relay_exact() && why == WHY_READ {
                relay_wait(why, |line| {
                    blocked_by(line.blocking(), runs, false).is_none() && !card_steps::copied_read(&card_steps::copies(line), runs)
                });
                if watch_pipe::epoch_on() {
                    watch_pipe::bump_settle_gen();
                }
            } else {
                self.settle(&mut submitted, why);
            }
            #[cfg(feature = "diagnostics")]
            fill_wait::after(seen);
            card_steps::waited(true);
        } else if own.is_none() {
            card_steps::waited(false);
        }
        if waited_for_flights && early_watch.is_active() {
            early_watch.cancel();
        }
        ahead.part(13);
        let heaps_synced = match first_heaps {
            Some(first) if !waited_for_flights => {
                HEAP_SYNC_FIRST[0].fetch_add(1, Ordering::Relaxed);
                first
            }
            first => {
                if let Some(first) = first {
                    HEAP_SYNC_FIRST[1].fetch_add(1, Ordering::Relaxed);
                    std::mem::forget(first);
                }
                if heaps_mark != 0 && !waited_for_flights {
                    crate::descriptor::begin_sync_heaps_after(heaps_mark)
                } else {
                    crate::descriptor::begin_sync_heaps()
                }
            }
        };
        let with: Vec<&HostList>;
        let runs = match &own {
            Some(own) => {
                with = std::iter::once(own.list()).chain(runs.iter().copied()).collect();
                &with[..]
            }
            None => runs,
        };
        let parts: Vec<usize> = parts.iter().map(|&n| n + usize::from(own.is_some())).collect();
        let probe = two_queues::on().then(|| two_queues::probe(runs));
        next("submit: the sweep");
        let behind = late && flying();
        static SWEPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let due = now_ms() > SWEPT.load(Ordering::Relaxed) + self.sweep_every_ms();
        if sweep_off_thread() {
            let asked = std::time::Instant::now();
            sweep();
            sweeper::submit_side(asked.elapsed());
        } else if !behind && (due || !late_free_present() || sweep_at_rest()) {
            if upcheck::on() {
                upcheck::at_rest(self);
            }
            sweep();
            SWEPT.store(now_ms(), Ordering::Relaxed);
        } else if late_free_present()
            && now_ms() > SWEPT.load(Ordering::Relaxed) + self.sweep_every_ms()
            && sweep_ahead()
            && !upcheck::on()
        {
            sweep();
            SWEPT.store(now_ms(), Ordering::Relaxed);
        } else if late_free_present() && now_ms() > SWEPT.load(Ordering::Relaxed) + self.sweep_every_ms() {
            self.settle(&mut submitted, WHY_SYNC);
            settled_for_sweep = true;
            if early_watch.is_active() {
                early_watch.cancel();
            }
            if upcheck::on() {
                upcheck::at_rest(self);
            }
            sweep();
            SWEPT.store(now_ms(), Ordering::Relaxed);
        }
        let behind = late && flying();
        next("submit: gathering what to ask about");
        let _hot = crate::shadow::hot();
        let this_submission = STARTED.fetch_add(1, Ordering::AcqRel) + 1;
        crate::shadow::preparing(this_submission);
        let started = std::time::Instant::now();
        if crate::bench::on() {
            let before = started.saturating_duration_since(called).as_micros() as u64;
            SUBMIT_BEFORE_PREP_US.fetch_add(before, Ordering::Relaxed);
        }
        ahead.part(14);
        #[cfg(feature = "diagnostics")]
        let lock = (started - called).as_micros() as u64;
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::Submissions, 1);
        let mut lists: Vec<Option<ID3D12CommandList>> = Vec::with_capacity(2 * runs.len());
        let mut firsts = Vec::with_capacity(runs.len());
        let split = Split::begin();
        let mut settled = std::time::Duration::ZERO;
        if crate::watch::once() {
            if (!pipe_early && asked_first.is_none()) || own.is_some() {
                batch.copy_spans(runs);
                let Batch { spans, ranges, .. } = &mut batch;
                ranges.clear();
                ranges.extend(spans.iter().filter(|s| s.0.asked_ahead()).map(|s| (s.1, s.2)));
            }
            SPLIT[8].fetch_add(split.so_far(), Ordering::Relaxed);
            next("submit: asking the write watch");
            if pipe_early {
                watch_pipe::finish_early_watch(early_watch, &batch.ranges, own.is_none(), waited_for_flights, settled_for_sweep);
            } else {
                match asked_first {
                    Some(first) => {
                        first.wait();
                        ASKED_FIRST[0].fetch_add(1, Ordering::Relaxed);
                        if waited_for_flights || settled_for_sweep {
                            ASKED_FIRST[1].fetch_add(1, Ordering::Relaxed);
                            crate::watch::ask_once(&batch.ranges);
                        } else if own.is_some() && crate::watch::ask_more(&batch.ranges) {
                            ASKED_FIRST[2].fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    None => {
                        crate::askline::fresh(waited_for_flights || settled_for_sweep);
                        crate::watch::ask_once(&batch.ranges);
                        crate::askline::fresh(false);
                    }
                }
            }
            split.part(0);
            next("submit: title bytes under flights' writes");
            if upcheck::on() {
                upcheck::order(runs);
                if behind {
                    upcheck::reads(runs);
                }
            }
            let stale = if behind { batch.stale_under_flights() } else { Vec::new() };
            if !stale.is_empty() {
                let settling = std::time::Instant::now();
                self.settle_stale(&mut submitted, runs, stale, &batch.ranges);
                settled += settling.elapsed();
            }
        } else if behind && !stale_under_flights(runs).is_empty() {
            let settling = std::time::Instant::now();
            self.settle(&mut submitted, WHY_STALE);
            settled += settling.elapsed();
        }
        split.part(1);
        let air = line().written.clone();
        send::onepass_open(self);
        next("submit: refreshes ahead of writes");
        if refresh_front() {
            batch.refresh_front(runs, &parts);
        } else if ahead_of_writes() {
            batch.refresh_ahead(runs, |list, i| own.as_ref().is_some_and(|own| own.takes(list, i)));
        }
        next("submit: the lists' steps");
        batch.forwards = place::forwards(&air, runs);
        let mut pending_preludes: Vec<(usize, PreludeJob)> = Vec::new();
        let mut card_wait = false;
        let mut hoisted = if crate::texture::hoist::on() { crate::texture::hoist::take() } else { Vec::new() };
        let first_title_run = usize::from(own.is_some());
        for (run_idx, list) in runs.iter().enumerate() {
            let mut claimed = Vec::new();
            if run_idx == first_title_run && !hoisted.is_empty() {
                batch.flush_copy();
                claimed = list.claim_hoisted(&mut batch, std::mem::take(&mut hoisted));
            }
            let prelude_uploads = list.has_prelude_uploads.load(Ordering::Relaxed);
            if prelude_uploads {
                batch.flush_copy();
            }
            list.run_deferred(&mut batch, &air, run_idx, |i| {
                own.as_ref().is_some_and(|own| own.takes(list, i)) || beside::has(&put_beside, list, i)
            });
            if prelude_uploads {
                batch.flush_copy();
            }
            let mut uploads = list.prelude_uploads(&mut batch);
            if !claimed.is_empty() {
                claimed.append(&mut uploads);
                uploads = claimed;
            }
            if let Some(plan) = list.prepare_prelude(uploads, this_submission, card_wait) {
                pending_preludes.push((run_idx, PreludeJob { list: *list, plan }));
            }
            card_wait |= list.card_written_any();
        }
        let recorded = record_preludes(&pending_preludes);
        let mut recorded_iter = pending_preludes.into_iter().zip(recorded).peekable();
        for (run_idx, list) in runs.iter().enumerate() {
            firsts.push(lists.len());
            if let Some((_, prelude)) = recorded_iter.next_if(|((idx, _), _)| *idx == run_idx)
                && let Some(prelude) = prelude
            {
                lists.push(Some(prelude));
            }
            lists.push(list.list.cast().ok());
        }
        batch.fill();
        next("submit: the last refreshes");
        batch.flush();
        crate::watch::ask_once_end();
        split.part(2);
        next("submit: snapshots");
        #[cfg(feature = "diagnostics")]
        let snapshots = std::time::Instant::now();
        let mut snapping = None;
        if snap_beside() {
            snapping = Some(crate::shadow::snapshots_beside());
        } else {
            crate::shadow::take_snapshots();
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::SnapshotUs, snapshots.elapsed().as_micros() as u64);
        let snapped = |snapping: &mut Option<crate::shadow::Beside>| {
            if let Some(snapping) = snapping.take() {
                #[cfg(feature = "diagnostics")]
                let waiting = std::time::Instant::now();
                snapping.join();
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::SnapshotUs, waiting.elapsed().as_micros() as u64);
            }
        };
        split.part(3);
        next("submit: copies in the card's memory");
        let flown = late && relay();
        let put_off_fills = own.as_ref().is_some_and(|own| !own.put_off().is_empty());
        let kept = if publish {
            split2::keep_before_take(!put_beside.is_empty(), put_off_fills, !batch.gpu_owned.is_empty() && crate::gpu_owned::on())
        } else {
            None
        };
        let publish = match kept {
            Some(why) if split2::careful() => {
                split2::add(split2::stat::KEPT + why as usize, 1);
                wait_sent();
                false
            }
            Some(why) => {
                if split2::check() {
                    let stat = if why == split2::Keep::GpuOwned { split2::stat::ARMED_LATE } else { split2::stat::DROPPED_FILLS };
                    split2::mismatch(stat, || match why {
                        split2::Keep::GpuOwned => format!(
                            "submission {this_submission}: {} blocks left on the card are armed by the sender, after it was published",
                            batch.gpu_owned.len()
                        ),
                        _ => format!(
                            "submission {this_submission}: its fills left for later ({why:?}) are never made: it is published, and only \
                             the sending here makes them"
                        ),
                    });
                }
                publish
            }
            None => publish,
        };
        if flown && !publish && self.card_results_low() {
            snapped(&mut snapping);
            let settling = std::time::Instant::now();
            self.settle(&mut submitted, WHY_MOST);
            settled += settling.elapsed();
        }
        let picked = crate::picked::declare(runs);
        for (shadow, at, len) in &picked.written {
            shadow.writing(*at, *len);
        }
        let declared = batch.take_declared();
        let (mut card, mut take) = if publish {
            (None, self.card_take(&declared, &picked, Some(&mut *QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()))))
        } else {
            (self.card_before(&declared, &picked, flown), None)
        };
        snapped(&mut snapping);
        if let Some(own) = take.as_ref().and_then(|t| t.own.as_ref()) {
            own.copied();
        }
        let own_none = publish
            && split2::careful()
            && take.as_ref().is_some_and(|t| t.own.is_none() && t.dirty.iter().any(|(_, r)| !r.is_empty()));
        let publish = match split2::keep_after_take(own_none) {
            Some(_) => {
                split2::add(split2::stat::KEPT + split2::Keep::OwnNone as usize, 1);
                wait_sent();
                if flown && self.card_results_low() {
                    sender_wait(|line| !line.settling && !line.line.iter().any(|l| matches!(l, Late::Run(_))));
                }
                card = take.take().and_then(|t| self.card_record(t, None, flown));
                false
            }
            _ => publish,
        };
        if let Some(probe) = probe {
            let finished = FINISHED.load(Ordering::Acquire);
            let carded = card.is_some() || take.is_some();
            two_queues::place(probe, this_submission, carded, own.is_some(), runs.len(), finished);
        }
        for (shadow, at, bytes) in batch.placed.drain(..) {
            shadow.placed_copy(at, &bytes);
        }
        if let Some(check) = card.as_ref().and_then(|c| c.check.clone()) {
            lists.push(Some(check));
        }
        split.part(4);
        if late && split2::lane_pairs() {
            let mut touch = split2::Touch {
                unknown: waited_for_flights || settled_for_sweep || !settled.is_zero() || own.is_some() || !put_beside.is_empty(),
                ..Default::default()
            };
            for list in runs {
                for step in &list.deferred().copies {
                    match step {
                        Step::Refresh(shadow, ..) | Step::GpuWrite(shadow, ..) | Step::GpuOwned(shadow, ..) => {
                            touch.copies.push(std::sync::Arc::as_ptr(shadow) as usize);
                        }
                        Step::Texture(staging) => touch.copies.push(std::sync::Arc::as_ptr(staging) as usize),
                        Step::Copy(..) | Step::Run(_) | Step::Placed(_) => touch.title_writes = true,
                        Step::Fill(..) | Step::Host(..) | Step::Plane(..) => touch.title_reads = true,
                    }
                }
            }
            for (shadow, _) in &declared {
                touch.copies.push(std::sync::Arc::as_ptr(shadow) as usize);
            }
            split2::note_pair(touch.seal(), started.elapsed().as_micros() as u64);
        }
        if late {
            split2::add(split2::stat::SUBMISSIONS, 1);
            split2::add(split2::stat::PREP_US, started.elapsed().saturating_sub(settled).as_micros() as u64);
        }
        if publish {
            split2::add(split2::stat::PUBLISHED, 1);
            let fills = split2::check().then(|| {
                let mut fills = Vec::new();
                let mut total = 0usize;
                for list in runs {
                    for (i, step) in list.deferred().copies.iter().enumerate() {
                        if let &Step::Fill(dst, src, len, _) = step
                            && !own.as_ref().is_some_and(|own| own.takes(list, i))
                            && !beside::has(&put_beside, list, i)
                            && total + len <= 8 << 20
                        {
                            total += len;
                            fills.push((dst, src, unsafe { std::slice::from_raw_parts(dst as *const u8, len) }.to_vec()));
                        }
                    }
                }
                fills
            });
            *submitted += 1;
            let back = crate::picked::with(declared, &picked.written);
            let mut texture_back_ranges = Vec::new();
            for list in runs {
                texture_back_ranges.extend(list.deferred().texture_backs.iter().map(crate::texback::Back::range));
            }
            let writes = runs.iter().flat_map(|l| l.deferred().writes.clone()).collect();
            SUBMISSION_US[0].fetch_add(started.elapsed().saturating_sub(settled).as_micros() as u64, Ordering::Relaxed);
            submitting(0, 0);
            #[cfg(feature = "diagnostics")]
            crate::copystat::submission_ends(lock);
            let handoff = Handoff {
                number: this_submission,
                fence: *submitted,
                lists,
                firsts,
                parts,
                take,
                flown,
                gpu_owned: std::mem::take(&mut batch.gpu_owned),
                heaps: heaps_synced,
                slots: later_slots,
                fills,
                twin_needed: crate::heap_twin::needed(runs),
            };
            let sent = Sent {
                number: this_submission,
                card: None,
                back,
                own,
                texture_back_ranges,
                writes,
                handoff: Some(Box::new(handoff)),
            };
            batch.give_back();
            working(was_working);
            return Some((submitted, sent));
        }
        next("submit: waiting for the heaps' records");
        let heaps_began = std::time::Instant::now();
        drop(heaps_synced);
        if crate::heap_marks::on() {
            crate::heap_marks::heaps_waited(heaps_began.elapsed().as_nanos() as u64);
        }
        crate::descriptor::make_waiting();
        crate::heap_twin::sync(crate::heap_twin::needed(runs));
        if let Some(slots) = later_slots {
            slots.write();
        }
        split.part(15);
        let prepared = std::time::Instant::now();
        next("submit: sending");
        #[cfg(feature = "diagnostics")]
        let stamp = stamps::take();
        #[cfg(feature = "diagnostics")]
        if let Some((ahead, behind)) = stamp.and_then(stamps::lists) {
            lists.insert(0, Some(ahead));
            lists.push(Some(behind));
            firsts.iter_mut().for_each(|first| *first += 1);
        }
        #[cfg(feature = "diagnostics")]
        let sending = crate::timeline::ticks();
        if late {
            *submitted += 1;
            #[cfg(feature = "diagnostics")]
            if let Some([front, behind]) = self.span_lists(*submitted) {
                lists.insert(0, Some(front));
                lists.push(Some(behind));
                firsts.iter_mut().for_each(|first| *first += 1);
            }
            let cuts: Vec<usize> = parts.iter().filter_map(|&n| firsts.get(n).copied()).collect();
            if let Some(fills) = own.as_ref().map(|own| own.put_off()).filter(|fills| !fills.is_empty())
                && let Some((fence, value)) = card_steps::put_off::send(&self.device, &self.fence, *submitted - 1, fills)
            {
                let _ = unsafe { self.queue.Wait(&fence, value) };
            }
            if !put_beside.is_empty() {
                beside::send(&self.device, &self.queue, runs, &put_beside);
            }
            let signalled = unsafe {
                let _gpu_owned = crate::gpu_owned::arm(&batch.gpu_owned, *submitted);
                let mut from = 0;
                for to in cuts.into_iter().chain([lists.len()]) {
                    before_send(&self.queue);
                    self.queue.ExecuteCommandLists(&lists[from..to]);
                    from = to;
                }
                self.queue.Signal(&self.fence, *submitted)
            };
            awake::sent(&self.device);
            #[cfg(feature = "diagnostics")]
            crate::timeline::sent(sending, *submitted, stamp, two_queues::title_kind() == Some(two_queues::COMPUTE));
            self.card_sent();
            next("submit: noting what is in the air");
            if let Err(e) = signalled {
                fail(format_args!("a submission sent ahead could not be followed by a signal ({e})"));
            }
            split.part(5);
            let back = crate::picked::with(declared, &picked.written);
            let mut texture_back_ranges = Vec::new();
            for list in runs {
                texture_back_ranges.extend(list.deferred().texture_backs.iter().map(crate::texback::Back::range));
            }
            let writes = runs.iter().flat_map(|l| l.deferred().writes.clone()).collect();
            SUBMISSION_US[0].fetch_add((prepared - started).saturating_sub(settled).as_micros() as u64, Ordering::Relaxed);
            submitting(0, 0);
            #[cfg(feature = "diagnostics")]
            crate::copystat::submission_ends(lock);
            let sent = Sent {
                number: this_submission,
                card,
                back,
                own,
                texture_back_ranges,
                writes,
                handoff: None,
            };
            batch.give_back();
            working(was_working);
            return Some((submitted, sent));
        }
        #[cfg(feature = "diagnostics")]
        let groups: Vec<&[Option<ID3D12CommandList>]> = if self::timing() {
            firsts
                .iter()
                .zip(firsts.iter().skip(1).chain([&lists.len()]))
                .map(|(&a, &b)| &lists[a..b])
                .collect()
        } else {
            vec![&lists[..]]
        };
        #[cfg(not(feature = "diagnostics"))]
        let groups = [&lists[..]];
        submitting(2, runs.len());
        let _gpu_owned = crate::gpu_owned::arm(&batch.gpu_owned, *submitted + groups.len() as u64);
        for (i, group) in groups.iter().enumerate() {
            *submitted += 1;
            let started = std::time::Instant::now();
            unsafe {
                before_send(&self.queue);
                self.queue.ExecuteCommandLists(group);
                self.card_sent();
                if let Err(e) = self.queue.Signal(&self.fence, *submitted) {
                    fail(format_args!("host submission could not be followed by a fence signal ({e})"));
                }
                #[cfg(feature = "diagnostics")]
                crate::timeline::sent(sending, *submitted, stamp, two_queues::title_kind() == Some(two_queues::COMPUTE));
                working(false);
                {
                    #[cfg(feature = "diagnostics")]
                    let _card = crate::timeline::card_wait(Some(*submitted));
                    wait_host_fence(&self.fence, *submitted, self.event, "host submission");
                }
                stood(started);
                working(true);
            }
            #[cfg(feature = "diagnostics")]
            if self::timing() {
                let frequency = unsafe { self.queue.GetTimestampFrequency() }.unwrap_or(1);
                for (ms, op) in runs[i].slowest(frequency, usize::MAX) {
                    crate::copystat::command_took(&op, ms);
                }
            }
            #[cfg(feature = "diagnostics")]
            if self::timing() && started.elapsed() > std::time::Duration::from_millis(50) {
                let frequency = unsafe { self.queue.GetTimestampFrequency() }.unwrap_or(1);
                let commands = runs[i].notes.lock().unwrap_or_else(|e| e.into_inner()).len();
                tracing::warn!(ms = started.elapsed().as_millis(), commands, "slow host list");
                for (ms, op) in runs[i].slowest(frequency, 6) {
                    tracing::warn!("slow list command, {ms:.1} ms: {op}");
                }
            }
            let _ = (i, started);
        }
        let _ = &firsts;
        let gpu = prepared.elapsed();
        SUBMISSION_US[0].fetch_add((prepared - started).as_micros() as u64, Ordering::Relaxed);
        SUBMISSION_US[1].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::card_waited(gpu.as_micros() as u64, || {
            let pipelines: std::collections::BTreeSet<String> = runs
                .iter()
                .flat_map(|l| l.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone())
                .collect();
            let text = format!("{} lists, pipelines {pipelines:?}", runs.len());
            text.chars().take(1200).collect()
        });
        if gpu > std::time::Duration::from_millis(250) {
            let pipelines: std::collections::BTreeSet<String> = runs
                .iter()
                .flat_map(|l| l.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone())
                .collect();
            tracing::warn!(ms = gpu.as_millis(), lists = runs.len(), ?pipelines, "slow host submission");
        }
        if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
            fail(format_args!(
                "host GPU device removed after a submission of {} lists{}{}",
                runs.len(),
                self.removal_data(runs),
                last_notes(runs)
            ));
        }
        FINISHED.store(this_submission, Ordering::Release);
        bury(this_submission);
        submitting(3, runs.len());
        next("submit: copying back");
        let copying = std::time::Instant::now();
        if let Some(card) = &card {
            self.card_back(card, &mut submitted, &mut std::collections::HashSet::new());
        }
        let back = crate::picked::with(declared, &picked.written);
        hand_back(&back);
        if let Some(card) = card {
            self.card_done(card);
        }
        #[cfg(feature = "diagnostics")]
        if !back.is_empty() {
            crate::copystat::add(crate::copystat::C::BackSubmissions, 1);
        }
        #[cfg(feature = "diagnostics")]
        if back.is_empty() && runs.iter().all(|l| l.deferred().writes.is_empty()) {
            use crate::copystat::{C, add};
            add(C::NothingBack, 1);
            add(C::NothingBackUs, gpu.as_micros() as u64);
        }
        COPY_BACK[0].fetch_add(copying.elapsed().as_micros() as u64, Ordering::Relaxed);
        for list in runs {
            read_backs(list);
            for &(at, what, bytes) in &list.deferred().writes {
                what.write(at as *mut u8, bytes);
            }
        }
        self.log_messages();
        submitting(0, 0);
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_ends(lock);
        if relay() {
            crate::shadow::relay_fetched(*QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
        }
        batch.give_back();
        working(was_working);
        None
    }

    fn removal_data(&self, runs: &[&HostList]) -> String {
        let Ok(dred) = self.device.cast::<ID3D12DeviceRemovedExtendedData1>() else {
            return String::new();
        };
        let mut text = String::new();
        let mut fault_va = None;
        unsafe {
            let fault = dred.GetPageFaultAllocationOutput1();
            if fault.as_ref().is_ok_and(|f| f.PageFaultVA == 0) {
                text.push_str("; no page fault (a hang or a reset, not a bad address)");
            }
            if let Ok(fault) = fault
                && fault.PageFaultVA != 0
            {
                let va = fault.PageFaultVA;
                fault_va = Some(va);
                text.push_str(&format!("; page fault at {va:#x}"));
                for (what, head) in [
                    ("inside", fault.pHeadExistingAllocationNode),
                    ("inside freed", fault.pHeadRecentFreedAllocationNode),
                ] {
                    let mut names = Vec::new();
                    let mut node = head;
                    while let Some(n) = node.as_ref()
                        && names.len() < 8
                    {
                        let name = if n.ObjectNameW.is_null() {
                            "unnamed".to_owned()
                        } else {
                            n.ObjectNameW.to_string().unwrap_or_default()
                        };
                        names.push(format!("{name} (type {})", n.AllocationType.0));
                        node = n.pNext;
                    }
                    if !names.is_empty() {
                        text.push_str(&format!("; {what} {names:?}"));
                    }
                }
                text.push_str(&crate::shadow::near(va));
                text.push_str(&crate::descriptor::host::near_heaps(va));
                #[cfg(feature = "diagnostics")]
                text.push_str(&crate::book::at_loss(va));
            }
            if dred_faults() {
                return text;
            }
            if !dred_kept().1 {
                text.push_str("; breadcrumbs not kept in this run");
                return text;
            }
            let crumbs = match dred.GetAutoBreadcrumbsOutput() {
                Ok(crumbs) => crumbs,
                Err(e) => {
                    text.push_str(&format!("; no breadcrumbs ({e})"));
                    return text;
                }
            };
            let mut progress = Vec::new();
            let mut node = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = node.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                let ours = p.pCommandList.as_ref().map(|l| l.as_raw());
                let index = runs.iter().position(|r| Some(r.list.as_raw()) == ours);
                progress.push(format!("{done}/{} {index:?}", p.BreadcrumbCount));
                node = p.pNext;
            }
            text.push_str(&format!("; breadcrumbs (done/count, list) {progress:?}"));
            let mut plain = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = plain.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                if done < p.BreadcrumbCount && !p.pCommandHistory.is_null() {
                    let history =
                        std::slice::from_raw_parts(p.pCommandHistory, p.BreadcrumbCount as usize);
                    text.push_str(&format!(
                        "; a list stopped at command {done} of {} (op {})",
                        p.BreadcrumbCount, history[done as usize].0
                    ));
                    let list = p.pCommandList.as_ref().map(|l| l.as_raw());
                    let run = runs.iter().find(|r| Some(r.list.as_raw()) == list);
                    let named = [
                        (!p.pCommandListDebugNameW.is_null()).then(|| p.pCommandListDebugNameW.to_string().unwrap_or_default()),
                        (!p.pCommandListDebugNameA.is_null()).then(|| {
                            std::ffi::CStr::from_ptr(p.pCommandListDebugNameA.cast()).to_string_lossy().into_owned()
                        }),
                    ]
                    .into_iter()
                    .flatten()
                    .next()
                    .unwrap_or_default();
                    text.push_str(&format!(" of \"{named}\""));
                    #[cfg(feature = "diagnostics")]
                    let by_name = list_number(&named).and_then(|n| {
                        let all = LIST_NOTES.lock().unwrap_or_else(|e| e.into_inner());
                        all.get(&n).map(|(notes, pipelines, _)| (notes.upgrade(), pipelines.upgrade()))
                    });
                    #[cfg(feature = "diagnostics")]
                    let indirects = run.map(|r| r.indirects.clone()).or_else(|| {
                        let n = list_number(&named)?;
                        LIST_NOTES.lock().unwrap_or_else(|e| e.into_inner()).get(&n)?.2.upgrade()
                    });
                    #[cfg(not(feature = "diagnostics"))]
                    #[allow(clippy::type_complexity)]
                    let by_name: Option<(Option<()>, Option<std::sync::Arc<Mutex<std::collections::BTreeSet<String>>>>)> = None;
                    #[cfg(feature = "diagnostics")]
                    let noted = run.map(|r| r.notes.clone()).or_else(|| by_name.as_ref().and_then(|b| b.0.clone()));
                    let bound = run.map(|r| r.pipelines.clone()).or_else(|| by_name.as_ref().and_then(|b| b.1.clone()));
                    #[cfg(feature = "diagnostics")]
                    let markers: Vec<(u32, String)> = noted.map_or_else(Vec::new, |notes| {
                        let notes = notes.lock().unwrap_or_else(|e| e.into_inner());
                        history
                            .iter()
                            .enumerate()
                            .filter(|(_, op)| **op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
                            .zip(notes.iter())
                            .map(|((at, _), (note, range))| {
                                let place = fault_va.zip(*range).map(|(va, r)| fault_in(va, r));
                                (at as u32, format!("{note}{}", place.unwrap_or_default()))
                            })
                            .collect()
                    });
                    #[cfg(not(feature = "diagnostics"))]
                    let markers: Vec<(u32, String)> = Vec::new();
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = fault_va;
                    if done > 0 {
                        text.push_str(&in_flight(history, &markers, done as usize));
                    }
                    #[cfg(feature = "diagnostics")]
                    if let Some(indirects) = indirects {
                        text.push_str(&indirects_around(history, done as usize, &indirects));
                    }
                    if (done == 0 || markers.is_empty())
                        && let Some(bound) = bound
                    {
                        let pipelines = bound.lock().unwrap_or_else(|e| e.into_inner());
                        text.push_str(&format!(", its pipelines {pipelines:?}"));
                    }
                }
                plain = p.pNext;
            }
        }
        text
    }

    pub(crate) fn timestamp_frequency(&self) -> u64 {
        unsafe { self.queue.GetTimestampFrequency() }.unwrap_or(0)
    }

    pub(crate) fn log_messages(&self) -> Option<String> {
        let Some(queue) = &self.messages else {
            return None;
        };
        let mut first_error = None;
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut size = 0;
                if queue.GetMessage(i, None, &mut size).is_err() || size == 0 {
                    continue;
                }
                let mut buffer = vec![0u64; size.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(message), &mut size).is_ok() {
                    let m = &*message;
                    let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                    let text = String::from_utf8_lossy(text);
                    let text = text.trim_end_matches('\0');
                    tracing::warn!(id = m.ID.0, severity = m.Severity.0, "D3D12: {text}");
                    if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 && first_error.is_none() {
                        first_error = Some(text.to_owned());
                    }
                }
            }
            queue.ClearStoredMessages();
        }
        first_error
    }

    pub(crate) fn rtv(
        &self,
        resource: Option<&ID3D12Resource>,
        desc: Option<&D3D12_RENDER_TARGET_VIEW_DESC>,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let slot = self.next_rtv.fetch_add(1, Ordering::Relaxed) % RTV_RING;
        if let (Some(r), Some(d)) = (resource, desc) {
            let own = unsafe { r.GetDesc() }.Format.0 as u32;
            crate::resource::note_cast("render target", own, d.Format.0 as u32);
        }
        unsafe {
            let handle = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: self.rtv_start + (slot * self.rtv_size) as usize,
            };
            self.device
                .CreateRenderTargetView(resource, desc.map(|d| d as *const _), handle);
            handle
        }
    }

    pub(crate) fn dsv(
        &self,
        resource: &ID3D12Resource,
        desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let slot = self.next_dsv.fetch_add(1, Ordering::Relaxed) % RTV_RING;
        unsafe {
            let handle = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: self.dsv_start + (slot * self.dsv_size) as usize,
            };
            self.device
                .CreateDepthStencilView(resource, desc.map(|d| d as *const _), handle);
            handle
        }
    }

    pub(crate) fn fallback_view_heap(&self) -> Option<&ID3D12DescriptorHeap> {
        made_once(&self.fallback_view, || {
            unsafe {
                let heap: ID3D12DescriptorHeap = self
                    .device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 1,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .ok()?;
                crate::cardledger::descriptors(&heap);
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV::default(),
                    },
                };
                self.device.CreateShaderResourceView(
                    None,
                    Some(&desc),
                    heap.GetCPUDescriptorHandleForHeapStart(),
                );
                Some(heap)
            }
        })
    }

    pub(crate) fn fallback_sampler_heap(&self) -> Option<&ID3D12DescriptorHeap> {
        made_once(&self.fallback_sampler, || {
            unsafe {
                let heap: ID3D12DescriptorHeap = self
                    .device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                        NumDescriptors: 1,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .ok()?;
                crate::cardledger::descriptors(&heap);
                let desc = D3D12_SAMPLER_DESC {
                    Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
                    AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                    AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                    AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                };
                self.device
                    .CreateSampler(&desc, heap.GetCPUDescriptorHandleForHeapStart());
                Some(heap)
            }
        })
    }
}

fn made_once<T>(cell: &OnceLock<T>, make: impl FnOnce() -> Option<T>) -> Option<&T> {
    if let Some(value) = cell.get() {
        return Some(value);
    }
    match make() {
        Some(value) => Some(cell.get_or_init(|| value)),
        None => cell.get(),
    }
}

#[cfg(test)]
mod made_once_tests {
    use super::made_once;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_failure_is_tried_again_and_a_success_is_kept() {
        let cell = OnceLock::new();
        let tries = AtomicUsize::new(0);
        let make = |ok: bool| {
            tries.fetch_add(1, Ordering::Relaxed);
            ok.then_some(7)
        };
        assert_eq!(made_once(&cell, || make(false)), None);
        assert_eq!(made_once(&cell, || make(false)), None);
        assert_eq!(made_once(&cell, || make(true)), Some(&7));
        assert_eq!(made_once(&cell, || make(true)), Some(&7));
        assert_eq!(made_once(&cell, || make(false)), Some(&7));
        assert_eq!(tries.load(Ordering::Relaxed), 3, "made until it was made, then kept");
    }

    #[test]
    fn racing_callers_all_get_the_value_published_first() {
        let cell = OnceLock::new();
        assert_eq!(
            made_once(&cell, || {
                cell.set(1).unwrap();
                None
            }),
            Some(&1)
        );
        let cell = OnceLock::new();
        let got: Vec<usize> = std::thread::scope(|s| {
            let cell = &cell;
            let threads: Vec<_> = (1..=8)
                .map(|n| s.spawn(move || *made_once(cell, || (n % 2 == 0).then_some(n)).unwrap_or(&0)))
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let kept = *cell.get().expect("an even thread made one");
        assert!(got.iter().all(|&g| g == kept || g == 0), "{got:?} kept {kept}");
        assert!(got.iter().enumerate().all(|(i, &g)| (i + 1) % 2 == 1 || g == kept), "every success sees the kept value: {got:?}");
    }
}

fn refresh_within() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_REFRESH_WITHIN"))
}

fn refresh_within_covers_or_insert(spans: &mut Vec<(usize, usize)>, start: usize, end: usize) -> bool {
    let idx = spans.partition_point(|&(a, _)| a <= start);
    if idx > 0 && spans[idx - 1].1 >= end {
        return true;
    }
    let mut lo = start;
    let mut hi = end;
    let mut merge_from = idx;
    if idx > 0 && spans[idx - 1].1 >= lo {
        merge_from = idx - 1;
        lo = spans[merge_from].0;
        hi = hi.max(spans[merge_from].1);
    }
    let mut merge_to = idx;
    while merge_to < spans.len() && spans[merge_to].0 <= hi {
        hi = hi.max(spans[merge_to].1);
        merge_to += 1;
    }
    spans.splice(merge_from..merge_to, std::iter::once((lo, hi)));
    false
}

impl HostList {
    pub(crate) fn list7(&self) -> Option<&ID3D12GraphicsCommandList7> {
        self.list7.as_ref()
    }

    #[cfg(feature = "diagnostics")]
    fn stamps(&self) -> Option<&(ID3D12QueryHeap, ID3D12Resource)> {
        if !timing() && !gpu_times() {
            return None;
        }
        self.stamps
            .get_or_init(|| {
                let device = &host()?.device;
                let mut heap: Option<ID3D12QueryHeap> = None;
                let mut back: Option<ID3D12Resource> = None;
                let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: u64::from(STAMPS) * 8,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                unsafe {
                    device
                        .CreateQueryHeap(
                            &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: STAMPS, NodeMask: 0 },
                            &mut heap,
                        )
                        .ok()?;
                    device
                        .CreateCommittedResource(
                            &readback,
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            None,
                            &mut back,
                        )
                        .ok()?;
                }
                Some((heap?, back?))
            })
            .as_ref()
    }

    #[cfg(feature = "diagnostics")]
    fn slowest(&self, frequency: u64, n: usize) -> Vec<(f64, String)> {
        let notes = self.notes.lock().unwrap_or_else(|e| e.into_inner());
        let (Some((_, back)), count) = (self.stamps(), notes.len().min(STAMPS as usize - 1)) else {
            return Vec::new();
        };
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE { Begin: 0, End: (count + 1) * 8 };
        let stamps: Vec<u64> = unsafe {
            if back.Map(0, Some(&range), Some(&mut data)).is_err() {
                return Vec::new();
            }
            let s = std::slice::from_raw_parts(data.cast::<u64>(), count + 1).to_vec();
            back.Unmap(0, None);
            s
        };
        let mut times: Vec<(f64, String)> = (0..count)
            .map(|i| {
                let ticks = stamps[i + 1].saturating_sub(stamps[i]);
                (ticks as f64 * 1e3 / frequency.max(1) as f64, notes[i].0.chars().take(300).collect())
            })
            .collect();
        times.sort_by(|a, b| b.0.total_cmp(&a.0));
        times.truncate(n);
        times
    }

    #[cfg(feature = "diagnostics")]
    fn times_taken(&self) {
        let notes = self.notes.lock().unwrap_or_else(|e| e.into_inner());
        let count = notes.len().min(STAMPS as usize - 1);
        let (Some((_, back)), Some(host), 1..) = (self.stamps(), host(), count) else {
            return;
        };
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE { Begin: 0, End: (count + 1) * 8 };
        let stamps: Vec<u64> = unsafe {
            if back.Map(0, Some(&range), Some(&mut data)).is_err() {
                return;
            }
            let mapped = std::slice::from_raw_parts_mut(data.cast::<u64>(), count + 1);
            let stamps = mapped.to_vec();
            (mapped[0], mapped[count]) = (0, 0);
            back.Unmap(0, Some(&range));
            stamps
        };
        if stamps[0] == 0 || stamps[count] == 0 {
            return;
        }
        let frequency = unsafe { host.queue.GetTimestampFrequency() }.unwrap_or(1).max(1);
        for (i, (op, _)) in notes.iter().take(count).enumerate() {
            let ticks = stamps[i + 1].saturating_sub(stamps[i]);
            crate::copystat::command_took(op, ticks as f64 * 1e3 / frequency as f64);
        }
    }

    pub(crate) fn close(&self) {
        let _closing = crate::timeline::span("closing a host list");
        self.left_open[0].store(0, Ordering::Release);
        self.flush_indirect();
        self.leave_mesh();
        if crate::query::enabled() {
            self.queries.lock().unwrap_or_else(|e| e.into_inner()).close(&self.list);
        }
        self.flush_activations();
        self.twins_to_depth(false);
        self.textures_back();
        let scratch = self.indirect_args.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some((scratch, _)) = scratch {
            if close_lean() >= 2 {
                self.deferred().indirect_readable = 0;
            } else {
                self.indirect_common(&scratch);
            }
        }
        self.batches_common();
        self.between_common();
        self.placed_common();
        self.card_budget_out();
        if !coming_at_submit() {
            self.take_coming();
        }
        crate::cardmeter::end_pipeline(
            &self.list,
            crate::cardmeter::Span::from_raw(self.pipeline_meter.swap(u32::MAX, Ordering::Relaxed)),
            self.pipeline_cmds.swap(0, Ordering::Relaxed),
        );
        crate::cardmeter::end_named(
            &self.list,
            crate::cardmeter::Span::from_raw(self.meter.swap(u32::MAX, Ordering::Relaxed)),
            &self.pipelines.lock().unwrap_or_else(|e| e.into_inner()),
        );
        #[cfg(feature = "diagnostics")]
        if let Some((heap, back)) = self.stamps() {
            let count = (self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32).min(STAMPS - 1);
            unsafe {
                self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, count);
                self.list.ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, count + 1, back, 0);
            }
        }
        let closed = unsafe { self.list.Close() };
        let closed = match closed {
            Ok(()) if test_close_fail() => Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG)),
            other => other,
        };
        if let Err(e) = closed
            && !self.close_empty_after_failure(&e)
        {
            if e.code() == windows::Win32::Foundation::E_OUTOFMEMORY {
                fail(format_args!(
                    "a host command list did not close ({e}): the PC ran out of memory (lower TEXTURE QUALITY in F1, close other programs, or make the page file larger)"
                ));
            }
            fail(format_args!(
                "a host command list did not close ({e}): a command recorded into it was invalid"
            ));
        }
    }

    fn close_empty_after_failure(&self, e: &windows::core::Error) -> bool {
        static RECOVERED: AtomicU32 = AtomicU32::new(0);
        if std::env::var_os("LEILA_CLOSE_RECOVER").is_some_and(|v| v == "0") {
            return false;
        }
        let n = RECOVERED.fetch_add(1, Ordering::Relaxed) + 1;
        if n > 1000 {
            return false;
        }
        let allocator = self.allocator.lock().unwrap_or_else(|e| e.into_inner());
        let empty = unsafe { self.list.Reset(&allocator.0, None).and_then(|()| self.list.Close()) };
        drop(allocator);
        if let Err(again) = empty {
            tracing::error!(error = %again, "a host command list that did not close could not be closed empty either");
            return false;
        }
        if n <= 20 || n.is_power_of_two() {
            tracing::error!(
                error = %e,
                lists_so_far = n,
                "a host command list did not close: a command recorded into it was invalid; its work is left out of this submission and the game goes on (LEILA_CLOSE_RECOVER=0 ends the run instead)"
            );
        }
        true
    }

    pub(crate) fn refreshes_coming(&self, work: impl FnOnce() -> Vec<aside::Refresh> + Send + 'static) {
        self.take_coming();
        let at = self.deferred().copies.len();
        let coming = aside::begin(work);
        *self.coming.lock().unwrap_or_else(|e| e.into_inner()) = Some((at, coming));
    }

    fn take_coming(&self) {
        let Some((at, coming)) = self.coming.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        let found = coming.wait();
        let mut deferred = self.deferred();
        let at = at.min(deferred.copies.len());
        deferred
            .copies
            .splice(at..at, found.into_iter().map(|(shadow, from, to)| Step::Refresh(shadow, from as usize, (to - from) as usize)));
    }

    pub(crate) fn leave_open(&self) {
        if !fresh_open() {
            self.close();
            return;
        }
        self.left_open[1].store(self.epoch() + 1, Ordering::Relaxed);
        self.left_open[0].store(self.title_calls() + 1, Ordering::Release);
        FRESH_OPEN[0].fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn close_if_left_open(&self) {
        if self.left_open[0].load(Ordering::Acquire) != 0 {
            FRESH_OPEN[2].fetch_add(1, Ordering::Relaxed);
            self.close();
        }
    }

    fn still_left_open(&self) -> bool {
        let calls = self.left_open[0].swap(0, Ordering::AcqRel);
        let epoch = self.left_open[1].swap(0, Ordering::Relaxed);
        if calls == 0 {
            return false;
        }
        if calls == self.title_calls() + 1 && epoch == self.epoch() + 1 {
            return true;
        }
        FRESH_OPEN[2].fetch_add(1, Ordering::Relaxed);
        let _ = unsafe { self.list.Close() };
        false
    }

    pub(crate) fn release_scratch(&self) {
        if !scratch_pool() || !scratch_at_landing() {
            return;
        }
        let mut scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        (scratch.current, scratch.used) = (0, 0);
        let chunks = std::mem::take(&mut scratch.chunks);
        scratch.chunks = spare_what_fits(chunks);
    }

    pub(crate) fn give_prelude(&self) {
        if !prelude_pool() {
            return;
        }
        let Some(prelude) = self.prelude.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        let mut kept = PRELUDES.lock().unwrap_or_else(|e| e.into_inner());
        if kept.len() < preludes_kept() {
            kept.push(prelude);
        } else {
            drop(kept);
            drop(prelude);
            PRELUDES_ALIVE.fetch_sub(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn recycle_read_backs(&self) {
        let (backs, texture_backs) = {
            let mut deferred = self.deferred();
            (
                std::mem::take(&mut deferred.backs),
                std::mem::take(&mut deferred.texture_backs),
            )
        };
        for (buffer, _, _) in backs {
            buffer.recycle();
        }
        for back in texture_backs {
            back.recycle();
        }
    }

    pub(crate) fn reset(&self) {
        let left_open = self.still_left_open();
        self.changed_something();
        self.holding.store(false, Ordering::Relaxed);
        self.has_placed.store(false, Ordering::Relaxed);
        self.mesh_bound.store(false, Ordering::Relaxed);
        *self.indirect_run.lock().unwrap_or_else(|e| e.into_inner()) = None;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let _resetting = crate::timeline::span("resetting a host list");
        self._alive.used();
        crate::streamline::discard_pending(self.take_upscale());
        self.hudless.store(0, Ordering::Relaxed);
        if let Some((_, coming)) = self.coming.lock().unwrap_or_else(|e| e.into_inner()).take() {
            coming.wait();
        }
        self.recycle_read_backs();
        self.deferred().clear();
        self.batch_args.lock().unwrap_or_else(|e| e.into_inner()).1 = 0;
        if crate::query::enabled() {
            *self.queries.lock().unwrap_or_else(|e| e.into_inner()) = crate::query::Recording::default();
        }
        self.states.lock().unwrap_or_else(|e| e.into_inner()).trim();
        self.twins.lock().unwrap_or_else(|e| e.into_inner()).trim();
        self.alias_tracker.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.activations.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.has_prelude_uploads.store(false, Ordering::Relaxed);
        self.has_twins.store(false, Ordering::Relaxed);
        self.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clear();
        #[cfg(feature = "diagnostics")]
        self.indirects.lock().unwrap_or_else(|e| e.into_inner()).clear();
        #[cfg(feature = "diagnostics")]
        if gpu_times() && !timing() {
            self.times_taken();
        }
        #[cfg(feature = "diagnostics")]
        self.notes.lock().unwrap_or_else(|e| e.into_inner()).clear();
        for scratch in [&self.scratch, &self.shared_scratch] {
            let (chunks, shared) = {
                let mut s = scratch.lock().unwrap_or_else(|e| e.into_inner());
                (s.current, s.used) = (0, 0);
                let chunks = if scratch_pool() {
                    std::mem::take(&mut s.chunks)
                } else {
                    Vec::new()
                };
                (chunks, s.shared)
            };
            give_chunks_to(chunks, shared);
        }
        {
            let mut args = self.batch_args.lock().unwrap_or_else(|e| e.into_inner());
            args.1 = 0;
            let mut given = std::mem::take(&mut args.0);
            drop(args);
            let mut spares = BATCH_SPARES.lock().unwrap_or_else(|e| e.into_inner());
            let room = BATCH_SPARES_KEPT.saturating_sub(spares.len());
            let gone = given.split_off(room.min(given.len()));
            spares.append(&mut given);
            drop(spares);
            gone.into_iter().for_each(retire_resource);
        }
        if indirect_give_back()
            && let Some(args) = self.indirect_args.lock().unwrap_or_else(|e| e.into_inner()).take()
        {
            uav_pool::retire_uavs(vec![args]);
        }
        self.give_prelude();
        if left_open {
            FRESH_OPEN[1].fetch_add(1, Ordering::Relaxed);
        } else {
            let mut allocator = self.allocator.lock().unwrap_or_else(|e| e.into_inner());
            let (allocator, made) = &mut *allocator;
            let fresh = allocator_refresh(allocator, made, &ALLOCATOR_TRIMS[0]);
            if !fresh && let Err(e) = unsafe { allocator.Reset() } {
                fail(format_args!("{}", reset_error("allocator", &e)));
            }
            if let Err(e) = unsafe { self.list.Reset(&*allocator, None) } {
                fail(format_args!("{}", reset_error("list", &e)));
            }
        }
        if !left_open || self.meter.load(Ordering::Relaxed) == u32::MAX {
            self.meter
                .store(crate::cardmeter::begin(&self.list, crate::cardmeter::Kind::Lists).raw(), Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::ResetNs, started.elapsed().as_nanos() as u64);
    }

    pub(crate) fn changed_something(&self) {
        self.epoch.store(next_epoch(), Ordering::Relaxed);
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    pub(crate) fn title_call(&self) {
        self.title_call_keeping_mesh();
        self.leave_mesh();
    }

    pub(crate) fn title_call_keeping_mesh(&self) {
        self.title_calls.fetch_add(1, Ordering::Relaxed);
        self.flush_indirect();
    }

    pub(crate) fn mesh_bound(&self) {
        crate::mesh_rest::note_mesh_bind();
        if crate::mesh_rest::mode() != crate::mesh_rest::Mode::Off {
            self.mesh_bound.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn leave_mesh(&self) {
        if !self.mesh_bound.swap(false, Ordering::Relaxed) {
            return;
        }
        self.flush_indirect();
        if let Some((run, _)) = self.indirect_run().as_mut() {
            run.settled = false;
        }
        if crate::mesh_rest::record(&self.list) {
            self.rests.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn rests(&self) -> u64 {
        self.rests.load(Ordering::Relaxed)
    }

    pub(crate) fn title_calls(&self) -> u64 {
        self.title_calls.load(Ordering::Relaxed)
    }

    pub(crate) fn flush_indirect(&self) {
        if self.holding.load(Ordering::Relaxed) {
            self.record_held(&mut self.indirect_run());
        }
    }

    pub(crate) fn record_held(
        &self,
        run: &mut Option<(crate::indirect::merge::Run, Option<crate::indirect::merge::Held>)>,
    ) {
        if let Some((run, held)) = run.as_mut()
            && let Some(held) = held.take()
        {
            self.holding.store(false, Ordering::Relaxed);
            held.record(&self.list, run);
        }
    }

    pub(crate) fn indirect_run(
        &self,
    ) -> std::sync::MutexGuard<'_, Option<(crate::indirect::merge::Run, Option<crate::indirect::merge::Held>)>> {
        self.indirect_run.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn hold_indirect(&self) {
        self.holding.store(true, Ordering::Relaxed);
    }

    pub(crate) fn has_recorded_work(&self) -> bool {
        !self.deferred().copies.is_empty()
            || !self.states.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    pub(crate) fn transition(
        &self,
        resource: crate::object::This,
        wanted: u32,
    ) -> Option<(&'static ID3D12Resource, u32)> {
        let copy = crate::resource::host_copy(resource)?;
        let texture: &'static ID3D12Resource = unsafe { &*std::ptr::from_ref(&copy.texture) };
        let aliased = copy.aliased_rt.is_some().then(|| copy.clone());
        let wanted = legal_for(copy.flags(), wanted);
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let out = match states.entry(std::sync::Arc::as_ptr(&copy) as usize) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert((wanted, wanted, copy));
                self.changed_something();
                None
            }
            std::collections::hash_map::Entry::Occupied(mut o) => {
                let before = std::mem::replace(&mut o.get_mut().1, wanted);
                if before != wanted {
                    self.changed_something();
                }
                (before != wanted).then_some((texture, before))
            }
        };
        drop(states);
        if let Some(copy) = aliased
            && let Some(ref fp) = copy.aliased_rt
            && !crate::alias_rt::is_restoring()
        {
            let mut tracker = self.alias_tracker.lock().unwrap_or_else(|e| e.into_inner());
            let touch = tracker.record_use_site(
                copy.serial,
                &copy,
                fp,
                wanted,
                crate::alias_rt::use_via(wanted),
                crate::alias_rt::current_init(),
                crate::alias_rt::current_site(),
            );
            drop(tracker);
            if let Some(conflict) = touch.conflict {
                crate::alias_rt::read_conflict(conflict);
            }
            if touch.activate {
                if crate::alias_rt::strict() {
                    self.activations.lock().unwrap_or_else(|e| e.into_inner()).push((copy.clone(), touch.init || touch.kept));
                } else {
                    let barrier = crate::alias_rt::aliasing_barrier(texture);
                    unsafe { self.list.ResourceBarrier(&[barrier]) };
                }
            }
        }
        out
    }

    pub(crate) fn layer_may_read(&self, resource: crate::object::This, site: crate::alias_rt::Site) -> bool {
        if !crate::alias_rt::strict() {
            return true;
        }
        let Some(copy) = crate::resource::host_copy(resource) else { return true };
        let Some(fp) = &copy.aliased_rt else { return true };
        let held = self.alias_tracker.lock().unwrap_or_else(|e| e.into_inner()).held_by(copy.serial, fp);
        if !held {
            crate::alias_rt::held(site);
        }
        held
    }

    fn alias_use_now(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, wanted: u32) {
        let Some(fp) = &copy.aliased_rt else { return };
        if !crate::alias_rt::strict() {
            return;
        }
        let touch = self.alias_tracker.lock().unwrap_or_else(|e| e.into_inner()).record_use_site(
            copy.serial,
            copy,
            fp,
            wanted,
            crate::alias_rt::Via::Other,
            false,
            crate::alias_rt::Site::Twin,
        );
        if let Some(conflict) = touch.conflict {
            crate::alias_rt::read_conflict(conflict);
        }
        if touch.activate {
            unsafe { crate::alias_rt::record_activation(&self.list, &copy.texture, copy.flags(), wanted, false, false) };
        }
    }

    pub(crate) fn flush_activations(&self) {
        let pending = {
            let mut pending = self.activations.lock().unwrap_or_else(|e| e.into_inner());
            if pending.is_empty() {
                return;
            }
            std::mem::take(&mut *pending)
        };
        let states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let now: Vec<u32> = pending
            .iter()
            .map(|(copy, _)| {
                states
                    .get(&(std::sync::Arc::as_ptr(copy) as usize))
                    .map_or_else(|| copy.state.load(Ordering::Relaxed), |s| s.1)
            })
            .collect();
        drop(states);
        for ((copy, init), state) in pending.iter().zip(now) {
            unsafe { crate::alias_rt::record_activation(&self.list, &copy.texture, copy.flags(), state, false, *init) };
        }
    }

    fn settle(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, wanted: u32) {
        let wanted = legal_for(copy.flags(), wanted);
        self.changed_something();
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let before = match states.entry(std::sync::Arc::as_ptr(copy) as usize) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert((wanted, wanted, copy.clone()));
                None
            }
            std::collections::hash_map::Entry::Occupied(mut o) => {
                let before = std::mem::replace(&mut o.get_mut().1, wanted);
                (before != wanted).then_some(before)
            }
        };
        drop(states);
        if let Some(before) = before {
            let barrier = transition(
                &copy.texture,
                D3D12_RESOURCE_STATES(before as i32),
                D3D12_RESOURCE_STATES(wanted as i32),
            );
            unsafe { crate::barstat::rb(&self.list, &[barrier]) };
        }
    }

    pub(crate) fn twin_use(
        &self,
        resource: crate::object::This,
        colour: bool,
        write: bool,
    ) -> bool {
        const UNORDERED_ACCESS: u32 = 0x8;
        if !colour && !crate::resource::has_twin(resource) {
            return false;
        }
        let Some(twin) = crate::resource::twin(resource) else {
            return false;
        };
        let Some(depth) = crate::resource::host_copy(resource) else {
            return false;
        };
        let side = usize::from(colour);
        self.has_twins.store(true, Ordering::Relaxed);
        let mut twins = self.twins.lock().unwrap_or_else(|e| e.into_inner());
        let u = twins
            .entry(std::sync::Arc::as_ptr(&twin) as usize)
            .or_insert_with(|| TwinUse {
                depth: depth.clone(),
                twin: twin.clone(),
                needs: [false; 2],
                behind: [None; 2],
                writing: false,
                late: false,
            });
        let was = (u.needs, u.behind, u.writing);
        let copy = match u.behind[side] {
            Some(behind) => behind,
            None => {
                u.needs[side] = true;
                false
            }
        };
        u.behind[side] = Some(false);
        match (write, colour) {
            (true, true) => u.writing = true,
            (true, false) => u.behind[1] = Some(true),
            (false, _) => {}
        }
        if was != (u.needs, u.behind, u.writing) || copy || colour {
            self.changed_something();
        }
        if copy && !colour && twin.plane.is_some() {
            u.late = true;
            crate::resource::PLANES[2].fetch_add(1, Ordering::Relaxed);
        }
        drop(twins);
        if copy {
            self.twin_copy(&depth, &twin, colour);
        } else if colour {
            self.settle(&twin.colour, UNORDERED_ACCESS);
        }
        if colour && let Some(plane) = &twin.plane {
            self.settle(plane, UNORDERED_ACCESS);
        }
        true
    }

    fn pass_plane(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &crate::resource::Twin,
    ) {
        const UNORDERED_ACCESS: u32 = 0x8;
        const DEPTH_WRITE: u32 = 0x10;
        const PIXEL_SHADER_RESOURCE: u32 = 0x80;
        let Some(plane) = &twin.plane else { return };
        self.settle(depth, DEPTH_WRITE);
        self.alias_use_now(depth, DEPTH_WRITE);
        self.settle(plane, PIXEL_SHADER_RESOURCE);
        record_plane_pass(&self.list, &depth.texture, &plane.texture, &twin.plane_views);
        self.settle(plane, UNORDERED_ACCESS);
    }

    fn twin_copy(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &crate::resource::Twin,
        colour: bool,
    ) {
        const UNORDERED_ACCESS: u32 = 0x8;
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        let (from, to) = if colour {
            (depth, &twin.colour)
        } else {
            (&twin.colour, depth)
        };
        self.settle(from, COPY_SOURCE);
        self.settle(to, COPY_DEST);
        self.alias_use_now(depth, if colour { COPY_SOURCE } else { COPY_DEST });
        record_twin_copy(&self.list, &depth.texture, twin, colour);
        self.settle(&twin.colour, UNORDERED_ACCESS);
    }

    fn twins_to_depth(&self, depth_planes_only: bool) {
        self.twins_to_depth_where(|u| !depth_planes_only || u.twin.plane.is_some());
    }

    fn twins_to_depth_where(&self, which: impl Fn(&TwinUse) -> bool) {
        const SHADER_RESOURCE: u32 = 0x40 | 0x80;
        let mut twins = self.twins.lock().unwrap_or_else(|e| e.into_inner());
        let written: Vec<_> = twins
            .values_mut()
            .filter(|u| which(u) && (u.behind[0] == Some(true) || u.late))
            .map(|u| {
                let copy = u.behind[0] == Some(true);
                u.behind[0] = Some(false);
                u.late = false;
                (u.depth.clone(), u.twin.clone(), copy)
            })
            .collect();
        drop(twins);
        for (depth, twin, copy) in &written {
            if *copy {
                self.twin_copy(depth, twin, false);
            }
            self.pass_plane(depth, twin);
            self.settle(depth, SHADER_RESOURCE);
        }
    }

    pub(crate) fn texture_written(&self, resource: crate::object::This) {
        self.want_back(resource);
    }

    pub(crate) fn target_written(&self, resource: crate::object::This) {
        if crate::toggled!("LEILA_TEXTURE_BACK_TARGETS") {
            self.want_back(resource);
        }
    }

    fn want_back(&self, resource: crate::object::This) {
        if !crate::texback::wanted(resource) {
            return;
        }
        let mut deferred = self.deferred();
        let existing = deferred
            .back_wanted
            .iter_mut()
            .find(|target| target.owner() == resource as usize);
        match existing {
            Some(entry) if !entry.fresh() => {
                if let Some(target) = crate::texback::Target::new(resource) {
                    *entry = target;
                }
            }
            None => deferred.back_wanted.extend(crate::texback::Target::new(resource)),
            Some(_) => {}
        }
    }

    fn textures_back(&self) {
        const COPY_SOURCE: u32 = 0x800;
        let wanted = std::mem::take(&mut self.deferred().back_wanted);
        for target in wanted {
            if !target.fresh() || !target.can_land() {
                continue;
            }
            if let Some(fp) = &target.copy.aliased_rt {
                let other = self
                    .alias_tracker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .written_by_other(target.copy.serial, fp);
                if let Some(other) = other {
                    if crate::alias_rt::check() != 0 {
                        crate::alias_rt::warn_conflict("a read-back at the list's close", target.copy.serial, other);
                    }
                    if crate::alias_rt::strict() {
                        crate::alias_rt::late_read_skipped();
                        continue;
                    }
                }
            }
            self.settle(&target.copy, COPY_SOURCE);
            if let Some(back) = crate::texback::record(&self.list, target) {
                self.deferred().texture_backs.push(back);
            }
        }
    }

    pub(crate) fn twins_written(&self) -> bool {
        if !self.has_twins.load(Ordering::Relaxed) {
            return false;
        }
        let mut depth_planes = false;
        let mut aliased = false;
        {
            let mut twins = self.twins.lock().unwrap_or_else(|e| e.into_inner());
            for u in twins.values_mut().filter(|u| u.writing) {
                u.writing = false;
                u.behind[0] = Some(true);
                depth_planes |= u.twin.plane.is_some();
                aliased |= u.depth.aliased_rt.is_some();
                self.changed_something();
            }
        }
        let aliased = aliased && crate::alias_rt::strict();
        if depth_planes || aliased {
            self.flush_indirect();
            if let Some((run, _)) = self.indirect_run().as_mut() {
                run.settled = false;
            }
            self.twins_to_depth_where(|u| u.twin.plane.is_some() || (aliased && u.depth.aliased_rt.is_some()));
        }
        depth_planes
    }

    #[cfg(test)]
    pub(crate) fn back_wanted_fresh(&self, resource: crate::object::This) -> bool {
        self.deferred()
            .back_wanted
            .iter()
            .any(|t| t.owner() == resource as usize && t.fresh())
    }

    #[cfg(test)]
    pub(crate) fn texture_back_count(&self) -> usize {
        self.deferred().texture_backs.len()
    }

    fn prepare_prelude(&self, uploads: Vec<(crate::texture::PreludeUpload, bool)>, submission: u64, card_wait: bool) -> Option<PreludePlan> {
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        let host_state = |state: u32| D3D12_RESOURCE_STATES(state as i32);
        let detiles = self.deferred().detiles.clone();
        let states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let twins = self.twins.lock().unwrap_or_else(|e| e.into_inner());
        let mut syncs = Vec::new();
        for u in twins.values() {
            let real = u.twin.behind.load(Ordering::Relaxed);
            let mut behind = [real & 1 != 0, real & 2 != 0];
            for side in [0, 1] {
                if u.needs[side] && behind[side] {
                    syncs.push((u.depth.clone(), u.twin.clone(), side == 1));
                    behind = [false; 2];
                }
            }
            let left = [0, 1].map(|side| u.behind[side].unwrap_or(behind[side]));
            let left = u32::from(left[0]) | (u32::from(left[1]) << 1);
            u.twin.behind.store(left, Ordering::Relaxed);
        }
        let twins_empty = twins.is_empty();
        drop(twins);
        let ahead: Vec<usize> = if crate::alias_rt::strict() {
            (0..syncs.len()).filter(|&i| syncs[i].0.aliased_rt.is_some()).collect()
        } else {
            Vec::new()
        };
        let (aliased_prelude, ahead_activate) = {
            let uses: Vec<crate::alias_rt::PreludeUse<'_>> = ahead
                .iter()
                .filter_map(|&i| {
                    let (depth, _, colour) = &syncs[i];
                    Some(crate::alias_rt::PreludeUse {
                        serial: depth.serial,
                        footprint: depth.aliased_rt.as_ref()?,
                        write: !*colour,
                    })
                })
                .collect();
            let tracker = self.alias_tracker.lock().unwrap_or_else(|e| e.into_inner());
            crate::alias_rt::resolve_prelude_after(&tracker, &uses)
        };
        let mut ahead_activations: Vec<std::sync::Arc<crate::resource::HostTexture>> = Vec::new();
        for (k, &i) in ahead.iter().enumerate() {
            if ahead_activate.get(k).copied().unwrap_or(false) && !ahead_activations.iter().any(|d| std::sync::Arc::ptr_eq(d, &syncs[i].0)) {
                ahead_activations.push(syncs[i].0.clone());
            }
        }
        let card = self.card_plan();
        if twins_empty && uploads.is_empty() && states.is_empty() && detiles.is_empty() && aliased_prelude.is_empty() && card.is_none() {
            return None;
        }
        let mut to_copy = Vec::new();
        let mut barriers = Vec::new();
        let mut aliasing = Vec::new();
        if syncs.is_empty() && uploads.is_empty() {
            barriers.extend(states.values().filter_map(|(first, last, copy)| {
                let real = copy.state.swap(*last, Ordering::Relaxed);
                (real != *first)
                    .then(|| transition(&copy.texture, host_state(real), host_state(*first)))
            }));
        } else {
            let mut copying: ByCopy<u32> = ByCopy::default();
            for (depth, twin, colour) in &syncs {
                let (from, to) = if *colour {
                    (depth, &twin.colour)
                } else {
                    (&twin.colour, depth)
                };
                for (texture, state) in [(from, COPY_SOURCE), (to, COPY_DEST)] {
                    let key = std::sync::Arc::as_ptr(texture) as usize;
                    let real = texture.state.load(Ordering::Relaxed);
                    copying.insert(key, state);
                    if real != state {
                        to_copy.push(transition(
                            &texture.texture,
                            host_state(real),
                            host_state(state),
                        ));
                        if !states.contains_key(&key) {
                            barriers.push(transition(
                                &texture.texture,
                                host_state(state),
                                host_state(real),
                            ));
                        }
                    }
                }
            }
            for (upload, first_upload) in &uploads {
                let copy = &upload.copy;
                let key = std::sync::Arc::as_ptr(copy) as usize;
                if *first_upload && crate::pool::is_pooled(&copy.texture) {
                    aliasing.push(D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
                        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 {
                            Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                                pResourceBefore: std::mem::ManuallyDrop::new(None),
                                pResourceAfter: unsafe { std::mem::transmute_copy(&copy.texture) },
                            }),
                        },
                    });
                }
                let real = copying.get(&key).copied().unwrap_or_else(|| copy.state.load(Ordering::Relaxed));
                if real != COPY_DEST {
                    to_copy.push(transition(&copy.texture, host_state(real), host_state(COPY_DEST)));
                    if !states.contains_key(&key) {
                        barriers.push(transition(&copy.texture, host_state(COPY_DEST), host_state(real)));
                    }
                }
                copying.insert(key, COPY_DEST);
            }
            barriers.extend(states.iter().filter_map(|(key, (first, last, copy))| {
                let real = copy.state.swap(*last, Ordering::Relaxed);
                let real = copying.get(key).copied().unwrap_or(real);
                (real != *first)
                    .then(|| transition(&copy.texture, host_state(real), host_state(*first)))
            }));
        }
        let mut activations = Vec::new();
        if crate::alias_rt::strict() {
            for (copy, init) in &aliased_prelude {
                let key = std::sync::Arc::as_ptr(copy) as usize;
                let first = states.get(&key).map_or_else(|| copy.state.load(Ordering::Relaxed), |s| s.0);
                activations.push((copy.clone(), first, *init));
            }
        } else {
            for (copy, _) in &aliased_prelude {
                aliasing.push(crate::alias_rt::aliasing_barrier(&copy.texture));
            }
        }
        if barriers.is_empty()
            && syncs.is_empty()
            && uploads.is_empty()
            && detiles.is_empty()
            && aliasing.is_empty()
            && activations.is_empty()
            && card.is_none()
        {
            return None;
        }
        Some(PreludePlan {
            syncs,
            aliasing,
            to_copy,
            barriers,
            uploads,
            detiles,
            _aliased: aliased_prelude,
            activations,
            ahead_activations,
            submission,
            card_wait: (card_wait || self.card_copied_written()) && card.is_some(),
            card,
        })
    }

    fn record_prelude(&self, plan: &PreludePlan) -> Option<ID3D12CommandList> {
        let mut held = self.prelude.lock().unwrap_or_else(|e| e.into_inner());
        if held.is_none() {
            let kept = if prelude_pool() { PRELUDES.lock().unwrap_or_else(|e| e.into_inner()).pop() } else { None };
            *held = kept.or_else(|| host().and_then(|h| h.make_prelude()).map(|p| (p, now_ms())));
        }
        let Some(((allocator, list), made)) = held.as_mut() else {
            fail(format_args!("no host list for a state prelude"));
        };
        let fresh = allocator_refresh(allocator, made, &ALLOCATOR_TRIMS[1]);
        let record = |allocator: &ID3D12CommandAllocator, list: &ID3D12GraphicsCommandList, fresh: bool| unsafe {
            (if fresh { Ok(()) } else { allocator.Reset() }).and_then(|()| {
                list.Reset(allocator, None)?;
                let timed = crate::cardmeter::begin(list, crate::cardmeter::Kind::Own(crate::cardmeter::Own::Prelude));
                if let Some((ring, copies)) = &plan.card {
                    card_copy::record(list, ring, copies, plan.card_wait);
                }
                if !plan.aliasing.is_empty() {
                    crate::barstat::rb(list, &plan.aliasing);
                }
                if !plan.to_copy.is_empty() {
                    crate::barstat::rb(list, &plan.to_copy);
                }
                for depth in &plan.ahead_activations {
                    crate::alias_rt::record_activation(list, &depth.texture, depth.flags(), 0x400, true, false);
                }
                for (depth, twin, colour) in &plan.syncs {
                    record_twin_copy(list, &depth.texture, twin, *colour);
                }
                for (upload, _) in &plan.uploads {
                    upload.staging().record_detile(list, plan.submission);
                }
                for (upload, _) in &plan.uploads {
                    upload.record(list);
                }
                if !plan.barriers.is_empty() {
                    crate::barstat::rb(list, &plan.barriers);
                }
                for (copy, state, init) in &plan.activations {
                    crate::alias_rt::record_activation(list, &copy.texture, copy.flags(), *state, true, *init);
                }
                for staging in &plan.detiles {
                    staging.record_detile(list, plan.submission);
                }
                crate::cardmeter::end(list, timed);
                list.Close()
            })
        };
        let mut recorded = record(allocator, list, fresh);
        if let Err(e) = &recorded
            && e.code() == windows::Win32::Foundation::E_OUTOFMEMORY
        {
            let freed = free_all_spares();
            for (upload, _) in &plan.uploads {
                upload.staging().unrecord_detile(plan.submission);
            }
            for staging in &plan.detiles {
                staging.unrecord_detile(plan.submission);
            }
            let again: windows::core::Result<ID3D12CommandAllocator> = host()
                .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
                .and_then(|h| unsafe { h.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) });
            if let Ok(again) = again {
                retire(std::mem::replace(allocator, again));
                *made = now_ms();
                recorded = record(allocator, list, true);
                let times = PRELUDE_RETRIED.fetch_add(1, Ordering::Relaxed) + 1;
                if times.is_power_of_two() {
                    tracing::warn!(
                        freed_mb = freed >> 20,
                        times,
                        ok = recorded.is_ok(),
                        "a host state prelude refused for want of memory (0x8007000E) was recorded again on a new allocator once the spares were freed"
                    );
                }
            }
        }
        if let Err(e) = recorded {
            fail(format_args!("a host state prelude did not record ({e})"));
        }
        list.cast().ok()
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_op(&self, what: impl FnOnce() -> String) {
        self.note(what, None);
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_read(&self, what: impl FnOnce() -> String, range: (u64, u64)) {
        self.note(what, Some(range));
    }

    #[cfg(feature = "diagnostics")]
    fn note(&self, what: impl FnOnce() -> String, range: Option<(u64, u64)>) {
        let dred = dred_on();
        if !dred && !timing() && !gpu_times() {
            crate::capture::op(std::ptr::from_ref(self) as usize, what);
            return;
        }
        {
            let started = std::time::Instant::now();
            let at = self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32;
            if let Some((heap, _)) = self.stamps() && at < STAMPS - 1 {
                unsafe { self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, at) };
            }
            let what = what();
            crate::capture::op(std::ptr::from_ref(self) as usize, || what.clone());
            if dred {
                let text: Vec<u16> = what.encode_utf16().chain([0]).collect();
                const UNICODE: u32 = 0;
                unsafe {
                    self.list.SetMarker(UNICODE, Some(text.as_ptr().cast()), 2 * text.len() as u32)
                };
            }
            self.notes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((what, range));
            crate::copystat::add(crate::copystat::C::NoteNs, started.elapsed().as_nanos() as u64);
        }
    }

    pub(crate) fn untouched(&self) -> bool {
        {
            let deferred = self.deferred();
            if !(deferred.copies.is_empty()
                && deferred.uploads.is_empty()
                && deferred.kept.is_empty()
                && deferred.textures.is_empty()
                && deferred.writes.is_empty()
                && deferred.backs.is_empty()
                && deferred.texture_backs.is_empty())
            {
                return false;
            }
        }
        self.states.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
            && self.twins.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn ran_indirect(&self, pipeline: usize, name: &str, kind: u32, count: u32, user: &[u32]) {
        if dred_on() || dred_light() {
            self.indirects.lock().unwrap_or_else(|e| e.into_inner()).note(pipeline, name, kind, count, user);
        }
    }

    pub(crate) fn used_pipeline(&self, name: &str) {
        {
            let mut pipelines = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
            let room = if crate::cardmeter::pipelines() || crate::cardmeter::times() { usize::MAX } else { PIPELINE_NAMES_KEPT };
            if pipelines.len() < room && !pipelines.contains(name) {
                pipelines.insert(name.to_owned());
            }
        }
    }

    fn meter_pipeline(&self, name: &str) {
        if crate::cardmeter::pipelines() {
            crate::cardmeter::end_pipeline(
                &self.list,
                crate::cardmeter::Span::from_raw(self.pipeline_meter.swap(u32::MAX, Ordering::Relaxed)),
                self.pipeline_cmds.swap(0, Ordering::Relaxed),
            );
            self.pipeline_meter.store(crate::cardmeter::begin_named(&self.list, name).raw(), Ordering::Relaxed);
        }
    }

    pub(crate) fn metered_command(&self) {
        if crate::cardmeter::pipelines() {
            self.pipeline_cmds.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn bind_pipeline(&self, name: &str, pso: &ID3D12PipelineState, root: &ID3D12RootSignature) {
        self.meter_pipeline(name);
        {
            let mut deferred = self.deferred();
            if !deferred.bound.insert(pso.as_raw() as usize) {
                return;
            }
            deferred.kept.push(pso.clone().into());
            if deferred.bound.insert(root.as_raw() as usize) {
                deferred.kept.push(root.clone().into());
            }
        }
        self.used_pipeline(name);
    }

    #[cfg(test)]
    pub(crate) fn kept_len(&self) -> usize {
        self.deferred().kept.len()
    }

    fn deferred(&self) -> std::sync::MutexGuard<'_, Deferred> {
        self.deferred.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn defer_copy(&self, dst: *mut u8, src: *const u8, len: usize) {
        let mut deferred = self.deferred();
        let copy_dst = dst as usize;
        deferred.placed_written.retain(|(a, b, _)| *b <= copy_dst || *a >= copy_dst.saturating_add(len));
        COPIES_JOINED[0].fetch_add(1, Ordering::Relaxed);
        if let Some(Step::Copy(d, s, n)) = deferred.copies.last_mut()
            && continues((*d, *s, *n), (dst as usize, src as usize, len))
        {
            COPIES_JOINED[1].fetch_add(1, Ordering::Relaxed);
            if join_copies() {
                *n += len;
                return;
            }
        }
        deferred
            .copies
            .push(Step::Copy(dst as usize, src as usize, len));
        deferred.title_written();
        self.changed_something();
    }

    pub(crate) fn defer_fill(&self, dst: *mut u8, src: *const u8, len: usize) {
        self.deferred()
            .copies
            .push(Step::Fill(dst as usize, src as usize, len, None));
    }

    pub(crate) fn fill_scratch(&self, src: *const u8, len: u64) -> Option<u64> {
        let key = (src as usize, len as usize);
        let known = self.deferred().filled.get(&key).copied();
        if known.is_some() {
            return known;
        }
        if card_steps::stage() > 0
            && scratch_shared()
            && let Some(gpu) = self.fill_scratch_shared(key, src, len)
        {
            return Some(gpu);
        }
        let (gpu, to) = self.scratch(len)?;
        self.defer_fill(to, src, len as usize);
        self.deferred().filled.insert(key, gpu);
        Some(gpu)
    }

    fn fill_scratch_shared(&self, key: (usize, usize), src: *const u8, len: u64) -> Option<u64> {
        let (buffer, gpu, at, to) = self.scratch_alloc_from(&self.shared_scratch, len, true)?;
        let fill = card_steps::FillTo::Buffer(buffer.expect("need_buffer"), at);
        let mut deferred = self.deferred();
        deferred.copies.push(Step::Fill(to as usize, src as usize, len as usize, Some(fill)));
        deferred.filled.insert(key, gpu);
        Some(gpu)
    }

    pub(crate) fn constants_held(&self, src: *const u8, len: u64, slot: (usize, u32)) -> Option<(ID3D12Resource, u64)> {
        let key = (src as usize, len as usize);
        if cbv_once() {
            let mut deferred = self.deferred();
            if let Some((buffer, gpu, to, shared)) = deferred.constants.get(&key).cloned() {
                let left = shared
                    || deferred.copies.iter_mut().rev().take(256).any(|step| match step {
                        Step::Fill(dst, _, _, fill_to) if *dst == to => {
                            *fill_to = None;
                            true
                        }
                        _ => false,
                    });
                if left {
                    if !shared && let Some(known) = deferred.constants.get_mut(&key) {
                        known.3 = true;
                    }
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::add(crate::copystat::C::CbvShared, 1);
                    return Some((buffer, gpu));
                }
            }
        }
        let (buffer, gpu, to) = self.scratch_held(len)?;
        self.defer_constants(to, src, len as usize, slot);
        if cbv_once() {
            self.deferred().constants.insert(key, (buffer.clone(), gpu, to as usize, false));
        }
        Some((buffer, gpu))
    }

    fn defer_constants(&self, dst: *mut u8, src: *const u8, len: usize, slot: (usize, u32)) {
        self.deferred()
            .copies
            .push(Step::Fill(dst as usize, src as usize, len, Some(card_steps::FillTo::Slot(slot.0, slot.1))));
    }

    pub(crate) fn defer_fill_buffer(&self, buffer: &ID3D12Resource, dst: *mut u8, src: *const u8, len: usize) {
        let to = (card_steps::stage() > 1).then(|| card_steps::FillTo::Buffer(buffer.clone(), 0));
        self.deferred().copies.push(Step::Fill(dst as usize, src as usize, len, to));
    }

    pub(crate) fn defer_refresh(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
    ) {
        let mut deferred = self.deferred();
        let ptr = std::sync::Arc::as_ptr(shadow) as usize;
        let key = (ptr, address, len);
        if !deferred.refreshed.insert(key) {
            return;
        }
        if len > 0 && refresh_within() {
            let end = address.saturating_add(len);
            let spans = deferred.refreshed_spans.entry(ptr).or_default();
            if refresh_within_covers_or_insert(spans, address, end) {
                return;
            }
        }
        deferred
            .copies
            .push(Step::Refresh(shadow.clone(), address, len));
    }

    pub(crate) fn defer_gpu_write(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
    ) {
        let mut deferred = self.deferred();
        if let Some(log) = &mut deferred.batch_writes {
            log.note(address as u64, len as u64);
        }
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len);
        if deferred.gpu_written.insert(key) || !declare_once() {
            deferred.copies.push(Step::GpuWrite(shadow.clone(), address, len));
        }
    }

    pub(crate) fn defer_gpu_owned(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
    ) {
        let mut deferred = self.deferred();
        if let Some(log) = &mut deferred.batch_writes {
            log.note(address as u64, len as u64);
        }
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len);
        if deferred.gpu_written.insert(key) || !declare_once() {
            deferred.copies.push(Step::GpuOwned(shadow.clone(), address, len));
        }
    }

    pub(crate) fn batch_opened(&self) {
        self.deferred().batch_writes = Some(crate::indirect::batch::WriteLog::default());
    }

    pub(crate) fn note_batch_write(&self, address: u64, len: u64) {
        let mut deferred = self.deferred();
        if let Some(log) = &mut deferred.batch_writes {
            log.note(address, len);
        }
        card_copy::wrote(&mut deferred, address, len);
    }

    pub(crate) fn batch_written(&self, address: u64, len: u64) -> bool {
        self.deferred().batch_writes.as_ref().is_none_or(|log| log.touches(address, len))
    }

    pub(crate) fn defer_read_back(&self, buffer: crate::texback::ReadBack, dst: *mut u8, shape: crate::resource::ReadbackRows) {
        self.deferred().backs.push((buffer, dst as usize, shape));
    }

    #[cfg(test)]
    pub(crate) fn defer_texture_back(&self, back: crate::texback::Back) {
        self.deferred().texture_backs.push(back);
    }

    pub(crate) fn defer_write(&self, dst: *mut u8, what: crate::queue::Written, bytes: usize) {
        self.deferred().writes.push((dst as usize, what, bytes));
    }

    pub(crate) fn query_readback(&self) -> Option<(&ID3D12Resource, usize)> {
        self.query_readback.get_or_init(crate::query::readback).as_ref().map(|(buffer, data)| (buffer, *data))
    }

    pub(crate) fn taint_queries(&self) {
        if crate::query::enabled() {
            self.queries.lock().unwrap_or_else(|e| e.into_inner()).taint();
        }
    }

    pub(crate) fn upload(&self, host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        let shared = card_steps::stage() > 1;
        if upload_pool_most() > 0 {
            let class = size.max(64 << 10).next_power_of_two();
            let chunk = match take_upload(shared, class) {
                Some(chunk) => chunk,
                None => {
                    let (buffer, data) = if shared { host.shared_buffer(class)? } else { host.upload_buffer(class)? };
                    crate::cardledger::shared_use(&buffer, crate::cardledger::Use::ListUpload);
                    name(&buffer, || format!("list upload, pooled {class:#x}"));
                    {
                        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
                        Chunk { buffer, data: data as usize, gpu, wb: false, card: false }
                    }
                }
            };
            let out = (chunk.buffer.clone(), chunk.data as *mut u8);
            self.deferred().pooled.push((chunk, class, shared));
            return Some(out);
        }
        let (buffer, data) = if shared {
            recycled(recycle::Kind::Shared, size, |size| host.shared_buffer(size))?
        } else {
            recycled(recycle::Kind::Upload, size, |size| host.upload_buffer(size))?
        };
        crate::cardledger::shared_use(&buffer, crate::cardledger::Use::ListUpload);
        name(&buffer, || format!("list upload {size:#x}"));
        self.deferred().hold_upload(buffer.clone(), size);
        Some((buffer, data))
    }

    pub(crate) fn scratch(&self, len: u64) -> Option<(u64, *mut u8)> {
        let (_, gpu, _, data) = self.scratch_alloc(len, false)?;
        Some((gpu, data))
    }

    pub(crate) fn scratch_held(&self, len: u64) -> Option<(ID3D12Resource, u64, *mut u8)> {
        let (buffer, gpu, _, data) = self.scratch_alloc(len, true)?;
        Some((buffer.expect("need_buffer"), gpu, data))
    }

    fn scratch_at(&self, len: u64) -> Option<(ID3D12Resource, u64, *mut u8)> {
        let (buffer, _, at, data) = self.scratch_alloc(len, true)?;
        Some((buffer.expect("need_buffer"), at, data))
    }

    fn scratch_alloc(&self, len: u64, need_buffer: bool) -> Option<(Option<ID3D12Resource>, u64, u64, *mut u8)> {
        self.scratch_alloc_from(&self.scratch, len, need_buffer)
    }

    fn scratch_alloc_from(
        &self,
        scratch: &Mutex<Scratch>,
        len: u64,
        need_buffer: bool,
    ) -> Option<(Option<ID3D12Resource>, u64, u64, *mut u8)> {
        let host = host()?;
        let mut s = scratch.lock().unwrap_or_else(|e| e.into_inner());
        let shared = s.shared;
        let len = len.max(1).next_multiple_of(256);
        if len > SCRATCH_CHUNK {
            drop(s);
            let (buffer, data) = if shared { host.shared_buffer(len)? } else { host.upload_buffer(len)? };
            crate::cardledger::shared_use(&buffer, crate::cardledger::Use::ListScratch);
            name(&buffer, || format!("list {}scratch {len:#x}", if shared { "shared " } else { "" }));
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            let out_buf = need_buffer.then(|| buffer.clone());
            self.deferred().hold_upload(buffer, len);
            return Some((out_buf, gpu, 0, data));
        }
        while s.current < s.chunks.len() && s.used + len > s.chunks[s.current].1 {
            (s.current, s.used) = (s.current + 1, 0);
        }
        if s.current == s.chunks.len() {
            let size = if scratch_pool() && s.chunks.is_empty() && len <= SCRATCH_FIRST {
                SCRATCH_FIRST
            } else {
                SCRATCH_CHUNK
            };
            let (chunk, size) = take_chunk_kind(host, size, !shared && scratch_wb(host), shared, !shared && scratch_card(host))?;
            s.chunks.push((chunk, size));
            s.used = 0;
        }
        let chunk = &s.chunks[s.current].0;
        let at = s.used;
        let gpu = chunk.gpu + at;
        let ptr = (chunk.data + at as usize) as *mut u8;
        let out_buf = need_buffer.then(|| chunk.buffer.clone());
        s.used += len;
        Some((out_buf, gpu, at, ptr))
    }

    pub(crate) fn scratch_kept(&self) -> u64 {
        [&self.scratch, &self.shared_scratch]
            .into_iter()
            .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()).chunks.iter().map(|c| c.1).sum::<u64>())
            .sum()
    }

    pub(crate) fn budget(&self) -> Option<(&ID3D12Resource, u64)> {
        let budget = self.budget.get_or_init(Budget::new).as_ref()?;
        let (buffer, offset) = budget.place();
        let data = budget.data();
        let card = self.card_budget.get_or_init(|| self.make_card_budget()).as_ref();
        let mut deferred = self.deferred();
        if !deferred.budget_zeroed {
            deferred.budget_zeroed = true;
            let at = data;
            let notes = Box::new(move || unsafe {
                let words = at as *mut u32;
                let (largest, all) = (words.add(1).read_volatile(), words.add(2).read_volatile());
                MESH_GROUPS[0].fetch_max(u64::from(largest), Ordering::Relaxed);
                MESH_GROUPS[1].fetch_add(u64::from(all), Ordering::Relaxed);
                let (refused, biggest) = (words.add(3).read_volatile(), words.add(4).read_volatile());
                BUDGET_NOTES[0].fetch_add(u64::from(refused), Ordering::Relaxed);
                BUDGET_NOTES[1].fetch_max(u64::from(biggest), Ordering::Relaxed);
                for k in 0..5 {
                    words.add(k).write_volatile(0);
                }
            });
            deferred.copies.push(Step::Host(notes, (0, 0)));
            drop(deferred);
            if let Some(card) = card {
                self.zero_card_budget(card);
            }
        }
        let (resource, gpu) = unsafe {
            card.map_or_else(
                || (buffer, buffer.GetGPUVirtualAddress() + offset),
                |card| (card, card.GetGPUVirtualAddress()),
            )
        };
        Some((resource, gpu))
    }

    fn make_card_budget(&self) -> Option<ID3D12Resource> {
        if !card_budget() {
            return None;
        }
        self.list.cast::<ID3D12GraphicsCommandList2>().ok()?;
        let buffer = uav_pool::take_uav(host()?, uav_pool::CARD_BUDGET_BYTES)?;
        name(&buffer, || "indirect budget".to_owned());
        crate::cardledger::retag(&buffer, crate::cardledger::Kind::Indirect);
        crate::cardledger::asked(&buffer, 20);
        Some(buffer)
    }

    fn zero_card_budget(&self, card: &ID3D12Resource) {
        let Ok(list2) = self.list.cast::<ID3D12GraphicsCommandList2>() else {
            return;
        };
        let at = unsafe { card.GetGPUVirtualAddress() };
        let zeros = [0u64, 4, 8, 12, 16].map(|offset| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
            Dest: at + offset,
            Value: 0,
        });
        unsafe {
            crate::barstat::rb(&self.list, &[transition(
                card,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            list2.WriteBufferImmediate(zeros.len() as u32, zeros.as_ptr(), None);
            crate::barstat::rb(&self.list, &[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
    }

    fn card_budget_out(&self) {
        if !self.deferred().budget_zeroed || close_lean() >= 1 {
            return;
        }
        let (Some(Some(card)), Some(Some(budget))) =
            (self.card_budget.get(), self.budget.get())
        else {
            return;
        };
        let (mapped, offset) = budget.place();
        unsafe {
            crate::barstat::rb(&self.list, &[transition(
                card,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            { let _m = crate::marks::copy(&*self.list, "ours: card budget out"); self.list.CopyBufferRegion(mapped, offset + 4, card, 4, 16); }
            crate::barstat::rb(&self.list, &[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
    }

    pub(crate) fn copy_scratch(&self, size: u64) -> Option<ID3D12Resource> {
        let bucket = uav_pool::uav_bucket_size(size);
        let buffer = uav_pool::take_uav(host()?, bucket)?;
        crate::cardledger::asked(&buffer, size);
        self.deferred().retired_uavs.push((buffer.clone(), bucket));
        Some(buffer)
    }

    pub(crate) fn indirect_scratch(&self, size: u64) -> Option<ID3D12Resource> {
        let needed = size.max(crate::ahead::SIZE);
        let mut slot = self.indirect_args.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((buffer, cap)) = &*slot
            && *cap >= needed
        {
            return Some(buffer.clone());
        }
        let prev = slot.as_ref().map_or(0, |(_, cap)| *cap);
        let alloc = uav_pool::uav_bucket_size(prev.saturating_mul(2).max(needed));
        let buffer = uav_pool::take_uav(host()?, alloc)?;
        name(&buffer, || format!("indirect arguments {alloc:#x}"));
        crate::cardledger::retag(&buffer, crate::cardledger::Kind::Indirect);
        crate::cardledger::asked(&buffer, size);
        let old = slot.replace((buffer.clone(), alloc));
        drop(slot);
        if let Some((old_buf, old_cap)) = old {
            self.indirect_common(&old_buf);
            self.deferred().retired_uavs.push((old_buf, old_cap));
        }
        Some(buffer)
    }

    pub(crate) fn batch_place(&self) -> Option<(ID3D12Resource, u32, D3D12_RESOURCE_STATES)> {
        use crate::indirect::batch::{JOBS, SLOT};
        let mut args = self.batch_args.lock().unwrap_or_else(|e| e.into_inner());
        let (buffer, i) = ((args.1 / BATCHES) as usize, args.1 % BATCHES);
        if buffer == args.0.len() {
            let spare = BATCH_SPARES.lock().unwrap_or_else(|e| e.into_inner()).pop();
            let made = match spare {
                Some(spare) => spare,
                None => {
                    let size = uav_pool::BATCH_ARGS_BYTES;
                    let made = uav_pool::take_uav(host()?, size)?;
                    name(&made, || format!("indirect batches {size:#x}"));
                    crate::cardledger::retag(&made, crate::cardledger::Kind::Indirect);
                    made
                }
            };
            args.0.push(made);
        }
        args.1 += 1;
        let state = if i == 0 { D3D12_RESOURCE_STATE_COMMON } else { D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT };
        Some((args.0[buffer].clone(), i * JOBS * SLOT, state))
    }

    fn between_common(&self) {
        let between = std::mem::take(&mut self.deferred().between_uavs);
        if between.is_empty() {
            return;
        }
        let barriers: Vec<D3D12_RESOURCE_BARRIER> = between
            .iter()
            .map(|(b, _)| transition(b, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON))
            .collect();
        unsafe { self.list.ResourceBarrier(&barriers) };
        self.deferred().retired_uavs.extend(between);
    }

    fn batches_common(&self) {
        let mut args = self.batch_args.lock().unwrap_or_else(|e| e.into_inner());
        let used = std::mem::take(&mut args.1).div_ceil(BATCHES) as usize;
        if close_lean() >= 2 {
            return;
        }
        let barriers: Vec<D3D12_RESOURCE_BARRIER> = args.0[..used]
            .iter()
            .map(|b| transition(b, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COMMON))
            .collect();
        if !barriers.is_empty() {
            unsafe { crate::barstat::rb(&self.list, &barriers) };
        }
    }

    fn indirect_common(&self, scratch: &ID3D12Resource) {
        {
            let mut deferred = self.deferred();
            if deferred.indirect_readable != scratch.as_raw() as usize {
                return;
            }
            deferred.indirect_readable = 0;
        }
        let barrier = transition(
            scratch,
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
            D3D12_RESOURCE_STATE_COMMON,
        );
        unsafe { crate::barstat::rb(&self.list, &[barrier]) };
    }

    pub(crate) fn indirect_state(&self, scratch: &ID3D12Resource) -> D3D12_RESOURCE_STATES {
        if self.deferred().indirect_readable == scratch.as_raw() as usize {
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT
        } else {
            D3D12_RESOURCE_STATE_COMMON
        }
    }

    pub(crate) fn indirect_readable(&self, scratch: &ID3D12Resource) {
        self.deferred().indirect_readable = scratch.as_raw() as usize;
    }

    pub(crate) fn hold(&self, object: Box<dyn Send>) {
        self.deferred().held.push(object);
    }

    pub(crate) fn keep(&self, object: &impl Interface) {
        if let Ok(object) = object.cast::<windows::core::IUnknown>() {
            self.deferred().kept.push(object);
        }
    }

    pub(crate) fn keep_fg_snapshot(&self, snapshot: std::sync::Arc<crate::streamline::FgSnapshot>) {
        self.deferred().fg_snapshots.push(snapshot);
    }

    pub(crate) fn first_use(&self, key: usize) -> bool {
        self.deferred().textures.insert(key)
    }

    pub(crate) fn used(&self, key: usize) -> bool {
        self.deferred().textures.contains(&key)
    }

    pub(crate) fn record_framegen_camera(
        &self,
        record: impl FnOnce(&mut crate::streamline::fsr::camera::Recording),
    ) {
        record(&mut self.deferred().framegen_camera);
    }

    pub(crate) fn mark_upscale(&self, id: u64) {
        if crate::streamline::fsr::ml_active() {
            self.record_framegen_camera(|camera| camera.mark_upscale());
        }
        crate::streamline::discard_pending(self.upscale.swap(id, Ordering::Relaxed));
    }

    pub(crate) fn take_upscale(&self) -> u64 {
        self.upscale.swap(0, Ordering::Relaxed)
    }

    pub(crate) fn mark_hudless(&self, id: u64) {
        self.hudless.store(id, Ordering::Relaxed);
    }

    pub(crate) fn hudless(&self) -> u64 {
        self.hudless.load(Ordering::Relaxed)
    }

    pub(crate) fn take_hudless(&self) -> u64 {
        self.hudless.swap(0, Ordering::Relaxed)
    }

    pub(crate) fn defer(&self, work: impl Fn() + Send + 'static) {
        let mut deferred = self.deferred();
        deferred.copies.push(Step::Run(Box::new(work)));
        deferred.title_written();
        drop(deferred);
        self.changed_something();
    }

    pub(crate) fn defer_host(&self, work: impl Fn() + Send + 'static) {
        self.deferred().copies.push(Step::Host(Box::new(work), (0, 0)));
    }

    pub(crate) fn defer_host_read(&self, from: usize, len: usize, work: impl Fn() + Send + 'static) {
        self.deferred().copies.push(Step::Host(Box::new(work), (from, from + len)));
    }

    pub(crate) fn defer_texture(&self, staging: std::sync::Arc<crate::texture::Staging>) {
        self.deferred().copies.push(Step::Texture(staging));
    }

    pub(crate) fn detile_first(&self, staging: std::sync::Arc<crate::texture::Staging>) {
        self.deferred().detiles.push(staging);
    }

    pub(crate) fn defer_prelude_upload(&self, upload: crate::texture::PreludeUpload) {
        let mut deferred = self.deferred();
        deferred.copies.push(Step::Texture(upload.staging()));
        deferred.prelude_uploads.push(upload);
        self.has_prelude_uploads.store(true, Ordering::Relaxed);
    }

    fn prelude_uploads(&self, batch: &mut Batch) -> Vec<(crate::texture::PreludeUpload, bool)> {
        if !self.has_prelude_uploads.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let waiting = self.deferred().prelude_uploads.clone();
        if waiting.is_empty() {
            return Vec::new();
        }
        batch.refresh_textures();
        waiting
            .into_iter()
            .filter_map(|upload| {
                let first = upload.finish_refresh();
                if upload.was_hoisted() {
                    crate::texture::hoist::own_list(first.is_some());
                }
                first.map(|first| (upload, first))
            })
            .collect()
    }

    fn claim_hoisted(
        &self,
        batch: &mut Batch,
        hoisted: Vec<crate::texture::PreludeUpload>,
    ) -> Vec<(crate::texture::PreludeUpload, bool)> {
        for upload in &hoisted {
            let staging = upload.staging();
            if batch.texture_due_staging(&staging) {
                batch.due.push(staging);
            }
        }
        batch.refresh_textures();
        let total = hoisted.len();
        let claimed: Vec<_> = hoisted
            .into_iter()
            .filter_map(|upload| upload.finish_refresh().map(|first| (upload, first)))
            .collect();
        crate::texture::hoist::claimed(claimed.len(), total - claimed.len());
        let mut deferred = self.deferred();
        for (upload, _) in &claimed {
            upload.note_hoisted();
            deferred.hoisted_uploads.push(upload.clone());
        }
        claimed
    }

    pub(crate) fn plane_upload(
        &self,
        size: u64,
        read: (usize, usize),
        fill: impl Fn(usize) + Send + 'static,
    ) -> Option<ID3D12Resource> {
        let (chunk, size) = take_chunk(host()?, size, false)?;
        crate::streamline::note_plane_upload();
        let source = chunk.buffer.clone();
        let destination = chunk.data;
        let mut deferred = self.deferred();
        deferred.plane_uploads.push((chunk, size));
        deferred.copies.push(Step::Plane(read, Box::new(move || fill(destination))));
        Some(source)
    }

    pub(crate) fn at_submit(&self, work: impl Fn() + Send + 'static) {
        self.deferred().copies.push(Step::Plane((0, 0), Box::new(work)));
    }

    fn run_deferred(&self, batch: &mut Batch, air: &[(usize, usize)], n: usize, taken: impl Fn(usize) -> bool) {
        #[cfg(feature = "diagnostics")]
        use crate::copystat::{C, add};
        let (mut us, mut bytes) = (std::time::Duration::ZERO, 0u64);
        #[cfg(feature = "diagnostics")]
        let (mut copies, mut refreshes, mut refreshed) = (0u64, 0u64, 0u64);
        for (i, step) in self.deferred().copies.iter().enumerate() {
            if let &Step::Copy(dst, src, len) = step {
                if taken(i) {
                    batch.flush_copy();
                    continue;
                }
                #[cfg(feature = "diagnostics")]
                {
                    copies += 1;
                }
                if join_copies() && batch.join_copy((dst, src, len)) {
                    batch.title_wrote(dst, len);
                    bytes += len as u64;
                    continue;
                }
                batch.flush_copy();
                batch.fill();
                batch.title_wrote(dst, len);
                batch.copy = Some((dst, src, len));
                if !join_copies() {
                    batch.flush_copy();
                }
                bytes += len as u64;
                continue;
            }
            batch.flush_copy();
            if matches!(step, Step::Fill(..)) && taken(i) {
                continue;
            }
            let (started, copied) = match step {
                &Step::Copy(_, _, _) => unreachable!(),
                &Step::Fill(dst, src, len, _) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        copies += 1;
                    }
                    crate::port::filled(src, len);
                    if !batch.forwards.is_empty()
                        && let Some(f) = batch.forwards.iter().find(|f| f.fill == (n, i))
                        && let Some(from) = batch.kept.iter().find(|k| k.0 == f.copy).and_then(|k| k.1.get(f.at..f.at + len))
                    {
                        let started = std::time::Instant::now();
                        unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), dst as *mut u8, len) };
                        place::STATS[4].fetch_add(1, Ordering::Relaxed);
                        (started, len)
                    } else if wide_fills() {
                        batch.fills.push((dst, src, len));
                        bytes += len as u64;
                        continue;
                    } else {
                        let started = std::time::Instant::now();
                        copy_mapped(dst as *mut u8, src as *const u8, len, false);
                        (started, len)
                    }
                }
                Step::Placed(p) => {
                    let started = std::time::Instant::now();
                    if crate::heap_marks::on() && crate::descriptor::in_shader_heap(p.dst, p.len) {
                        crate::heap_marks::prep_wrote();
                    }
                    let free = !touches(air, p.src, p.src + p.len) && !touches(air, p.dst, p.dst + p.len);
                    batch.fill();
                    if free {
                        batch.title_wrote(p.dst, p.len);
                    }
                    let kept = batch.forwards.iter().any(|f| f.copy == (n, i));
                    match p.prepare(free, kept) {
                        Some((bytes, true)) => {
                            if kept {
                                batch.kept.push(((n, i), bytes.clone()));
                            }
                            batch.placed.push((p.shadow.clone(), p.dst, bytes));
                        }
                        Some((bytes, false)) if kept => batch.kept.push(((n, i), bytes)),
                        _ => {}
                    }
                    (started, p.len)
                }
                Step::Refresh(shadow, address, len) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        refreshes += 1;
                        refreshed += *len as u64;
                    }
                    batch.add(shadow, *address, *len);
                    continue;
                }
                Step::Run(work) | Step::Host(work, _) => {
                    batch.fill();
                    #[cfg(feature = "diagnostics")]
                    let run_started = std::time::Instant::now();
                    if matches!(step, Step::Run(_)) {
                        batch.title_written();
                        if crate::heap_marks::on() {
                            crate::heap_marks::prep_wrote();
                        }
                    }
                    let _step = crate::timeline::span("a step of ours");
                    work();
                    if matches!(step, Step::Run(_)) {
                        crate::watch::ask_once_end();
                        crate::heap_twin::ours(0, usize::MAX);
                    }
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Runs, 1);
                        add(C::RunUs, run_started.elapsed().as_micros() as u64);
                    }
                    continue;
                }
                Step::GpuWrite(shadow, address, len) => {
                    batch.flush_one(shadow);
                    #[cfg(feature = "diagnostics")]
                    add(C::GpuWrites, 1);
                    if batch.note_gpu_write(shadow, *address, *len) {
                        #[cfg(feature = "diagnostics")]
                        let snapshot = std::time::Instant::now();
                        shadow.writing(*address, *len);
                        #[cfg(feature = "diagnostics")]
                        add(C::SnapshotUs, snapshot.elapsed().as_micros() as u64);
                    }
                    continue;
                }
                Step::GpuOwned(shadow, address, len) => {
                    batch.flush_one(shadow);
                    #[cfg(feature = "diagnostics")]
                    add(C::GpuWrites, 1);
                    let (address, len) = (*address, *len);
                    let end = address + len;
                    let mut at = address / crate::gpu_owned::BLOCK * crate::gpu_owned::BLOCK;
                    while at < end {
                        let block_end = at + crate::gpu_owned::BLOCK;
                        let (from, to) = (address.max(at), end.min(block_end));
                        if block_end <= end
                            && !crate::gpu_owned::is_demoted(at / crate::gpu_owned::BLOCK)
                            && shadow.block_ready_for_gpu_owned(at, address, end)
                        {
                            batch.gpu_owned.push((std::sync::Arc::clone(shadow), at));
                        } else if from < to && batch.note_gpu_write(shadow, from, to - from) {
                            shadow.writing(from, to - from);
                        }
                        at = block_end;
                    }
                    continue;
                }
                Step::Texture(staging) => {
                    if batch.texture_due_staging(staging) {
                        batch.due.push(staging.clone());
                        if !wide_textures() {
                            batch.refresh_textures();
                        }
                    }
                    continue;
                }
                Step::Plane((_, len), fill) => {
                    let started = std::time::Instant::now();
                    fill();
                    PREPARING[2].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
                    PREPARING[3].fetch_add(*len as u64, Ordering::Relaxed);
                    continue;
                }
            };
            us += started.elapsed();
            bytes += copied as u64;
        }
        PREPARING[0].fetch_add(us.as_micros() as u64, Ordering::Relaxed);
        PREPARING[1].fetch_add(bytes, Ordering::Relaxed);
        crate::cores::log::note(crate::cores::log::COPIES, us.as_micros() as u64);
        SPLIT[7].fetch_add(us.as_nanos() as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            add(C::Copies, copies);
            add(C::CopyBytes, bytes);
            add(C::Refreshes, refreshes);
            add(C::RefreshBytes, refreshed);
        }
    }
}

pub(crate) fn refresh_spans(list: &HostList, out: &mut Vec<(usize, usize)>) -> bool {
    let Ok(deferred) = list.deferred.try_lock() else {
        return false;
    };
    let mut spans: ByCopy<(usize, usize)> = ByCopy::default();
    for step in &deferred.copies {
        let Step::Refresh(shadow, address, len) = step else {
            continue;
        };
        if !shadow.asked_ahead() {
            continue;
        }
        let (from, to) = (*address, *address + *len);
        let span = spans.entry(std::sync::Arc::as_ptr(shadow) as usize).or_insert((from, to));
        *span = (span.0.min(from), span.1.max(to));
    }
    out.extend(spans.into_values());
    true
}

pub(crate) fn add_sift_on() -> bool {
    add_sift()
}

fn add_sift() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LEILA_REFRESH_ADD_SIFT").is_some_and(|v| v == "1")
            && crate::watch::light()
            && !crate::shadow::new_batch();
        if on {
            tracing::info!("refreshes known to copy nothing left out as they are put among the pending (LEILA_REFRESH_ADD_SIFT=1)");
        }
        on
    })
}

fn next_epoch() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(crate) type ByCopy<T> = std::collections::HashMap<usize, T, std::hash::BuildHasherDefault<AddressHash>>;

#[derive(Default)]
pub(crate) struct AddressHash(u64);

type AddressSet = std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>;

impl std::hash::Hasher for AddressHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_usize(usize::from(b));
        }
    }
    fn write_usize(&mut self, n: usize) {
        let h = (self.0.rotate_left(5) ^ n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = h ^ (h >> 32);
    }
    fn write_u64(&mut self, n: u64) {
        self.write_usize(n as usize);
    }
    fn write_u32(&mut self, n: u32) {
        self.write_usize(n as usize);
    }
}

static AMONG: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

static SPLIT: [std::sync::atomic::AtomicU64; 16] = [const { std::sync::atomic::AtomicU64::new(0) }; 16];

static SEND_SPLIT: [std::sync::atomic::AtomicU64; 16] = [const { std::sync::atomic::AtomicU64::new(0) }; 16];

static FLUSHES: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

static FRONT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

static AFTER_SEND: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn heap_sync_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_HEAP_SYNC_FIRST"))
}

static HEAP_SYNC_FIRST: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

static ASKED_FIRST: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

pub(crate) fn submission_timing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SUBMISSION_TIMING").is_some_and(|v| v == "1"))
}

struct SubmissionTiming {
    start: Instant,
    phase_start: Instant,
    phase: &'static str,
    lists: usize,
    parts: usize,
    phases: Vec<(&'static str, u64)>,
}

impl SubmissionTiming {
    fn new(start: Instant, lists: usize, parts: usize) -> Self {
        Self { start, phase_start: start, phase: "submit: the submission lock", lists, parts, phases: Vec::new() }
    }

    fn next(&mut self, phase: &'static str) {
        let now = Instant::now();
        let us = now.duration_since(self.phase_start).as_micros() as u64;
        if us >= 1_000 {
            self.phases.push((self.phase, us));
        }
        self.phase = phase;
        self.phase_start = now;
    }
}

impl Drop for SubmissionTiming {
    fn drop(&mut self) {
        let total_us = self.start.elapsed().as_micros() as u64;
        if total_us >= 10_000 {
            self.next("");
            tracing::info!(lists = self.lists, parts = self.parts, total_us, phases_us = ?self.phases, "slow host submission");
        }
    }
}

struct Split(std::cell::Cell<std::time::Instant>, &'static [std::sync::atomic::AtomicU64; 16]);

impl Split {
    fn begin() -> Split {
        Split(std::cell::Cell::new(std::time::Instant::now()), &SPLIT)
    }

    fn begin_sending() -> Split {
        Split(std::cell::Cell::new(std::time::Instant::now()), &SEND_SPLIT)
    }

    fn so_far(&self) -> u64 {
        self.0.get().elapsed().as_nanos() as u64
    }

    fn part(&self, i: usize) {
        let now = std::time::Instant::now();
        self.1[i].fetch_add((now - self.0.replace(now)).as_nanos() as u64, Ordering::Relaxed);
    }
}

fn submit_split_line(frames: f64) {
    crate::askline::line(frames);
    crate::memcalls::line(frames);
    let ms: [f64; 16] = std::array::from_fn(|i| take(&SPLIT[i], &SPLIT_TAKEN[i]) as f64 / 1e6 / frames);
    #[cfg(feature = "diagnostics")]
    crate::backing::line(frames);
    let f: [f64; 4] = std::array::from_fn(|i| FLUSHES[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let after = take(&AFTER_SEND, &AFTER_SEND_TAKEN) as f64 / 1e6 / frames;
    let all: f64 = [0, 1, 2, 3, 4, 5, 11, 12, 13, 14, 15].iter().map(|&i| ms[i]).sum();
    if all + after <= 0.0 {
        return;
    }
    tracing::info!(
        "preparing per frame, the submitting thread: {all:.1} ms in its submissions: {:.1} asking the write watch ({:.1} of them \
         finding what to ask), {:.1} putting the title's bytes under flights' writes, {:.1} in the lists' steps (refreshes {:.1} \
         in {:.0} flushes of {:.0}, {:.0} of them known to copy nothing, {:.0} on several threads, {:.1} one at a time in {:.0} \
         before shader writes; copies and fills {:.1}, the refreshes before copies among them), {:.1} snapshots, {:.1} for copies \
         in the card's memory, {:.1} sending the lists (LEILA_LIGHT_REFRESH is {}); ahead of these {:.1} waiting for the \
         submission lock, {:.1} planning steps done on the card, {:.1} waiting for flights, {:.1} the heaps' records and what is \
         swept; at the end {:.1} waiting for the heaps' records; after the sending {after:.1} (the flight noted, landed lists \
         reset and given back)",
        ms[0],
        ms[8],
        ms[1],
        ms[2],
        ms[6],
        f[0],
        f[1],
        f[2],
        f[3],
        ms[9],
        ms[10] * 1e6,
        ms[7],
        ms[3],
        ms[4],
        ms[5],
        if crate::watch::light() { "on" } else { "off" },
        ms[11],
        ms[12],
        ms[13],
        ms[14],
        ms[15],
    );
    let [begun, made_again, more] = [0, 1, 2].map(|i| ASKED_FIRST[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if begun > 0.0 {
        tracing::info!(
            "the submissions' asking begun beside their first steps, per frame (LEILA_ASK_FIRST=1): {begun:.1}, {made_again:.1} \
             made again after flights were waited for, {more:.1} asked for more where it was made before"
        );
    }
    let sent: Vec<f64> = SEND_SPLIT.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames).collect();
    if sent.iter().any(|&ms| ms > 0.0) {
        tracing::info!(
            "the sending thread's part of the preparing per frame (LEILA_SUBMIT_SPLIT): {:.1} ms recording what goes up to copies in \
             the card's memory, {:.1} ms until the heaps' records were made (and the slots after them), {:.1} ms putting the lists on \
             the queue",
            sent[4],
            sent[15],
            sent[5],
        );
    }
    let [first, again] = [0, 1].map(|i| HEAP_SYNC_FIRST[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if first + again > 0.0 {
        tracing::info!(
            "the heaps' records begun as a submission took the lock, per frame (LEILA_HEAP_SYNC_FIRST=1): {first:.1}, and \
             {again:.1} begun again after a wait for flights"
        );
    }
    scoped_line(frames);
    watch_pipe::log_line(frames);
}

#[cfg(feature = "diagnostics")]
fn split_line(frames: f64) {
    let e: Vec<f64> = crate::watch::early_asks().iter().map(|&n| n as f64 / frames).collect();
    let a: Vec<f64> = crate::watch::asks().iter().map(|&n| n as f64 / frames).collect();
    let h: Vec<f64> = crate::draw::HEAP_SPLIT.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames).collect();
    let s: Vec<f64> = crate::shadow::send_stats().iter().map(|&n| n as f64 / frames).collect();
    if e[0] > 0.0 {
        tracing::info!(
            "asked early by a thread of its own per frame: {:.0} pieces of 2 MiB, {:.1} ms (LEILA_ASK_EARLY)",
            e[0],
            e[1] / 1e3
        );
    }
    let r: Vec<f64> = FRONT.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "refreshes in front of submissions per frame: {:.2} ms sifting, {:.2} asking the write watch ahead over {:.0} ranges, {:.2}          copying on the threads (LEILA_FRONT_SIFT is {})",
        r[0] / 1e6,
        r[1] / 1e6,
        r[3],
        r[2] / 1e6,
        if front_sift() { "on" } else { "off" },
    );
    tracing::info!(
        "asking about title memory per frame, all threads: {:.0} kernel askings over {:.0} MB ({:.1} ms, {:.0} pages of 4 KiB found \
         written, {:.0} askings refused); {:.0} questions about holes; view ranges: {:.0} answered by their \
         bits, {:.0} by the guards whole, {:.0} block by block; {:.0} blocks made read-only, {:.0} opened by ourselves; {:.1} ms \
         waiting for the guards, {:.1} ms changing protections; pages taken for the card: {:.1} MB compared, {:.1} MB of them \
         as they were, {:.1} MB to go up in {:.0} runs (LEILA_SEND_CHANGED)",
        a[0],
        a[1] / 1024.0,
        a[11] / 1e6,
        a[12],
        a[10],
        a[9],
        a[2],
        a[3],
        a[4],
        a[5],
        a[6],
        a[7] / 1e6,
        a[8] / 1e6,
        s[0] / 1048576.0,
        s[1] / 1048576.0,
        s[2] / 1048576.0,
        s[3],
    );
    tracing::info!(
        "the pass over the heap's views per frame: {:.1} ms looking at slots, {:.1} their copies' spans and refreshes, {:.1} textures; the \
         first two beside the recording (LEILA_HEAP_PASS_ASIDE), {:.1} ms waited for at the lists' close (or submission)",
        h[0],
        h[1],
        h[2],
        aside::WAITED.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames,
    );
    let r: Vec<f64> = AMONG.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "refreshes among the steps per frame, flushes of many: {:.2} ms sifting, {:.2} asking the write watch ahead over {:.0}          ranges, {:.2} copying on the threads (LEILA_FLUSH_SIFT is {})",
        r[0] / 1e6,
        r[1] / 1e6,
        r[3],
        r[2] / 1e6,
        if flush_sift() { "on" } else { "off" },
    );
}

fn coming_at_submit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_COMING_AT_SUBMIT").is_some_and(|v| v == "1"))
}

fn wide_refresh() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        wide_refresh_enabled(
            std::env::var("LEILA_WIDE_REFRESH").ok().as_deref(),
            std::thread::available_parallelism().ok().map(|n| n.get()),
        )
    })
}

fn wide_refresh_enabled(setting: Option<&str>, logical_cpus: Option<usize>) -> bool {
    match setting {
        Some("1") => true,
        Some("0") => false,
        _ => logical_cpus.is_some_and(|n| n >= 4),
    }
}

#[cfg(test)]
mod wide_refresh_tests {
    use super::wide_refresh_enabled;

    #[test]
    fn parallel_refresh_is_default_on_multicore_and_can_be_overridden() {
        assert!(wide_refresh_enabled(None, Some(4)));
        assert!(wide_refresh_enabled(None, Some(16)));
        assert!(!wide_refresh_enabled(None, Some(2)));
        assert!(!wide_refresh_enabled(None, None));
        assert!(wide_refresh_enabled(Some("1"), Some(1)));
        assert!(!wide_refresh_enabled(Some("0"), Some(16)));
        assert!(wide_refresh_enabled(Some("auto"), Some(4)));
    }
}

#[derive(Default)]
struct Batch {
    refreshes: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    index: ByCopy<usize>,
    textures: ByCopy<(usize, usize)>,
    due: Vec<std::sync::Arc<crate::texture::Staging>>,
    later: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    later_due: Vec<std::sync::Arc<crate::texture::Staging>>,
    placed: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, Vec<u8>)>,
    fills: Vec<(usize, usize, usize)>,
    copy: Option<(usize, usize, usize)>,
    forwards: Vec<place::Forward>,
    kept: Vec<((usize, usize), Vec<u8>)>,
    ahead: ByCopy<(usize, usize)>,
    ahead_snap: Vec<(usize, usize)>,
    ahead_gen: u64,
    front: bool,
    spans: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    spans_at: ByCopy<usize>,
    ranges: Vec<(usize, usize)>,
    touches: Vec<Touch>,
    front_at: ByCopy<usize>,
    front_spans: Vec<(usize, usize, usize)>,
    front_dirty: Vec<(usize, usize, usize)>,
    front_given: Vec<u32>,
    gpu_writes_seen: std::collections::HashSet<(usize, usize, usize), std::hash::BuildHasherDefault<AddressHash>>,
    gpu_owned: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize)>,
    declared: Vec<Declared>,
    declared_at: ByCopy<usize>,
    last_ahead: (usize, usize, usize),
    last_index: (usize, usize),
}

thread_local! {
    static SPARE_BATCH: std::cell::Cell<Option<Batch>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
mod batch_copy_tests {
    use super::*;

    #[test]
    fn adjacent_cpu_copies_stay_pending_across_lists() {
        let mut batch = Batch::default();
        assert!(!batch.join_copy((100, 200, 16)));
        batch.copy = Some((100, 200, 16));
        assert!(batch.join_copy((116, 216, 32)));
        assert_eq!(batch.copy, Some((100, 200, 48)));
    }

    #[test]
    fn a_gap_keeps_the_previous_copy_pending() {
        let mut batch = Batch { copy: Some((100, 200, 16)), ..Default::default() };
        assert!(!batch.join_copy((120, 220, 16)));
        assert_eq!(batch.copy, Some((100, 200, 16)));
    }
}

fn ahead_of_writes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_REFRESH_AHEAD").is_none_or(|v| v != "0") && wide_refresh() && crate::watch::light())
}

fn refresh_front() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    ahead_of_writes() && (joins_asked().0 > 1 || *ON.get_or_init(|| crate::switch::on("LEILA_REFRESH_FRONT")))
}

fn front_sift() -> bool {
    crate::toggled!("LEILA_FRONT_SIFT")
}

fn sift_indexed(
    dirty: &mut Vec<(usize, usize, usize)>,
    spans: &[(std::sync::Arc<crate::shadow::Shadow>, usize, usize)],
    ahead: &[(usize, usize)],
) {
    use std::sync::atomic::AtomicBool;
    const SIFT_CHUNK: usize = 64;
    let keep: Vec<AtomicBool> = (0..dirty.len()).map(|_| AtomicBool::new(false)).collect();
    crate::shadow::wide_each_scoped(dirty.len(), SIFT_CHUNK, &|lo, hi| {
        for i in lo..hi {
            let (idx, from, to) = dirty[i];
            if !spans[idx].0.nothing_new_with(ahead, from, to - from) {
                keep[i].store(true, Ordering::Relaxed);
            }
        }
    });
    let all = dirty.len();
    let mut idx = 0usize;
    dirty.retain(|_| {
        let keep_one = keep[idx].load(Ordering::Relaxed);
        idx += 1;
        keep_one
    });
    let skipped = (all - dirty.len()) as u64;
    if skipped != 0 {
        FLUSHES[2].fetch_add(skipped, Ordering::Relaxed);
    }
}

fn sift_spans(
    mut spans: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    ahead: &[(usize, usize)],
) -> Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
    use std::sync::atomic::AtomicBool;
    const SIFT_CHUNK: usize = 64;
    let keep: Vec<AtomicBool> = (0..spans.len()).map(|_| AtomicBool::new(false)).collect();
    crate::shadow::wide_each_scoped(spans.len(), SIFT_CHUNK, &|lo, hi| {
        for i in lo..hi {
            let (shadow, from, to) = &spans[i];
            if !shadow.nothing_new_with(ahead, *from, *to - *from) {
                keep[i].store(true, Ordering::Relaxed);
            }
        }
    });
    let all = spans.len();
    let mut idx = 0usize;
    spans.retain(|_| {
        let dirty = keep[idx].load(Ordering::Relaxed);
        idx += 1;
        dirty
    });
    let skipped = (all - spans.len()) as u64;
    if skipped != 0 {
        FLUSHES[2].fetch_add(skipped, Ordering::Relaxed);
    }
    spans
}

fn largest_first<T>(jobs: &mut [T], bytes: impl Fn(&T) -> usize) {
    let Some((first, rest)) = jobs.split_first() else { return };
    let (mut best, mut size) = (0, bytes(first));
    for (i, job) in rest.iter().enumerate() {
        let n = bytes(job);
        if n > size {
            best = i + 1;
            size = n;
        }
    }
    jobs[..=best].rotate_right(1);
}

#[test]
fn promote_one_refresh_preserves_ties_and_all_other_jobs() {
    for n in 0..65 {
        let mut jobs: Vec<_> = (0..n).map(|i| (i, (i * 13) % 7)).collect();
        let mut expected = jobs.clone();
        if let Some(max) = expected.iter().map(|x| x.1).max() {
            let at = expected.iter().position(|x| x.1 == max).unwrap();
            let first = expected.remove(at);
            expected.insert(0, first);
        }
        largest_first(&mut jobs, |x| x.1);
        assert_eq!(jobs, expected);
    }
}

#[cfg(test)]
fn front_spans(steps: impl Iterator<Item = Touch>) -> Vec<(usize, usize, usize)> {
    let mut at: ByCopy<usize> = ByCopy::default();
    let mut spans: Vec<(usize, usize, usize)> = Vec::new();
    let mut given: Vec<u32> = Vec::new();
    front_spans_into(steps, &mut at, &mut spans, &mut given);
    spans
}

fn front_spans_into(
    steps: impl Iterator<Item = Touch>,
    at: &mut ByCopy<usize>,
    spans: &mut Vec<(usize, usize, usize)>,
    given: &mut Vec<u32>,
) {
    at.clear();
    spans.clear();
    given.clear();
    let (mut part, mut last) = (1, usize::MAX);
    for step in steps {
        match step {
            Touch::Refresh(copy, from, to) => {
                let i = if spans.get(last).is_some_and(|s| s.0 == copy) {
                    last
                } else {
                    *at.entry(copy).or_insert_with(|| {
                        spans.push((copy, usize::MAX, 0));
                        given.push(0);
                        spans.len() - 1
                    })
                };
                last = i;
                if given[i] != part {
                    let span = &mut spans[i];
                    (span.1, span.2) = (span.1.min(from), span.2.max(to));
                }
            }
            Touch::Write(copy) => {
                let i = *at.entry(copy).or_insert_with(|| {
                    spans.push((copy, usize::MAX, 0));
                    given.push(0);
                    spans.len() - 1
                });
                given[i] = part;
            }
            Touch::Part => part += 1,
            Touch::Title | Touch::Nothing => {}
        }
    }
    spans.retain(|s| s.1 < s.2);
}

enum Touch {
    Refresh(usize, usize, usize),
    Write(usize),
    #[cfg_attr(not(test), allow(dead_code))]
    Title,
    Nothing,
    Part,
}

fn written_spans(steps: impl Iterator<Item = Touch>) -> Vec<(usize, usize, usize)> {
    let mut spans: ByCopy<(usize, usize, bool)> = ByCopy::default();
    for step in steps {
        match step {
            Touch::Refresh(copy, from, to) => {
                let span = spans.entry(copy).or_insert((from, to, false));
                if !span.2 {
                    (span.0, span.1) = (span.0.min(from), span.1.max(to));
                }
            }
            Touch::Write(copy) => {
                if let Some(span) = spans.get_mut(&copy) {
                    span.2 = true;
                }
            }
            Touch::Title => break,
            Touch::Nothing | Touch::Part => {}
        }
    }
    spans.into_iter().filter(|(_, s)| s.2).map(|(copy, (from, to, _))| (copy, from, to)).collect()
}

#[cfg(test)]
mod written_spans_tests {
    use super::{Touch, front_spans, split, written_spans};

    #[test]
    fn everything_is_refreshed_in_front_but_what_a_part_gave_its_shaders() {
        use Touch::{Nothing, Part, Refresh, Title, Write};
        let found = front_spans(
            [
                Refresh(1, 10, 20),
                Refresh(1, 12, 25),
                Refresh(2, 0, 5),
                Nothing,
                Write(1),
                Refresh(1, 0, 100),
                Write(3),
                Refresh(3, 1, 2),
                Title,
                Refresh(4, 7, 9),
                Part,
                Refresh(1, 30, 40),
                Write(4),
                Refresh(4, 0, 9),
            ]
            .into_iter(),
        );
        assert_eq!(found, [(1, 10, 40), (2, 0, 5), (4, 7, 9)]);
    }

    #[test]
    fn a_submission_is_cut_between_its_lists() {
        let Ok([first, second]) = split(vec!['a', 'b', 'c', 'd', 'e'], vec![1, 3, 0], 1) else {
            panic!("no list is named twice");
        };
        let run = |(lists, order): &(Vec<char>, Vec<usize>)| order.iter().map(|&i| lists[i]).collect::<String>();
        assert_eq!((run(&first), run(&second)), ("b".into(), "da".into()));
        assert_eq!(first.0.len() + second.0.len(), 5);
        assert!(split(vec!['a', 'b'], vec![0, 1, 0], 2).is_err());
        assert!(split(vec!['a', 'b'], vec![0, 1], 0).is_err());
    }

    #[test]
    fn what_is_written_is_refreshed_ahead_up_to_its_write_and_to_title_writes() {
        use Touch::{Nothing, Refresh, Title, Write};
        let mut found = written_spans(
            [
                Refresh(1, 10, 20),
                Refresh(2, 0, 5),
                Nothing,
                Refresh(1, 30, 40),
                Write(1),
                Refresh(1, 0, 100),
                Write(3),
                Refresh(3, 1, 2),
                Refresh(4, 7, 9),
                Write(4),
                Title,
                Write(2),
            ]
            .into_iter(),
        );
        found.sort_unstable();
        assert_eq!(found, [(1, 10, 40), (4, 7, 9)]);
    }
}

fn wide_fills() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WIDE_FILLS").is_none_or(|v| v != "0") && wide_refresh())
}

fn wide_textures() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WIDE_TEXTURES").is_none_or(|v| v != "0") && wide_refresh())
}

impl Batch {
    fn reused() -> Batch {
        SPARE_BATCH.take().unwrap_or_default()
    }

    fn give_back(mut self) {
        self.flush_copy();
        self.refreshes.clear();
        self.index.clear();
        self.textures.clear();
        self.due.clear();
        self.later.clear();
        self.later_due.clear();
        self.placed.clear();
        self.forwards.clear();
        self.kept.clear();
        self.fills.clear();
        self.forwards.clear();
        self.kept.clear();
        self.ahead.clear();
        self.front = false;
        self.spans.clear();
        self.spans_at.clear();
        self.ranges.clear();
        self.touches.clear();
        self.front_at.clear();
        self.front_spans.clear();
        self.front_dirty.clear();
        self.front_given.clear();
        self.gpu_writes_seen.clear();
        self.gpu_owned.clear();
        self.declared.clear();
        self.declared_at.clear();
        self.last_ahead = (0, 0, 0);
        self.last_index = (0, 0);
        SPARE_BATCH.set(Some(self));
    }

    fn note_gpu_write(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize) -> bool {
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        if !self.gpu_writes_seen.insert((key, address, len)) {
            return false;
        }
        let i = *self.declared_at.entry(key).or_insert_with(|| {
            self.declared.push((shadow.clone(), Vec::new()));
            self.declared.len() - 1
        });
        self.declared[i].1.push((address, address + len));
        true
    }

    fn take_declared(&mut self) -> Vec<Declared> {
        self.declared_at.clear();
        self.gpu_writes_seen.clear();
        std::mem::take(&mut self.declared)
    }

    fn copy_spans(&mut self, runs: &[&HostList]) {
        self.spans.clear();
        self.spans_at.clear();
        let mut last = (0, 0);
        for list in runs {
            for step in &list.deferred().copies {
                let Step::Refresh(shadow, address, len) = step else {
                    continue;
                };
                let (from, to) = (*address, *address + *len);
                let key = std::sync::Arc::as_ptr(shadow) as usize;
                let at = if last.0 == key && key != 0 {
                    last.1
                } else {
                    match self.spans_at.entry(key) {
                        std::collections::hash_map::Entry::Occupied(at) => *at.get(),
                        std::collections::hash_map::Entry::Vacant(place) => {
                            place.insert(self.spans.len());
                            self.spans.push((shadow.clone(), from, to));
                            self.spans.len() - 1
                        }
                    }
                };
                last = (key, at);
                let span = &mut self.spans[at];
                (span.1, span.2) = (span.1.min(from), span.2.max(to));
            }
        }
    }

    fn stale_under_flights(&self) -> Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
        stale_of(self.spans.iter().filter(|s| s.0.writes_pending()).cloned().collect())
    }

    fn add(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize) {
        let end = address + len;
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        if self.last_ahead.0 == key && key != 0 {
            if self.last_ahead.1 <= address && end <= self.last_ahead.2 {
                return;
            }
        } else if let Some(&(from, to)) = self.ahead.get(&key) {
            self.last_ahead = (key, from, to);
            if from <= address && end <= to {
                return;
            }
        }
        if self.last_index.0 == key && key != 0 {
            let r = &mut self.refreshes[self.last_index.1];
            (r.1, r.2) = (r.1.min(address), r.2.max(end));
            return;
        }
        if add_sift() && !self.index.contains_key(&key) && crate::watch::is_kept() {
            let started = std::time::Instant::now();
            self.ensure_ahead_snap();
            let clean = shadow.nothing_new_with(&self.ahead_snap, address, len);
            use crate::askline::{ADD_CHECKED, ADD_NS, ADD_SKIPPED, STATS};
            STATS[ADD_CHECKED].fetch_add(1, Ordering::Relaxed);
            STATS[ADD_NS].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
            if clean {
                STATS[ADD_SKIPPED].fetch_add(1, Ordering::Relaxed);
                FLUSHES[1].fetch_add(1, Ordering::Relaxed);
                FLUSHES[2].fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        match self.index.get(&key) {
            Some(&at) => {
                self.last_index = (key, at);
                let r = &mut self.refreshes[at];
                (r.1, r.2) = (r.1.min(address), r.2.max(end));
            }
            None => {
                let at = self.refreshes.len();
                self.index.insert(key, at);
                self.refreshes.push((shadow.clone(), address, end));
                self.last_index = (key, at);
            }
        }
    }

    #[inline]
    fn ensure_ahead_snap(&mut self) {
        crate::watch::ahead_snapshot_cached(&mut self.ahead_snap, &mut self.ahead_gen);
    }

    fn flush_one(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>) {
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        if !self.front {
            self.ahead.remove(&key);
            if self.last_ahead.0 == key {
                self.last_ahead = (0, 0, 0);
            }
        }
        if self.refreshes.is_empty() {
            return;
        }
        let Some(at) = self.index.remove(&key) else {
            return;
        };
        self.last_index = (0, 0);
        let (shadow, from, to) = self.refreshes.swap_remove(at);
        if let Some(moved) = self.refreshes.get(at) {
            self.index.insert(std::sync::Arc::as_ptr(&moved.0) as usize, at);
        }
        let started = std::time::Instant::now();
        let skipped = if crate::watch::light() {
            self.ensure_ahead_snap();
            shadow.nothing_new_with(&self.ahead_snap, from, to - from)
        } else {
            false
        };
        if skipped {
            FLUSHES[2].fetch_add(1, Ordering::Relaxed);
        } else {
            Self::update(&shadow, from, to);
        }
        let ns = started.elapsed().as_nanos() as u64;
        SPLIT[6].fetch_add(ns, Ordering::Relaxed);
        SPLIT[9].fetch_add(ns, Ordering::Relaxed);
        SPLIT[10].fetch_add(1, Ordering::Relaxed);
    }

    fn update(shadow: &crate::shadow::Shadow, from: usize, to: usize) {
        let started = std::time::Instant::now();
        let _one = crate::timeline::span("a copy's refresh");
        let copied = shadow.update(from, to - from);
        let us = started.elapsed().as_micros() as u64;
        #[cfg(feature = "diagnostics")]
        crate::copystat::range(from, to - from, us, 0);
        PREPARING[0].fetch_add(us, Ordering::Relaxed);
        PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
        crate::cores::log::note(crate::cores::log::COPIES, us);
    }

    fn texture_due_range<T>(&mut self, staging: &std::sync::Arc<T>, start: usize, len: usize) -> bool {
        let key = std::sync::Arc::as_ptr(staging) as *const () as usize;
        self.textures.insert(key, (start, start.saturating_add(len))).is_none()
    }

    #[cfg(test)]
    fn texture_due<T>(&mut self, staging: &std::sync::Arc<T>) -> bool {
        self.texture_due_range(staging, 0, usize::MAX)
    }

    fn texture_due_staging(&mut self, staging: &std::sync::Arc<crate::texture::Staging>) -> bool {
        let (start, len) = staging.memory();
        self.texture_due_range(staging, start, len)
    }

    fn title_written(&mut self) {
        self.flush();
        self.ahead.clear();
        self.last_ahead = (0, 0, 0);
        self.textures.clear();
        if watch_pipe::epoch_on() {
            watch_pipe::bump_settle_gen();
        }
    }

    fn invalidate_written(&mut self, dst: usize, len: usize, aliases: &[usize]) {
        if len == 0 {
            return;
        }
        let end = dst.saturating_add(len);
        let overlaps = |from: usize, to: usize| written_over(from, to, dst, end, aliases);
        if !self.ahead.is_empty() {
            self.ahead.retain(|_, &mut (from, to)| !overlaps(from, to));
            self.last_ahead = (0, 0, 0);
        }
        if !self.textures.is_empty() {
            self.textures.retain(|_, &mut (from, to)| !overlaps(from, to));
        }
    }

    fn refresh_front(&mut self, runs: &[&HostList], parts: &[usize]) {
        if self.spans.is_empty() {
            self.copy_spans(runs);
        }
        let mut due = Vec::new();
        self.touches.clear();
        for (n, list) in runs.iter().enumerate() {
            if parts.contains(&n) {
                self.touches.push(Touch::Part);
            }
            for step in &list.deferred().copies {
                match step {
                    Step::Refresh(shadow, at, len) => {
                        self.touches.push(Touch::Refresh(std::sync::Arc::as_ptr(shadow) as usize, *at, *at + *len));
                    }
                    Step::GpuWrite(shadow, ..) => self.touches.push(Touch::Write(std::sync::Arc::as_ptr(shadow) as usize)),
                    Step::Texture(staging) if wide_textures() => {
                        if self.texture_due_staging(staging) {
                            due.push(staging.clone());
                        }
                    }
                    _ => {}
                }
            }
        }
        front_spans_into(
            self.touches.drain(..),
            &mut self.front_at,
            &mut self.front_spans,
            &mut self.front_given,
        );
        self.refresh_front_spans(&mut due, |staging| staging.memory().1, &|staging| staging.refresh());
    }

    fn refresh_front_spans<T: Sync>(
        &mut self,
        due: &mut [T],
        due_bytes: impl Fn(&T) -> usize,
        refresh_due: &(dyn Fn(&T) + Sync),
    ) {
        self.front_dirty.clear();
        self.front = true;
        self.last_ahead = (0, 0, 0);
        let _flush = crate::timeline::span("refreshes of copies");
        let started = std::time::Instant::now();
        let before = [0, 2].map(|i| PREPARING[i].load(Ordering::Relaxed));
        let batch = crate::shadow::new_batch();
        let kept = crate::watch::is_kept();
        let mut lap = std::time::Instant::now();
        const FEW: usize = 256;
        let parallel_sift = front_sift() && !batch && self.front_spans.len() > FEW;
        if !batch && !self.front_spans.is_empty() {
            self.ensure_ahead_snap();
        }
        let mut all = 0usize;
        if !batch && !parallel_sift {
            let ahead_snap = &self.ahead_snap;
            for (key, from, to) in self.front_spans.drain(..) {
                let Some(&span_idx) = self.spans_at.get(&key) else {
                    continue;
                };
                let Some((shadow, _, _)) = self.spans.get(span_idx) else {
                    continue;
                };
                all += 1;
                self.ahead.insert(key, (from, to));
                if !shadow.nothing_new_with(ahead_snap, from, to - from) {
                    self.front_dirty.push((span_idx, from, to));
                }
            }
            let skipped = (all - self.front_dirty.len()) as u64;
            if skipped != 0 {
                FLUSHES[2].fetch_add(skipped, Ordering::Relaxed);
            }
        } else {
            for (key, from, to) in self.front_spans.drain(..) {
                let Some(&span_idx) = self.spans_at.get(&key) else {
                    continue;
                };
                if span_idx >= self.spans.len() {
                    continue;
                }
                all += 1;
                self.ahead.insert(key, (from, to));
                self.front_dirty.push((span_idx, from, to));
            }
            if parallel_sift {
                sift_indexed(&mut self.front_dirty, &self.spans, &self.ahead_snap);
            } else {
                let mut same = crate::shadow::nothing_new_all(
                    self.front_dirty.iter().map(|&(idx, from, to)| (&*self.spans[idx].0, from, to)),
                )
                .into_iter();
                self.front_dirty.retain(|_| !same.next().unwrap_or(false));
                let skipped = (all - self.front_dirty.len()) as u64;
                if skipped != 0 {
                    FLUSHES[2].fetch_add(skipped, Ordering::Relaxed);
                }
            }
        }
        FLUSHES[0].fetch_add(1, Ordering::Relaxed);
        FLUSHES[1].fetch_add(all as u64, Ordering::Relaxed);
        if self.front_dirty.is_empty() && due.is_empty() {
            SPLIT[6].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
            return;
        }
        FRONT[0].fetch_add(lap.elapsed().as_nanos() as u64, Ordering::Relaxed);
        lap = std::time::Instant::now();
        let ahead = !kept && self.front_dirty.len() > 1;
        if ahead {
            let ranges: Vec<(usize, usize)> = self
                .front_dirty
                .iter()
                .filter(|&&(idx, _, _)| self.spans[idx].0.asked_ahead())
                .map(|&(_, from, to)| (from, to))
                .collect();
            FRONT[3].fetch_add(ranges.len() as u64, Ordering::Relaxed);
            if !ranges.is_empty() {
                crate::watch::ask_ahead(&ranges);
            }
        }
        FRONT[1].fetch_add(lap.elapsed().as_nanos() as u64, Ordering::Relaxed);
        lap = std::time::Instant::now();
        if due.len() > 1 && !self.front_dirty.is_empty() && crate::asked_for!("LEILA_LARGE_TEXTURE_FIRST") {
            largest_first(due, due_bytes);
        }
        if self.front_dirty.len() > 1 {
            largest_first(&mut self.front_dirty, |&(_, from, to)| to - from);
        }
        FLUSHES[3].fetch_add(self.front_dirty.len() as u64, Ordering::Relaxed);
        let chunk = crate::shadow::wide_chunk();
        let dirty = &self.front_dirty;
        let spans = &self.spans;
        let span_chunks = dirty.len().div_ceil(chunk);
        crate::shadow::wide_each_scoped(due.len() + span_chunks, 1, &|lo, hi| {
            for job in lo..hi {
                let Some(ci) = job.checked_sub(due.len()) else {
                    refresh_due(&due[job]);
                    continue;
                };
                let start = ci * chunk;
                let end = (start + chunk).min(dirty.len());
                for &(idx, from, to) in &dirty[start..end] {
                    Self::update(&spans[idx].0, from, to);
                }
            }
        });
        FRONT[2].fetch_add(lap.elapsed().as_nanos() as u64, Ordering::Relaxed);
        if ahead {
            crate::watch::ask_ahead_done();
        }
        let took = started.elapsed().as_micros() as u64;
        let summed = [0, 2].map(|i| PREPARING[i].load(Ordering::Relaxed)).iter().zip(before).map(|(now, was)| now.saturating_sub(was)).collect::<Vec<_>>();
        PREPARING[2].fetch_sub(summed[1], Ordering::Relaxed);
        PREPARING[0].fetch_sub(summed[0], Ordering::Relaxed);
        PREPARING[0].fetch_add(took, Ordering::Relaxed);
        SPLIT[6].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }

    fn refresh_ahead(&mut self, runs: &[&HostList], taken: impl Fn(&HostList, usize) -> bool) {
        let mut copies: ByCopy<std::sync::Arc<crate::shadow::Shadow>> = ByCopy::default();
        let mut touches = Vec::new();
        'steps: for list in runs {
            for (i, step) in list.deferred().copies.iter().enumerate() {
                touches.push(match step {
                    Step::Refresh(shadow, at, len) => {
                        let key = std::sync::Arc::as_ptr(shadow) as usize;
                        copies.entry(key).or_insert_with(|| shadow.clone());
                        Touch::Refresh(key, *at, *at + *len)
                    }
                    Step::GpuWrite(shadow, ..) => Touch::Write(std::sync::Arc::as_ptr(shadow) as usize),
                    Step::Copy(..) if taken(list, i) => Touch::Nothing,
                    Step::Copy(..) | Step::Run(_) | Step::Placed(_) => break 'steps,
                    _ => Touch::Nothing,
                });
            }
        }
        let mut due: Vec<_> = written_spans(touches.into_iter())
            .into_iter()
            .filter_map(|(key, from, to)| Some((copies.get(&key)?.clone(), from, to)))
            .collect();
        self.last_ahead = (0, 0, 0);
        for (shadow, from, to) in &due {
            self.ahead.insert(std::sync::Arc::as_ptr(shadow) as usize, (*from, *to));
        }
        let started = std::time::Instant::now();
        if !due.is_empty() {
            self.ensure_ahead_snap();
            let ahead_snap = &self.ahead_snap;
            due.retain(|(shadow, from, to)| !shadow.nothing_new_with(ahead_snap, *from, *to - *from));
        }
        if due.is_empty() {
            let ns = started.elapsed().as_nanos() as u64;
            SPLIT[6].fetch_add(ns, Ordering::Relaxed);
            SPLIT[9].fetch_add(ns, Ordering::Relaxed);
            return;
        }
        if due.len() > 1 {
            largest_first(&mut due, |&(_, from, to)| to - from);
        }
        let before = PREPARING[0].load(Ordering::Relaxed);
        crate::shadow::wide_each_scoped(due.len(), crate::shadow::wide_chunk(), &|lo, hi| {
            for (shadow, from, to) in &due[lo..hi] {
                Self::update(shadow, *from, *to);
            }
        });
        let summed = PREPARING[0].load(Ordering::Relaxed).saturating_sub(before);
        PREPARING[0].fetch_sub(summed.saturating_sub(started.elapsed().as_micros() as u64), Ordering::Relaxed);
        let ns = started.elapsed().as_nanos() as u64;
        SPLIT[6].fetch_add(ns, Ordering::Relaxed);
        SPLIT[9].fetch_add(ns, Ordering::Relaxed);
    }

    fn join_copy(&mut self, next: (usize, usize, usize)) -> bool {
        let Some(last) = self.copy.as_mut() else {
            return false;
        };
        if !continues(*last, next) {
            return false;
        }
        last.2 += next.2;
        true
    }

    fn flush_copy(&mut self) {
        let Some((dst, src, len)) = self.copy.take() else {
            return;
        };
        let started = std::time::Instant::now();
        if crate::heap_marks::on() && crate::descriptor::in_shader_heap(dst, len) {
            crate::heap_marks::prep_wrote();
        }
        crate::port::copied(dst, src, len);
        copy_mapped(dst as *mut u8, src as *const u8, len, true);
        if crate::heap_twin::contains(dst as u64, len as u64) {
            crate::heap_twin::wrote_through(dst, len);
        }
        crate::watch::wrote(dst, len);
        if send::own() {
            crate::shadow::send_copied(dst, len);
        }
        let took = started.elapsed();
        PREPARING[0].fetch_add(took.as_micros() as u64, Ordering::Relaxed);
        SPLIT[7].fetch_add(took.as_nanos() as u64, Ordering::Relaxed);
    }

    fn fill(&mut self) {
        self.flush_copy();
        const FEW: usize = 96;
        const PART: usize = 64;
        if self.fills.is_empty() {
            return;
        }
        let started = std::time::Instant::now();
        if self.fills.len() < FEW {
            for (dst, src, len) in self.fills.drain(..) {
                copy_mapped(dst as *mut u8, src as *const u8, len, false);
            }
        } else {
            crate::shadow::wide_each_scoped(self.fills.len(), PART, &|lo, hi| {
                for &(dst, src, len) in &self.fills[lo..hi] {
                    copy_mapped(dst as *mut u8, src as *const u8, len, false);
                }
            });
            self.fills.clear();
        }
        let took = started.elapsed();
        PREPARING[0].fetch_add(took.as_micros() as u64, Ordering::Relaxed);
        SPLIT[7].fetch_add(took.as_nanos() as u64, Ordering::Relaxed);
    }

    fn refresh_textures(&mut self) {
        if self.due.is_empty() {
            return;
        }
        if self.due.len() < 2 || !wide_textures() {
            self.due.drain(..).for_each(|staging| staging.refresh());
            return;
        }
        let _textures = crate::timeline::span("textures brought up to date");
        let started = std::time::Instant::now();
        let before = PREPARING[2].load(Ordering::Relaxed);
        crate::shadow::wide_each_scoped(self.due.len(), 1, &|lo, hi| {
            for staging in &self.due[lo..hi] {
                staging.refresh();
            }
        });
        self.due.clear();
        let summed = PREPARING[2].load(Ordering::Relaxed).saturating_sub(before);
        PREPARING[2].fetch_sub(summed.saturating_sub(started.elapsed().as_micros() as u64), Ordering::Relaxed);
    }

    fn flush(&mut self) {
        self.refresh_textures();
        self.flush_refreshes();
    }

    fn title_wrote(&mut self, dst: usize, len: usize) {
        self.title_wrote_as(scoped_writes(), dst, len);
    }

    fn title_wrote_as(&mut self, scoped: bool, dst: usize, len: usize) {
        if !scoped {
            self.title_written();
            return;
        }
        let aliases = crate::watch::elsewhere_blocks(dst, len);
        self.flush_touching(dst, len, &aliases);
        let (ahead, textures) = (self.ahead.len(), self.textures.len());
        self.invalidate_written(dst, len, &aliases);
        SCOPED[0].fetch_add(1, Ordering::Relaxed);
        SCOPED[3].fetch_add(self.ahead.len() as u64, Ordering::Relaxed);
        SCOPED[4].fetch_add((ahead - self.ahead.len()) as u64, Ordering::Relaxed);
        SCOPED[5].fetch_add(self.textures.len() as u64, Ordering::Relaxed);
        SCOPED[6].fetch_add((textures - self.textures.len()) as u64, Ordering::Relaxed);
    }

    fn flush_touching(&mut self, dst: usize, len: usize, aliases: &[usize]) {
        let end = dst.saturating_add(len);
        let mut later_due = std::mem::take(&mut self.later_due);
        if !self.due.is_empty() {
            later_due.extend(self.due.extract_if(.., |staging| {
                let (at, n) = staging.memory();
                !written_over(at, at.saturating_add(n), dst, end, aliases)
            }));
            SCOPED[7].fetch_add(later_due.len() as u64, Ordering::Relaxed);
            self.refresh_textures();
            self.due.append(&mut later_due);
        }
        self.later_due = later_due;
        if self.refreshes.is_empty() {
            return;
        }
        let mut later = std::mem::take(&mut self.later);
        later.extend(self.refreshes.extract_if(.., |(shadow, _, _)| {
            let (start, bytes) = shadow.span();
            let start = start as usize;
            !written_over(start, start.saturating_add(bytes as usize), dst, end, aliases)
        }));
        SCOPED[1].fetch_add(self.refreshes.len() as u64, Ordering::Relaxed);
        SCOPED[2].fetch_add(later.len() as u64, Ordering::Relaxed);
        self.flush_refreshes();
        self.refreshes.append(&mut later);
        self.later = later;
        for (at, (shadow, _, _)) in self.refreshes.iter().enumerate() {
            self.index.insert(std::sync::Arc::as_ptr(shadow) as usize, at);
        }
    }

    fn flush_refreshes(&mut self) {
        self.index.clear();
        self.last_index = (0, 0);
        if self.refreshes.is_empty() {
            return;
        }
        let (began, all) = (std::time::Instant::now(), self.refreshes.len());
        let _flush = crate::timeline::span("refreshes of copies");
        self.flush_all();
        SPLIT[6].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
        FLUSHES[0].fetch_add(1, Ordering::Relaxed);
        FLUSHES[1].fetch_add(all as u64, Ordering::Relaxed);
    }

    fn flush_all(&mut self) {
        const FEW: usize = 256;
        const MANY_CHUNK: usize = 64;
        let light = crate::watch::light();
        let batch = crate::shadow::new_batch();
        let kept = crate::watch::is_kept();
        if light && (self.refreshes.len() <= FEW || batch) {
            let started = std::time::Instant::now();
            let all = self.refreshes.len();
            if batch {
                let mut same = crate::shadow::nothing_new_all(self.refreshes.iter().map(|(shadow, from, to)| (&**shadow, *from, *to))).into_iter();
                self.refreshes.retain(|_| !same.next().unwrap_or(false));
            } else {
                self.ensure_ahead_snap();
                let ahead_snap = &self.ahead_snap;
                self.refreshes.retain(|(shadow, from, to)| !shadow.nothing_new_with(ahead_snap, *from, *to - *from));
            }
            crate::cores::log::note(crate::cores::log::COPIES, started.elapsed().as_micros() as u64);
            PREPARING[0].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
            let skipped = (all - self.refreshes.len()) as u64;
            if skipped != 0 {
                FLUSHES[2].fetch_add(skipped, Ordering::Relaxed);
            }
        }
        let many = light && self.refreshes.len() > FEW;
        let mut lap = std::time::Instant::now();
        let sifted = many && !batch && flush_sift() && (!kept || !wide_refresh());
        if sifted {
            let started = std::time::Instant::now();
            self.ensure_ahead_snap();
            self.refreshes = sift_spans(std::mem::take(&mut self.refreshes), &self.ahead_snap);
            PREPARING[0].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        if many {
            AMONG[0].fetch_add(lap.elapsed().as_nanos() as u64, Ordering::Relaxed);
            lap = std::time::Instant::now();
        }
        if self.refreshes.is_empty() {
            return;
        }
        let ahead = !kept && self.refreshes.len() > 1;
        if ahead {
            let started = std::time::Instant::now();
            let ranges: Vec<(usize, usize)> = self
                .refreshes
                .iter()
                .filter(|r| r.0.asked_ahead())
                .map(|r| (r.1, r.2))
                .collect();
            if many {
                AMONG[3].fetch_add(ranges.len() as u64, Ordering::Relaxed);
            }
            if !ranges.is_empty() {
                crate::watch::ask_ahead(&ranges);
            }
            PREPARING[0].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        if many {
            AMONG[1].fetch_add(lap.elapsed().as_nanos() as u64, Ordering::Relaxed);
            lap = std::time::Instant::now();
        }
        let check_noop = light && self.refreshes.len() > FEW && !sifted && !batch;
        if wide_refresh() && self.refreshes.len() >= 4 {
            let started = std::time::Instant::now();
            let before = PREPARING[0].load(Ordering::Relaxed);
            FLUSHES[3].fetch_add(self.refreshes.len() as u64, Ordering::Relaxed);
            if light {
                if check_noop {
                    self.ensure_ahead_snap();
                }
                let ahead_snap = &self.ahead_snap;
                if !check_noop && self.refreshes.len() > 1 {
                    largest_first(&mut self.refreshes, |&(_, from, to)| to - from);
                }
                let grain = if check_noop { MANY_CHUNK } else { crate::shadow::wide_chunk() };
                crate::shadow::wide_each_scoped(self.refreshes.len(), grain, &|lo, hi| {
                    let mut noops = 0u64;
                    for (shadow, from, to) in &self.refreshes[lo..hi] {
                        if check_noop && shadow.nothing_new_with(ahead_snap, *from, *to - *from) {
                            noops += 1;
                            continue;
                        }
                        Self::update(shadow, *from, *to);
                    }
                    if noops > 0 {
                        FLUSHES[2].fetch_add(noops, Ordering::Relaxed);
                    }
                });
                self.refreshes.clear();
            } else {
                let jobs: Vec<Box<dyn FnOnce() + Send>> = self
                    .refreshes
                    .drain(..)
                    .map(|(shadow, from, to)| Box::new(move || Self::update(&shadow, from, to)) as Box<dyn FnOnce() + Send>)
                    .collect();
                crate::shadow::wide_run(jobs);
            }
            let summed = PREPARING[0].load(Ordering::Relaxed).saturating_sub(before);
            PREPARING[0].fetch_sub(summed.saturating_sub(started.elapsed().as_micros() as u64), Ordering::Relaxed);
        } else if check_noop {
            self.ensure_ahead_snap();
            let ahead_snap = &self.ahead_snap;
            let mut noops = 0u64;
            for (shadow, from, to) in &self.refreshes {
                if shadow.nothing_new_with(ahead_snap, *from, *to - *from) {
                    noops += 1;
                    continue;
                }
                Self::update(shadow, *from, *to);
            }
            if noops > 0 {
                FLUSHES[2].fetch_add(noops, Ordering::Relaxed);
            }
            self.refreshes.clear();
        } else {
            for (shadow, from, to) in self.refreshes.drain(..) {
                Self::update(&shadow, from, to);
            }
        }
        if many {
            AMONG[2].fetch_add(lap.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        if ahead {
            crate::watch::ask_ahead_done();
        }
    }
}

fn written_over(from: usize, to: usize, dst: usize, end: usize, aliases: &[usize]) -> bool {
    (from < end && dst < to)
        || aliases.iter().any(|&other| from < other.saturating_add(crate::watch::PAGE) && other < to)
}

fn scoped_writes() -> bool {
    crate::toggled!("LEILA_SCOPED_WRITES")
}

static SCOPED: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

fn scoped_line(frames: f64) {
    let n: [f64; 8] = std::array::from_fn(|i| SCOPED[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if n[0] <= 0.0 {
        return;
    }
    tracing::info!(
        "title writes among the steps per frame (LEILA_SCOPED_WRITES is on): {:.1}; before them {:.1} pending refreshes done \
         as they read what is written, {:.1} left for a later flush; past them {:.1} copies refreshed ahead stood ({:.1} \
         forgotten), {:.1} textures checked stood ({:.1} forgotten), {:.1} textures due left for a later flush",
        n[0],
        n[1],
        n[2],
        n[3],
        n[4],
        n[5],
        n[6],
        n[7],
    );
}

fn flush_sift() -> bool {
    crate::toggled!("LEILA_FLUSH_SIFT")
}

pub(crate) fn copy_mapped(dst: *mut u8, src: *const u8, len: usize, title_dst: bool) {
    crate::gpu_owned::ensure_cpu_accessible(src as usize, len);
    if title_dst {
        crate::gpu_owned::ensure_cpu_accessible(dst as usize, len);
    }
    #[cfg(feature = "diagnostics")]
    match crate::copystat::mode() {
        1 => {
            unsafe { std::ptr::copy(src, dst, len) };
            return;
        }
        2 => return,
        _ => {}
    }
    if len == 0 {
        return;
    }
    static ASK: OnceLock<bool> = OnceLock::new();
    let ask_first = title_dst
        && *ASK.get_or_init(|| std::env::var_os("LEILA_COPY_ASK").is_some_and(|v| v == "1"));
    if ask_first && !crate::texture::committed(dst, len) {
        return;
    }
    if title_dst {
        crate::watch::materialize(dst as usize, len);
        crate::watch::writing(dst as usize, len);
    }
    #[cfg(feature = "diagnostics")]
    let moved = std::time::Instant::now();
    let since = crate::watch::changes();
    let whole = read(src, dst, len) || title_dst && crate::watch::again_after_change(since, || read(src, dst, len));
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::MoveUs, moved.elapsed().as_micros() as u64);
    if whole {
        return;
    }
    if title_dst && !ask_first && !crate::texture::committed(dst, len) {
        crate::watch::lost("a copy of the title's", dst as usize, len);
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::Fallbacks, 1);
    #[cfg(feature = "diagnostics")]
    let sparse = std::time::Instant::now();
    if !title_dst && len >= 64 << 10 {
        read_sparse(src, dst, len);
    } else {
        read_pieces(src, dst, len);
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::SparseUs, sparse.elapsed().as_micros() as u64);
}

fn read_sparse(src: *const u8, dst: *mut u8, len: usize) {
    use crate::memcalls::sys::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, VirtualQuery,
    };
    let mut offset = 0;
    while offset < len {
        let at = src.wrapping_add(offset);
        let to = dst.wrapping_add(offset);
        let remaining = len - offset;
        let mut plain = remaining;
        if let Some(soft) = crate::watch::soft() {
            let (from_pages, n) = (soft.read)(at as usize, to, remaining);
            if from_pages && n != 0 {
                offset += n;
                continue;
            }
            if n != 0 {
                plain = n;
            }
        }
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let size = unsafe { VirtualQuery(at.cast(), &mut info, size_of_val(&info)) };
        let n = (info.BaseAddress as usize).saturating_add(info.RegionSize)
            .saturating_sub(at as usize).min(plain);
        if size != size_of_val(&info) || n == 0 {
            read_pieces(at, to, remaining);
            break;
        }
        if info.State != MEM_COMMIT || info.Protect == PAGE_NOACCESS {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
            unsafe { to.write_bytes(0, n) };
        } else if !read(at, to, n) {
            read_pieces(at, to, n);
        }
        offset += n;
    }
}

fn read_pieces(src: *const u8, dst: *mut u8, len: usize) {
    for_pieces(src as usize, len, 64 << 10, |at, n| {
        let to = dst.wrapping_add(at - src as usize);
        if !read(at as *const u8, to, n) {
            for_pieces(at, n, 4 << 10, |at, n| {
                let to = dst.wrapping_add(at - src as usize);
                if !read(at as *const u8, to, n) {
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
                    zero(to, n);
                }
            });
        }
    });
}

fn zero(to: *mut u8, n: usize) {
    static ZEROS: [u8; 4096] = [0; 4096];
    if n <= ZEROS.len() && crate::safecopy::on() {
        if !unsafe { crate::safecopy::copy(to, ZEROS.as_ptr(), n) } {
            crate::watch::lost("zeros", to as usize, n);
        }
        return;
    }
    unsafe { to.write_bytes(0, n) };
}

pub(crate) fn read_into(src: *const u8, dst: &mut [u8]) -> bool {
    read(src, dst.as_mut_ptr(), dst.len())
}

pub(crate) fn read_there(src: *const u8, dst: &mut [u8]) -> usize {
    dst.fill(0);
    let (start, len) = (src as usize, dst.len());
    let mut got = 0;
    let mut read_part = |at: usize, n: usize| {
        let piece = &mut dst[at - start..at - start + n];
        if read_into(at as *const u8, piece) {
            got += n;
            return;
        }
        piece.fill(0);
        for_pieces(at, n, 64 << 10, |from, n| {
            let piece = &mut dst[from - start..from - start + n];
            if read_into(from as *const u8, piece) {
                got += n;
                return;
            }
            piece.fill(0);
            for_pieces(from, n, 4 << 10, |from, n| {
                let piece = &mut dst[from - start..from - start + n];
                if read_into(from as *const u8, piece) {
                    got += n;
                } else {
                    piece.fill(0);
                }
            });
        });
    };
    let mut next = start;
    let runs = crate::inplace::shown_runs(start, len);
    for (at, n) in runs {
        if at > next {
            read_part(next, at - next);
        }
        read_part(at, n);
        next = at + n;
    }
    if next - start < len {
        read_part(next, len - (next - start));
    }
    got
}

fn read(src: *const u8, dst: *mut u8, len: usize) -> bool {
    if let Some(soft) = crate::watch::soft() {
        let mut done = 0;
        while done < len {
            let (at, to) = (src.wrapping_add(done), dst.wrapping_add(done));
            let (mut from_pages, mut n) = (soft.read)(at as usize, to, len - done);
            if !from_pages && n != 0 && !read_plain(at, to, n) {
                (from_pages, n) = (soft.read)(at as usize, to, len - done);
                if !from_pages {
                    return false;
                }
            }
            if n == 0 {
                return false;
            }
            done += n;
        }
        return true;
    }
    crate::watch::materialize(src as usize, len);
    read_plain(src, dst, len)
}

fn read_plain(src: *const u8, dst: *mut u8, len: usize) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if crate::safecopy::on() {
        return unsafe { crate::safecopy::copy(dst, src, len) };
    }
    let mut done = 0;
    crate::memcalls::metered(crate::memcalls::Api::ReadProcessMemory, len, || unsafe {
        ReadProcessMemory(GetCurrentProcess(), src.cast(), dst.cast(), len, &mut done) != 0
    })
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtWriteVirtualMemory(
        process: *mut std::ffi::c_void,
        base: *mut std::ffi::c_void,
        buffer: *const std::ffi::c_void,
        size: usize,
        written: *mut usize,
    ) -> i32;
}

fn direct_writes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_DIRECT_WRITES").is_none_or(|v| v != "0"))
}

pub(crate) fn write_mapped(dst: *mut u8, src: *const u8, len: usize) {
    use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    crate::watch::materialize(dst as usize, len);
    let direct = direct_writes();
    let since = crate::watch::changes();
    let write = |at: usize, n: usize| {
        let from = src.wrapping_add(at - dst as usize);
        if crate::safecopy::on() {
            return unsafe { crate::safecopy::copy(at as *mut u8, from, n) };
        }
        let mut done = 0;
        if direct {
            return crate::memcalls::metered(crate::memcalls::Api::NtWriteVirtualMemory, n, || unsafe {
                NtWriteVirtualMemory(GetCurrentProcess(), at as _, from.cast(), n, &mut done) >= 0
            });
        }
        crate::memcalls::metered(crate::memcalls::Api::WriteProcessMemory, n, || unsafe {
            WriteProcessMemory(GetCurrentProcess(), at as _, from.cast(), n, &mut done) != 0
        })
    };
    if len == 0 || write(dst as usize, len) {
        return;
    }
    for_pieces(dst as usize, len, 64 << 10, |at, n| {
        if !write(at, n) {
            for_pieces(at, n, 4 << 10, |at, n| {
                if write(at, n) {
                    return;
                }
                crate::watch::writing(at, n);
                if !write(at, n) && !crate::watch::again_after_change(since, || write(at, n)) {
                    crate::watch::lost("a host copy's bytes", at, n);
                }
            });
        }
    });
}

fn for_pieces(start: usize, len: usize, step: usize, mut f: impl FnMut(usize, usize)) {
    let end = start + len;
    let mut at = start;
    while at < end {
        let next = ((at / step + 1) * step).min(end);
        f(at, next - at);
        at = next;
    }
}

impl Host {
    pub(crate) fn queue(&self) -> &ID3D12CommandQueue {
        &self.queue
    }

    pub(crate) fn read_back(&self, size: u64) -> Option<crate::texback::ReadBack> {
        crate::texback::take_read_back(self, size)
    }

    pub(crate) fn read_back_buffer(&self, size: u64) -> Option<ID3D12Resource> {
        const LARGEST: u64 = 256 << 20;
        const KEPT: usize = 48;
        const KEPT_BYTES: u64 = 1 << 30;
        static POOL: Mutex<Vec<(u64, ID3D12Resource)>> = Mutex::new(Vec::new());
        static ON: OnceLock<bool> = OnceLock::new();
        let idle = |buffer: &ID3D12Resource| unsafe {
            let vtable = Interface::vtable(buffer);
            let count = (vtable.base__.base__.base__.base__.AddRef)(buffer.as_raw());
            (vtable.base__.base__.base__.base__.Release)(buffer.as_raw());
            count == 2
        };
        let pooled = size <= LARGEST && *ON.get_or_init(|| std::env::var_os("LEILA_READ_BACK_POOL").is_some_and(|v| v == "1"));
        let size = match size {
            _ if !pooled => size,
            0..=0x100_0000 => size.max(64 << 10).next_power_of_two(),
            _ => size.next_multiple_of(8 << 20),
        };
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        if pooled
            && let Some((_, buffer)) = pool.iter().find(|(kept, buffer)| *kept == size && idle(buffer))
        {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::ReadBacksReused, 1);
            return Some(buffer.clone());
        }
        #[cfg(feature = "diagnostics")]
        {
            crate::copystat::add(crate::copystat::C::ReadBacksMade, 1);
            crate::copystat::add(crate::copystat::C::ReadBacksMadeBytes, size);
        }
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let create = |buffer: &mut Option<ID3D12Resource>| {
            unsafe {
                self.device.CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    buffer,
                )
            }
        };
        let mut made = create(&mut buffer);
        if made.is_err() && crate::fetchmem::on() {
            std::thread::sleep(std::time::Duration::from_millis(5));
            buffer = None;
            made = create(&mut buffer);
        }
        match made {
            Ok(()) => {
                if let Some(buffer) = &buffer {
                    crate::residency::placed(buffer, size);
                    crate::cardledger::made(&self.device, buffer, crate::cardledger::Kind::Shared);
                }
                if pooled && let Some(buffer) = &buffer {
                    let full = |pool: &Vec<(u64, ID3D12Resource)>| {
                        pool.len() >= KEPT || pool.iter().map(|(kept, _)| kept).sum::<u64>() + size > KEPT_BYTES
                    };
                    while full(&pool) {
                        let Some(i) = pool.iter().position(|(_, b)| idle(b)) else {
                            break;
                        };
                        pool.swap_remove(i);
                    }
                    if !full(&pool) {
                        pool.push((size, buffer.clone()));
                    }
                }
                buffer
            }
            Err(e) => {
                tracing::warn!(error = %e, size, "no read-back buffer");
                None
            }
        }
    }

    pub(crate) fn upload_buffer(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        if let Some(cut) = crate::pool::cpu_buffer(&self.device, crate::pool::CpuBuffer::Upload, size) {
            return Some(cut);
        }
        self.upload_buffer_own(size)
    }

    pub(crate) fn upload_buffer_own(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        self.try_upload_buffer_own(size)
            .inspect_err(|e| Self::report_upload_error(size, e))
            .ok()
    }

    pub(crate) fn report_upload_error(size: u64, error: &windows::core::Error) {
        crate::residency::allocation_error(error);
        tracing::warn!(%error, size, "no upload buffer");
    }

    pub(crate) fn try_upload_buffer_own(&self, size: u64) -> windows::core::Result<(ID3D12Resource, *mut u8)> {
        MADE[0].fetch_add(1, Ordering::Relaxed);
        MADE[1].fetch_add(size, Ordering::Relaxed);
        let (made, freed) = make_or_free_and_retry(
            || crate::memcalls::metered(crate::memcalls::Api::D3d12Made, size as usize, || self.make_upload_buffer(size)),
            free_all_spares,
        );
        if freed > 0 && made.is_ok() {
            let times = UPLOAD_RETRIED.fetch_add(1, Ordering::Relaxed) + 1;
            if times.is_power_of_two() {
                tracing::warn!(
                    size,
                    freed_mb = freed >> 20,
                    times,
                    "an upload buffer refused for want of memory (0x8007000E) was made once the spares were freed"
                );
            }
        }
        made
    }

    fn make_upload_buffer(&self, size: u64) -> windows::core::Result<(ID3D12Resource, *mut u8)> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    buffer_not_resident(),
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    buffer_resident(&self.device, b)?;
                    b.Map(0, None, Some(&mut data))
                })
        }?;
        let buffer = buffer.ok_or_else(windows::core::Error::empty)?;
        #[cfg(feature = "diagnostics")]
        crate::book::made(&buffer, || "an upload buffer".into());
        crate::residency::placed(&buffer, size);
        crate::cardledger::made(&self.device, &buffer, crate::cardledger::Kind::Shared);
        Ok((buffer, data.cast()))
    }

    fn discrete_nvidia(&self) -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let Some(adapter) = self.adapter.as_ref() else {
                return false;
            };
            let nvidia = unsafe { adapter.GetDesc1() }.is_ok_and(|d| d.VendorId == 0x10DE);
            if !nvidia {
                return false;
            }
            let mut arch = D3D12_FEATURE_DATA_ARCHITECTURE::default();
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_ARCHITECTURE,
                        (&raw mut arch).cast(),
                        size_of_val(&arch) as u32,
                    )
                    .is_ok()
            };
            let discrete = ok && !arch.UMA.as_bool();
            tracing::info!(discrete, "write-back scratch default");
            discrete
        })
    }

    pub(crate) fn writeback_upload_buffer(&self, size: u64) -> windows::core::Result<(ID3D12Resource, *mut u8)> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    buffer_not_resident(),
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    buffer_resident(&self.device, b)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        #[cfg(feature = "diagnostics")]
        if made.is_ok()
            && let Some(b) = &buffer
        {
            crate::book::made(b, || "a write-back upload buffer".into());
        }
        match made {
            Ok(()) => {
                MADE[0].fetch_add(1, Ordering::Relaxed);
                MADE[1].fetch_add(size, Ordering::Relaxed);
                if let Some(b) = &buffer {
                    crate::cardledger::made(&self.device, b, crate::cardledger::Kind::Shared);
                }
                Ok((buffer.ok_or_else(windows::core::Error::empty)?, data.cast()))
            }
            Err(e) => {
                tracing::debug!(error = %e, size, "write-back upload buffer failed; falling back to upload heap");
                Err(e)
            }
        }
    }

    pub(crate) fn upload_buffer_maybe_wb(&self, size: u64, wb: bool) -> Option<(ID3D12Resource, *mut u8, bool)> {
        use windows::Win32::Foundation::{E_INVALIDARG, E_NOTIMPL};
        static WB_OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        if wb && WB_OK.load(Ordering::Relaxed) {
            match self.writeback_upload_buffer(size) {
                Ok((buffer, data)) => return Some((buffer, data, true)),
                Err(e) if matches!(e.code(), E_INVALIDARG | E_NOTIMPL | DXGI_ERROR_UNSUPPORTED) => {
                    tracing::warn!(error = %e, "write-back upload memory unsupported; using upload heap");
                    WB_OK.store(false, Ordering::Relaxed);
                }
                Err(_) => {}
            }
        }
        let (buffer, data) = self.upload_buffer(size)?;
        Some((buffer, data, false))
    }
}

pub(crate) fn swap_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format.0 {
        27..=32 => DXGI_FORMAT_R8G8B8A8_UNORM,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_UNORM,
        23..=25 => DXGI_FORMAT_R10G10B10A2_UNORM,
        9..=14 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return None,
    })
}

mod present_aside {
    use std::sync::{Condvar, Mutex, OnceLock};

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{DXGI_PRESENT, DXGI_PRESENT_ALLOW_TEARING, IDXGISwapChain3};
    use windows::core::Interface;

    struct Copy {
        queue: ID3D12CommandQueue,
        allocator: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        ran: ID3D12Fence,
        drawn: ID3D12Fence,
        at: u64,
        from: ID3D12Resource,
    }

    struct Job {
        chain: IDXGISwapChain3,
        tearing: bool,
        frame: u64,
        copy: Option<Copy>,
        handed: u64,
        waited: u64,
        scene: bool,
    }
    unsafe impl Send for Job {}

    #[derive(Default)]
    struct State {
        job: Option<Job>,
        busy: bool,
        refused: bool,
    }

    static STATE: (Mutex<Option<State>>, Condvar) = (Mutex::new(None), Condvar::new());

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("LEILA_PRESENT_ASIDE").is_some_and(|v| v == "1")) || own_queue()
    }

    pub(super) fn own_queue() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("LEILA_PRESENT_QUEUE").is_some_and(|v| v == "1"))
    }

    fn trace_to() -> Option<&'static std::path::Path> {
        static TO: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
        TO.get_or_init(|| std::env::var_os("LEILA_PRESENT_TRACE").filter(|v| !v.is_empty()).map(Into::into)).as_deref()
    }

    fn stamp() -> u64 {
        static START: OnceLock<std::time::Instant> = OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
    }

    static WAITED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn traced(row: [u64; 8]) {
        static ROWS: Mutex<Vec<[u64; 8]>> = Mutex::new(Vec::new());
        let Some(to) = trace_to() else { return };
        let mut rows = ROWS.lock().unwrap_or_else(|e| e.into_inner());
        rows.push(row);
        if rows.len() >= 128 {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(to) {
                let mut text = String::with_capacity(rows.len() * 64);
                for r in rows.iter() {
                    text.push_str(&format!("{},{},{},{},{},{},{},{}\n", r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7]));
                }
                let _ = file.write_all(text.as_bytes());
            }
            rows.clear();
        }
    }

    fn pace_asked() -> i32 {
        static PACE: OnceLock<i32> = OnceLock::new();
        *PACE.get_or_init(|| match std::env::var("LEILA_PACE").as_deref().map(str::trim) {
            Ok("auto") => -1,
            Ok(n) => n.parse().ok().filter(|n| (0..=64).contains(n)).unwrap_or(0),
            Err(_) => 0,
        })
    }

    #[derive(Default)]
    struct Pace {
        chain: usize,
        output: Option<windows::Win32::Graphics::Dxgi::IDXGIOutput>,
        period: std::time::Duration,
        shown: Option<std::time::Instant>,
        refreshes: u32,
        counts: [u32; 2],
        hold: u32,
        again: u32,
        trying: bool,
    }

    impl Pace {
        fn wait(&mut self, chain: &IDXGISwapChain3, scene: bool) -> bool {
            let asked = pace_asked();
            if asked == 0 {
                return false;
            }
            let key = chain.as_raw() as usize;
            if self.chain != key {
                *self = Pace { chain: key, output: unsafe { chain.GetContainingOutput() }.ok(), again: 2048, hold: 1024, ..Default::default() };
                if let Some(output) = &self.output {
                    let mut last = std::time::Instant::now();
                    let mut shortest = std::time::Duration::MAX;
                    for i in 0..6 {
                        if unsafe { output.WaitForVBlank() }.is_err() {
                            shortest = std::time::Duration::MAX;
                            break;
                        }
                        let now = std::time::Instant::now();
                        if i > 0 && now - last > std::time::Duration::from_micros(500) {
                            shortest = shortest.min(now - last);
                        }
                        last = now;
                    }
                    if shortest == std::time::Duration::MAX {
                        self.output = None;
                    } else {
                        self.period = shortest;
                        let thirty = (1.0 / 30.0 / shortest.as_secs_f64()).round().max(1.0) as u32;
                        self.refreshes = if asked < 0 { thirty } else { asked as u32 };
                        tracing::info!(
                            refreshes = self.refreshes,
                            refresh_us = shortest.as_micros() as u64,
                            auto = asked < 0,
                            "frames are paced: each is shown for that many refreshes (LEILA_PACE)"
                        );
                    }
                }
            }
            let Some(output) = &self.output else { return true };
            let (Some(shown), true) = (self.shown, scene) else {
                self.shown = scene.then(std::time::Instant::now);
                return true;
            };
            let due = shown + self.period * self.refreshes;
            let ready = std::time::Instant::now();
            let mut waits = 0;
            while std::time::Instant::now() + self.period / 2 < due && waits < self.refreshes + 2 {
                if unsafe { output.WaitForVBlank() }.is_err() {
                    self.output = None;
                    return true;
                }
                waits += 1;
            }
            self.shown = Some(std::time::Instant::now());
            self.counts[0] += 1;
            self.counts[1] += u32::from(ready > due + self.period / 2);
            self.hold = self.hold.saturating_sub(1);
            if asked < 0 {
                let [frames, late] = self.counts;
                let before = self.refreshes;
                if self.trying && frames >= 48 && late * 3 > frames {
                    self.refreshes += 1;
                    self.trying = false;
                    self.again = (self.again * 2).min(16384);
                    self.hold = self.again;
                } else if frames >= 192 {
                    if self.trying && late * 6 > frames {
                        self.refreshes += 1;
                        self.again = (self.again * 2).min(16384);
                        self.hold = self.again;
                    } else if self.trying {
                        (self.again, self.hold) = (2048, 384);
                    } else if late * 4 > frames && self.refreshes < 64 {
                        self.refreshes += 1;
                        (self.again, self.hold) = (2048, 384);
                    } else if self.hold == 0 && self.refreshes > 1 {
                        self.refreshes -= 1;
                        self.trying = true;
                        self.counts = [0; 2];
                    }
                    if !(self.trying && self.refreshes < before) {
                        self.trying = false;
                    }
                }
                if self.refreshes != before {
                    self.counts = [0; 2];
                    tracing::info!(
                        refreshes = self.refreshes,
                        a_second = format!("{:.1}", 1.0 / (self.period.as_secs_f64() * f64::from(self.refreshes))),
                        late,
                        frames,
                        trying = self.trying,
                        "the pace changed (LEILA_PACE=auto)"
                    );
                }
            }
            if self.counts[0] >= 192 {
                if self.counts[1] > 0 {
                    tracing::info!(refreshes = self.refreshes, late = self.counts[1], frames = self.counts[0], "paced frames that were late since the last line (LEILA_PACE)");
                }
                self.counts = [0; 2];
            }
            true
        }

        fn presented(&mut self) {
            if let Some(shown) = self.shown {
                let now = std::time::Instant::now();
                if !self.period.is_zero() && now > shown + self.period {
                    self.shown = Some(now);
                }
            }
        }
    }

    pub(super) fn wait() -> bool {
        let began = trace_to().map(|_| stamp());
        let mut s = STATE.0.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let state = s.get_or_insert_with(State::default);
            if !state.busy {
                if let Some(began) = began {
                    WAITED.fetch_add(stamp() - began, std::sync::atomic::Ordering::Relaxed);
                }
                return std::mem::take(&mut state.refused);
            }
            s = STATE.1.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(super) fn hand(chain: IDXGISwapChain3, tearing: bool, frame: u64) {
        hand_job(Job { chain, tearing, frame, copy: None, handed: 0, waited: 0, scene: false });
    }

    fn hand_job(mut job: Job) {
        static DRAWN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let drawn = crate::draw::drawn();
        job.scene = drawn.saturating_sub(DRAWN.swap(drawn, std::sync::atomic::Ordering::Relaxed)) >= 200;
        if trace_to().is_some() {
            job.handed = stamp();
            job.waited = WAITED.swap(0, std::sync::atomic::Ordering::Relaxed);
        }
        static STARTED: std::sync::Once = std::sync::Once::new();
        static THREAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        STARTED.call_once(|| {
            let made = std::thread::Builder::new().name("leila-present".into()).spawn(run);
            THREAD.store(made.is_ok(), std::sync::atomic::Ordering::Release);
        });
        if !THREAD.load(std::sync::atomic::Ordering::Acquire) {
            present(&job, &mut Pace::default());
            return;
        }
        let mut s = STATE.0.lock().unwrap_or_else(|e| e.into_inner());
        let state = s.get_or_insert_with(State::default);
        state.job = Some(job);
        state.busy = true;
        drop(s);
        STATE.1.notify_all();
    }

    fn copy_in(chain: &IDXGISwapChain3, c: &Copy) -> windows::core::Result<()> {
        unsafe {
            c.queue.Wait(&c.drawn, c.at)?;
            if c.at > 1 {
                c.ran.SetEventOnCompletion(c.at - 1, HANDLE::default())?;
            }
            c.allocator.Reset()?;
            c.list.Reset(&c.allocator, None)?;
            let back: ID3D12Resource = chain.GetBuffer(chain.GetCurrentBackBufferIndex())?;
            c.list.ResourceBarrier(&[
                super::transition(&c.from, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE),
                super::transition(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            { let _m = crate::marks::copy(&*c.list, "ours: present copy in"); c.list.CopyResource(&back, &c.from); }
            c.list.ResourceBarrier(&[
                super::transition(&c.from, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT),
                super::transition(&back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT),
            ]);
            c.list.Close()?;
            c.queue.ExecuteCommandLists(&[Some(c.list.cast::<ID3D12CommandList>()?)]);
        }
        Ok(())
    }

    fn present(job: &Job, pace: &mut Pace) -> bool {
        let began = trace_to().map(|_| stamp());
        if let Some(c) = &job.copy {
            let copied = copy_in(&job.chain, c);
            if let Err(e) = &copied {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| tracing::warn!(error = %e, frame = job.frame, "a frame could not be copied to the back buffer on the swap chain's queue (logged once)"));
            }
        }
        if pace_asked() != 0 && let Some(c) = &job.copy {
            let _ = unsafe { c.drawn.SetEventOnCompletion(c.at, HANDLE::default()) };
        }
        let paced = pace.wait(&job.chain, job.scene);
        let called = began.map(|_| stamp());
        let shown = unsafe { job.chain.Present(0, if job.tearing && !paced { DXGI_PRESENT_ALLOW_TEARING } else { DXGI_PRESENT(0) }) };
        pace.presented();
        if let (Some(began), Some(called)) = (began, called) {
            let returned = stamp();
            let mut statistics = windows::Win32::Graphics::Dxgi::DXGI_FRAME_STATISTICS::default();
            let _ = unsafe { job.chain.GetFrameStatistics(&mut statistics) };
            traced([
                job.frame,
                job.handed,
                job.waited,
                began,
                called,
                returned,
                u64::from(statistics.PresentCount),
                u64::from(statistics.PresentRefreshCount),
            ]);
        }
        let mut refused = false;
        if shown.is_err() && job.tearing {
            tracing::warn!(code = %shown, frame = job.frame, "a present shown at once was refused; presenting at the next refresh for the rest of the run");
            let _ = unsafe { job.chain.Present(0, DXGI_PRESENT(0)) };
            refused = true;
        } else if shown.is_err() {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(code = %shown, frame = job.frame, "a present was refused (logged once)"));
        }
        if let Some(c) = &job.copy {
            let _ = unsafe { c.queue.Signal(&c.ran, c.at) };
        }
        refused
    }

    fn run() {
        crate::cores::keep_on_fast_cores("leila-present");
        let mut pace = Pace::default();
        loop {
            let job = {
                let mut s = STATE.0.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(job) = s.get_or_insert_with(State::default).job.take() {
                        break job;
                    }
                    s = STATE.1.wait(s).unwrap_or_else(|e| e.into_inner());
                }
            };
            let refused = {
                let _showing = crate::timeline::span("the host's Present, on its own thread");
                present(&job, &mut pace)
            };
            drop(job);
            let mut s = STATE.0.lock().unwrap_or_else(|e| e.into_inner());
            let state = s.get_or_insert_with(State::default);
            state.busy = false;
            state.refused |= refused;
            drop(s);
            STATE.1.notify_all();
        }
    }

    pub(super) struct Own {
        pub(super) queue: ID3D12CommandQueue,
        allocator: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        ran: ID3D12Fence,
        drawn: ID3D12Fence,
        at: u64,
        stand_ins: Vec<ID3D12Resource>,
        made_for: (u32, u32, DXGI_FORMAT),
        turn: usize,
    }

    impl Own {
        pub(super) fn new(device: &ID3D12Device) -> windows::core::Result<Own> {
            unsafe {
                let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })?;
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                list.Close()?;
                Ok(Own {
                    queue,
                    allocator,
                    list,
                    ran: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                    drawn: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                    at: 0,
                    stand_ins: Vec::new(),
                    made_for: (0, 0, DXGI_FORMAT(0)),
                    turn: 0,
                })
            }
        }

        pub(super) fn stand_in(&mut self, device: &ID3D12Device, width: u32, height: u32, format: DXGI_FORMAT) -> Option<ID3D12Resource> {
            if self.made_for != (width, height, format) || self.stand_ins.len() != 2 {
                self.stand_ins.clear();
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(width),
                    Height: height,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                    ..Default::default()
                };
                for _ in 0..2 {
                    let mut made: Option<ID3D12Resource> = None;
                    let done = unsafe {
                        device.CreateCommittedResource(
                            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_RESOURCE_STATE_PRESENT,
                            None,
                            &mut made,
                        )
                    };
                    match (done, made) {
                        (Ok(()), Some(texture)) => {
                            crate::cardledger::made(device, &texture, crate::cardledger::Kind::RenderTarget);
                            self.stand_ins.push(texture)
                        }
                        (e, _) => {
                            tracing::warn!(error = ?e.err(), width, height, format = format.0, "no stand-in for the back buffer");
                            self.stand_ins.clear();
                            return None;
                        }
                    }
                }
                self.made_for = (width, height, format);
                tracing::info!(width, height, format = format.0, "the swap chain has a queue of its own: frames are drawn into stand-ins and copied to it there (LEILA_PRESENT_QUEUE=1)");
            }
            self.turn = (self.turn + 1) % 2;
            Some(self.stand_ins[self.turn].clone())
        }

        pub(super) fn hand(&mut self, main: &ID3D12CommandQueue, chain: &IDXGISwapChain3, from: &ID3D12Resource, tearing: bool, frame: u64) {
            self.at += 1;
            let _ = unsafe { main.Signal(&self.drawn, self.at) };
            hand_job(Job {
                chain: chain.clone(),
                tearing,
                frame,
                copy: Some(Copy {
                    queue: self.queue.clone(),
                    allocator: self.allocator.clone(),
                    list: self.list.clone(),
                    ran: self.ran.clone(),
                    drawn: self.drawn.clone(),
                    at: self.at,
                    from: from.clone(),
                }),
                handed: 0,
                waited: 0,
                scene: false,
            });
        }
    }
}

pub const BUFFERS: u32 = 8;

pub(crate) static SWAP_BUFFERS_NOW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(BUFFERS);

pub(crate) fn swap_buffers_now() -> u32 {
    SWAP_BUFFERS_NOW.load(Ordering::Relaxed)
}

fn swap_buffers_switch() -> Option<u32> {
    static N: OnceLock<Option<u32>> = OnceLock::new();
    *N.get_or_init(|| {
        let n = std::env::var("LEILA_SWAP_BUFFERS").ok().and_then(|v| v.trim().parse::<u32>().ok()).filter(|n| (2..=BUFFERS).contains(n));
        if let Some(n) = n {
            tracing::info!(buffers = n, "swap chain: {n} back buffers while frame generation is off, {BUFFERS} while it is on (LEILA_SWAP_BUFFERS)");
        }
        n
    })
}

fn swap_buffers_for(switch: Option<u32>, fsr_chain: bool, framegen_asked: bool) -> u32 {
    match switch {
        Some(n) if !fsr_chain && !framegen_asked => n,
        _ => BUFFERS,
    }
}

#[cfg(test)]
mod swap_buffers_tests {
    use super::*;

    #[test]
    fn fewer_back_buffers_only_without_frame_generation() {
        assert_eq!(swap_buffers_for(None, false, false), BUFFERS);
        assert_eq!(swap_buffers_for(None, false, true), BUFFERS);
        assert_eq!(swap_buffers_for(Some(3), false, false), 3);
        assert_eq!(swap_buffers_for(Some(3), false, true), BUFFERS);
        assert_eq!(swap_buffers_for(Some(3), true, false), BUFFERS);
        assert_eq!(SWAP_BUFFERS_NOW.load(Ordering::Relaxed), BUFFERS);
    }
}

#[derive(Default)]
struct Presentation {
    presenter: Option<Presenter>,
    retry: SwapChainRetry,
}

#[derive(Default)]
struct SwapChainRetry {
    next_attempt: Option<Instant>,
}

impl SwapChainRetry {
    fn attempt<T, E>(
        &mut self,
        now: Instant,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Option<Result<T, E>> {
        if self.next_attempt.is_some_and(|next| now < next) {
            return None;
        }
        let result = operation();
        self.next_attempt = result.is_err().then(|| now + Duration::from_secs(1));
        Some(result)
    }
}

struct Presenter {
    swap_chain: IDXGISwapChain3,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    color_space: DXGI_COLOR_SPACE_TYPE,
    buffers: u32,
    copy: HostList,
    ahead: Vec<(HostList, u64)>,
    hwnd: HWND,
    meter: Meter,
    composer: Option<crate::compose::Composer>,
    single: Option<crate::compose::Composer>,
    panel: panel::Panel,
    notice: panel::Notice,
    low_commit: low_commit::Watch,
    menu: menu::Menu,
    leila: leila::Leila,
    splash: splash::Splash,
    tearing: bool,
    presents_tearing: bool,
    present_refused: bool,
    own: Option<present_aside::Own>,
    smooth: Option<smooth::Smoothness>,
    #[cfg(feature = "diagnostics")]
    flicker: Option<flicker::Detector>,
    pace: pace::Pace,
}

impl Presenter {
    fn show(
        &mut self,
        frame: u64,
        presenting: Option<crate::streamline::Presenting>,
        own: Option<(&ID3D12CommandQueue, &ID3D12Resource)>,
    ) {
        let mut showing = crate::timeline::span("the host's Present call");
        let called = crate::streamline::present_called(&presenting);
        if presenting.is_some() && self.own.is_none() && !present_aside::on() && present_sent() {
            SHOWN_SENT[0].fetch_add(1, Ordering::Relaxed);
            publish(Published::Show(Box::new(Showing {
                chain: self.swap_chain.clone(),
                tearing: self.presents_tearing,
                frame,
                presenting,
                called,
            })));
            return;
        }
        let issued = Instant::now();
        let call_began = crate::bench::get().map(|_| Instant::now());
        let shown = match (self.own.as_mut(), own) {
            (Some(theirs), Some((queue, back))) => {
                theirs.hand(queue, &self.swap_chain, back, self.presents_tearing, frame);
                windows::core::HRESULT(0)
            }
            _ if present_aside::on() => {
                present_aside::hand(self.swap_chain.clone(), self.presents_tearing, frame);
                windows::core::HRESULT(0)
            }
            _ => unsafe { self.swap_chain.Present(0, if self.presents_tearing { DXGI_PRESENT_ALLOW_TEARING } else { DXGI_PRESENT(0) }) },
        };
        let mut retry = None;
        if shown.is_err() && self.presents_tearing {
            tracing::warn!(code = %shown, frame, "a present shown at once was refused; presenting at the next refresh for the rest of the run");
            self.presents_tearing = false;
            retry = Some(unsafe { self.swap_chain.Present(0, DXGI_PRESENT(0)) }.0);
        } else if shown.is_err() && !self.present_refused {
            self.present_refused = true;
            tracing::warn!(code = %shown, frame, "a present was refused (logged once)");
        }
        crate::streamline::present_returned(called);
        crate::streamline::present_ends(presenting);
        crate::streamline::fsr::presented(&self.swap_chain, frame);
        let call_us = call_began.map(|began| began.elapsed().as_micros() as u64);
        if let Some(smooth) = self.smooth.as_mut() {
            let (count, display) = unsafe {
                let count = self.swap_chain.GetLastPresentCount().ok();
                let mut stats = DXGI_FRAME_STATISTICS::default();
                let display = self.swap_chain.GetFrameStatistics(&mut stats).ok().map(|()| smooth::Shown {
                    present: stats.PresentCount,
                    present_refresh: stats.PresentRefreshCount,
                    sync_refresh: stats.SyncRefreshCount,
                    sync_qpc: stats.SyncQPCTime,
                });
                (count, display)
            };
            if let Some(line) = smooth.present(issued, frame, count, display, self.presents_tearing) {
                tracing::info!("{line}");
            }
        }
        showing.next("the frame meter");
        self.shown(shown.0, retry, frame, call_us);
        showing.end();
    }

    fn shown(&mut self, code: i32, retry: Option<i32>, frame: u64, call_us: Option<u64>) {
        self.pace.shown(Instant::now());
        self.panel.frame(self.meter.line_due());
        self.menu.frame();
        self.leila.frame();
        self.meter.frame(self.hwnd, code, retry, frame, call_us);
        crate::stall::presented();
    }
}

fn tearing(factory: &IDXGIFactory2) -> bool {
    if std::env::var("LEILA_TEARING").is_ok_and(|v| v.trim() == "0") {
        return false;
    }
    let Ok(factory) = factory.cast::<IDXGIFactory5>() else { return false };
    let mut allowed = windows::core::BOOL(0);
    let asked = unsafe {
        factory.CheckFeatureSupport(
            DXGI_FEATURE_PRESENT_ALLOW_TEARING,
            (&raw mut allowed).cast(),
            size_of_val(&allowed) as u32,
        )
    };
    asked.is_ok() && allowed.as_bool()
}

fn chain_flags(tearing: bool) -> DXGI_SWAP_CHAIN_FLAG {
    if tearing { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING } else { DXGI_SWAP_CHAIN_FLAG(0) }
}

pub(crate) static METER_FPS_TENTHS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn frame_times_line(intervals: &mut Vec<f32>) {
    if intervals.is_empty() {
        return;
    }
    intervals.sort_unstable_by(f32::total_cmp);
    let at = |q: f32| intervals[((intervals.len() - 1) as f32 * q).round() as usize];
    let over = |ms: f32| intervals.iter().filter(|&&t| t > ms).count();
    tracing::info!(
        target: "leila_gpu::frame_times",
        "frame times: {} frames, median {:.1} ms, p95 {:.1}, p99 {:.1}, longest {:.1}; {} over 50 ms, {} over 100 ms",
        intervals.len(),
        at(0.5),
        at(0.95),
        at(0.99),
        intervals[intervals.len() - 1],
        over(50.0),
        over(100.0)
    );
    intervals.clear();
    exit_after_world();
}

fn exit_after_world() {
    static AFTER_S: OnceLock<Option<u64>> = OnceLock::new();
    let Some(after_s) = *AFTER_S.get_or_init(|| std::env::var("LEILA_EXIT_AFTER_WORLD_S").ok().and_then(|v| v.trim().parse().ok())) else {
        return;
    };
    let Some(since) = crate::world_since() else { return };
    if since.elapsed().as_secs() >= after_s {
        tracing::info!(after_s, "ending the process {after_s} s after the world was first drawn (LEILA_EXIT_AFTER_WORLD_S)");
        std::thread::sleep(std::time::Duration::from_millis(400));
        std::process::exit(0);
    }
}

struct Meter {
    frame_log: Option<frame_log::FrameLog>,
    since: std::time::Instant,
    frames: u32,
    #[cfg(feature = "diagnostics")]
    copy_stats_frames: u64,
    #[cfg(feature = "diagnostics")]
    each: FrameTimes,
    drawn: u64,
    logged: std::time::Instant,
    table_slot_frames: u64,
    last: std::time::Instant,
    seen_present: bool,
    window: u64,
    budget: pacing::Window,
    samples: Option<Vec<u128>>,
    intervals: Vec<f32>,
}

#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct FrameTimes {
    since: Option<std::time::Instant>,
    each: Vec<u32>,
    lost: u64,
}

#[cfg(feature = "diagnostics")]
impl FrameTimes {
    const MAX: usize = 50_000;

    fn add(&mut self, intervals: &[f32]) {
        self.since.get_or_insert_with(std::time::Instant::now);
        for ms in intervals {
            if self.each.len() < Self::MAX {
                let tenths = (ms * 10.0).ceil().max(0.0);
                self.each.push(tenths as u32);
            } else {
                self.lost += 1;
            }
        }
    }

    fn line(&mut self) {
        let each = std::mem::take(&mut self.each);
        let started = self.since.replace(std::time::Instant::now());
        let seconds = started.map_or(0.0, |s| s.elapsed().as_secs_f64());
        let lost = std::mem::take(&mut self.lost);
        if each.is_empty() {
            return;
        }
        let mut sorted = each.clone();
        sorted.sort_unstable();
        let tenth = |i: usize| f64::from(sorted[i]) / 10.0;
        let list: Vec<String> = each.iter().map(u32::to_string).collect();
        tracing::info!(
            target: "leila_gpu::framelog",
            "frame times: {} frames in {seconds:.1} s ({lost} not kept): shortest {:.1} ms, median {:.1}, longest {:.1}; each (0.1 ms): {}",
            each.len(),
            tenth(0),
            tenth(sorted.len() / 2),
            tenth(sorted.len() - 1),
            list.join(" ")
        );
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        self.report_budget();
        if let Some(log) = &self.frame_log {
            log.flush();
        }
    }
}

impl Meter {
    fn new() -> Self {
        let now = std::time::Instant::now();
        Meter {
            frame_log: frame_log::FrameLog::open(now),
            since: now,
            frames: 0,
            #[cfg(feature = "diagnostics")]
            copy_stats_frames: 0,
            #[cfg(feature = "diagnostics")]
            each: FrameTimes::default(),
            drawn: crate::draw::drawn(),
            logged: now,
            table_slot_frames: 0,
            last: now,
            seen_present: false,
            window: 0,
            budget: pacing::Window::default(),
            samples: std::env::var_os("LEILA_FRAME_SAMPLES").filter(|v| v == "1").map(|_| Vec::new()),
            intervals: Vec::with_capacity(512),
        }
    }

    fn report_budget(&mut self) {
        let w = std::mem::take(&mut self.budget);
        if w.attempts == 0 { return; }
        self.window += 1;
        let window = self.window;
        tracing::info!("present budget: window={window} intervals={} elapsed_ns={} over_60hz={} over_30hz={} attempts={} refused_attempts={} retried={} accepted={} status={} failed={}",
            w.intervals, w.elapsed_ns, w.over_60hz, w.over_30hz, w.attempts, w.refused_attempts,
            w.retried, w.accepted, w.status, w.failed);
        if let Some(samples) = &mut self.samples {
            tracing::info!("present intervals ns: window={window} {samples:?}");
            samples.clear();
        }
    }

    fn line_due(&self) -> bool {
        self.since.elapsed() >= std::time::Duration::from_secs(1)
    }

    fn frame(
        &mut self,
        hwnd: HWND,
        first: i32,
        retry: Option<i32>,
        present: u64,
        call_us: Option<u64>,
    ) {
        crate::pipeline::presented();
        #[cfg(feature = "diagnostics")]
        tracing::debug!(target: "leila_gpu::frame", token = crate::frame::current(), "present");
        #[cfg(feature = "diagnostics")]
        crate::copystat::presented();
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| {
            use windows_sys::Win32::Foundation::FILETIME;
            use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
            let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let (mut created, mut exited, mut kernel, mut user, mut now) = (zero, zero, zero, zero, zero);
            let ok = unsafe {
                GetSystemTimeAsFileTime(&mut now);
                GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user)
            } != 0;
            let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
            if ok {
                let ms = ticks(now).saturating_sub(ticks(created)) / 10_000;
                tracing::info!(ms, "first frame presented");
            }
        });
        self.frames += 1;
        crate::cardmeter::collect();
        if crate::pagemap::on() {
            crate::pagemap::report(crate::frame::current());
        }
        crate::ramtrim::frame(crate::frame::current());
        crate::shadow::page_report(crate::frame::current());
        crate::shadow::paged_sweep(crate::frame::current());
        crate::winreads::frame_end(crate::frame::current());
        crate::hotpages::sweep(crate::frame::current());
        if crate::alias_rt::on() {
            crate::alias_rt::report(crate::frame::current());
        }
        if crate::cardledger::on() && crate::cardledger::due(crate::frame::current()) {
            crate::cardledger::report(crate::frame::current(), host().and_then(|h| h.video_memory()));
        }
        self.table_slot_frames += 1;
        #[cfg(feature = "diagnostics")]
        {
            self.copy_stats_frames += 1;
        }
        let now = std::time::Instant::now();
        if let Some(log) = &mut self.frame_log {
            log.row(now, frame_log::Presented { present, first, retry, call_us });
        }
        let elapsed_frame = now - self.last;
        let interval = self.seen_present.then_some(elapsed_frame);
        self.seen_present = true;
        self.budget.observe(interval, first, retry);
        if let (Some(dt), Some(samples)) = (interval, &mut self.samples) {
            samples.push(dt.as_nanos());
        }
        self.intervals.push(elapsed_frame.as_secs_f32() * 1000.0);
        crate::hot::presented(elapsed_frame.as_secs_f32() * 1000.0);
        self.last = now;
        let elapsed = self.since.elapsed();
        if elapsed < std::time::Duration::from_secs(1) {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.each.add(&self.intervals);
        frame_times_line(&mut self.intervals);
        {
            static LAST_PLACEMENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let now = crate::host::now_ms();
            let last = LAST_PLACEMENT.swap(now, Ordering::Relaxed);
            if now.saturating_sub(last) >= 5_000 {
                crate::residency::placement_line(host().and_then(Host::video_memory_groups));
            }
        }

        self.report_budget();
        static TRACE_MEMORY: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
            std::env::var_os("LEILA_MEMORY_TRACE").is_some_and(|v| v == "1")
        });
        if *TRACE_MEMORY {
            let (resident, committed) = panel::process_memory();
            tracing::info!(
                process_resident_mib = resident >> 20,
                process_commit_mib = committed >> 20,
                physical_free_mib = crate::residency::physical_free() >> 20,
                "frame memory sample"
            );
            if let Some(host) = host() {
                host.log_video_memory("with the frame memory sample");
            }
        }
        let drawn = crate::draw::drawn();
        let frames = f64::from(self.frames);
        let fps = frames / elapsed.as_secs_f64();
        let ms = elapsed.as_secs_f64() * 1000.0 / frames;
        METER_FPS_TENTHS.store((fps * 10.0).round() as u32, Ordering::Relaxed);
        let draws = (drawn - self.drawn) as f64 / frames;
        (self.since, self.frames, self.drawn) = (std::time::Instant::now(), 0, drawn);
        let [cpu, gpu] = [0, 1].map(|i| {
            take(&SUBMISSION_US[i], &SUBMISSION_TAKEN[i]) as f64 / 1000.0 / frames
        });
        let [copy_ms, copy_mb, texture_ms, texture_mb] = [0, 1, 2, 3].map(|i| {
            let scale = if i % 2 == 0 { 1e3 } else { 1e6 };
            take(&PREPARING[i], &PREPARING_TAKEN[i]) as f64 / scale / frames
        });
        let [back_ms, back_mb] = [0, 1].map(|i| {
            take(&COPY_BACK[i], &COPY_BACK_TAKEN[i]) as f64 / [1e3, 1e6][i] / frames
        });
        let dropped = crate::draw::take_dropped() as f64 / frames;
        let indirect = crate::list::take_indirect() as f64 / frames;
        let left_out = crate::pipeline::take_left_out() as f64 / frames;
        let mesh_largest = MESH_GROUPS[0].swap(0, Ordering::Relaxed);
        let mesh_groups = MESH_GROUPS[1].swap(0, Ordering::Relaxed) as f64 / frames;
        let refused = BUDGET_NOTES[0].swap(0, Ordering::Relaxed) as f64 / frames;
        let biggest = BUDGET_NOTES[1].swap(0, Ordering::Relaxed);
        tracing::info!(
            "indirect mesh dispatches: the largest group count asked for {mesh_largest} (run: at most 65535), {mesh_groups:.0} groups asked per frame; {refused:.2} indirect records a frame ran empty for want of their list's budget (2^27), the largest cost of one {biggest} (0: under 2^22)"
        );
        crate::indirect::merge::line(frames);
        upq::line(frames);
        crate::shadow::exact_line(frames);
        crate::shadow::class_line(frames);
        crate::descriptor::sync_line(frames);
        late_line(frames);
        crate::queue::behind_line(frames);
        crate::streamline::line(frames);
        crate::resource::slot_evict_line();
        card_clock_line(frames, ms);
        crate::cardmeter::line(frames);
        two_queues::line(frames);
        #[cfg(feature = "diagnostics")]
        spans::line(frames);
        crate::shadow::back_line(frames);
        submit_split_line(frames);
        fresh_open_line(frames);
        crate::mesh_rest::line(frames);
        crate::heap_marks::line(frames);
        #[cfg(feature = "diagnostics")]
        split_line(frames);
        {
            let [passes, pieces, compares] = [0, 1, 2].map(|i| CARD_PASSES[i].swap(0, Ordering::Relaxed) as f64 / frames);
            let wc_left = crate::shadow::WC_LEFT.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames;
            let gpu_ro_left = crate::shadow::GPU_RO_LEFT.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames;
            if passes + compares + wc_left + gpu_ro_left > 0.0 {
                tracing::info!(
                    "our passes over copies in the card's memory per frame: {passes:.0} hash passes over {pieces:.0} pieces after \
                     ranges were sent up (LEILA_CARD_REHASH_RUNS=1 joins them: now {}), {compares:.0} compare passes; \
                     {wc_left:.1} MB declared written in write-combined memory left on the card (LEILA_WC_NO_BACK); \
                     {gpu_ro_left:.1} MB declared written in GPU-read-only memory clipped (LEILA_GPU_RO_SKIP)",
                    if rehash_runs() { "on" } else { "off" }
                );
            }
        }
        {
            let [own, asking, still, all] =
                [0, 1, 2, 3].map(|i| crate::texture::REFRESH_WAITS[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames);
            if all >= 1.0 {
                tracing::info!(
                    "texture refreshes per frame, all threads: {all:.1} ms, of them {own:.1} ms waiting for a texture another thread \
                     is refreshing, {asking:.1} ms asking the write watch and the guards, {still:.1} ms waiting for title memory to \
                     hold still (the runtime remapping it); the rest is reading, hashing and detiling"
                );
            }
            crate::texture::fill_ahead_line(frames);
            let [cpu_us, cpu_bytes, cpu_textures] =
                [0, 1, 2].map(|i| crate::texture::DETILED[i].swap(0, Ordering::Relaxed) as f64 / frames);
            let [card_textures, card_dispatches, card_bytes, card_us, card_made, card_refused] =
                std::array::from_fn::<f64, 6, _>(|i| crate::gpudetile::STATS[i].swap(0, Ordering::Relaxed) as f64 / frames);
            let modes: Vec<String> = crate::texture::BY_MODE
                .iter()
                .enumerate()
                .filter_map(|(mode, bytes)| {
                    let mb = bytes.swap(0, Ordering::Relaxed) as f64 / frames / 1e6;
                    (mb >= 0.05).then(|| format!("{} {mb:.1}", leila_formats::texture::Swizzle(mode as u32).name()))
                })
                .collect();
            if cpu_bytes + card_bytes > 0.0 {
                tracing::info!(
                    "texture detiling per frame: on the PC {:.2} ms for {:.1} MB ({cpu_textures:.1} textures); on the card \
                     (LEILA_GPU_DETILE={}) {card_textures:.1} textures in {card_dispatches:.0} dispatches, the PC copying \
                     {:.1} MB as laid out in {:.2} ms, {card_made:.1} stagings made for the card, {card_refused:.1} refused; \
                     MB by swizzle mode: {}",
                    cpu_us / 1e3,
                    cpu_bytes / 1e6,
                    std::env::var("LEILA_GPU_DETILE").unwrap_or_else(|_| "0".into()),
                    card_bytes / 1e6,
                    card_us / 1e3,
                    modes.join(", ")
                );
            }
            let [through, left, filled, short] =
                [0, 1, 2, 3].map(|i| crate::texture::UNLOCKED[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if through + left + filled > 0.0 {
                tracing::info!(
                    "texture refreshes that did not wait for title memory to hold still, per frame (LEILA_TEXTURE_NO_WAIT=1): \
                     {through:.1} read through the kernel, {left:.1} left for the next refresh (a page was not there), \
                     {filled:.1} first fillings from the pages there (LEILA_TEXTURE_FILL=0: left empty), {short:.1} of them \
                     with less than was mapped (looked at again)"
                );
            }
            let [read, waited] =
                [0, 1].map(|i| crate::texture::EXACT_UNLOCKED[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if read + waited > 0.0 {
                tracing::info!(
                    "exact texture refreshes (uploads before a bake) that found title memory being remapped, per frame: \
                     {read:.1} read whole through the kernel without waiting, {waited:.1} waited (a page was not there) \
                     (LEILA_EXACT_NO_WAIT=0: all wait)"
                );
            }
        }
        {
            let [copies, joined] = [0, 1].map(|i| COPIES_JOINED[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if copies > 0.0 {
                tracing::info!(
                    "title buffer copies recorded per frame: {copies:.0}, of them {joined:.0} continue the one before \
                     (LEILA_JOIN_COPIES=1 makes those one copy with it: now {})",
                    if join_copies() { "on" } else { "off" }
                );
            }
        }
        let picked = crate::draw::HEAP_BUFFER_PASSES.swap(0, Ordering::Relaxed) as f64 / frames;
        let picked_ms =
            crate::draw::HEAP_BUFFER_MICROS.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames;
        let [twin_to_depth, twin_to_colour] =
            [2, 3].map(|i| crate::resource::TWINS[i].swap(0, Ordering::Relaxed) as f64 / frames);
        let planes = crate::resource::PLANES[0].swap(0, Ordering::Relaxed) as f64 / frames;
        let card = crate::shadow::card_stats();
        #[cfg(feature = "diagnostics")]
        let slow = crate::watch::slow_asks();
        #[cfg(feature = "diagnostics")]
        let drops = crate::pipeline::take_drops();
        if self.logged.elapsed() >= std::time::Duration::from_secs(5) {
            self.logged = std::time::Instant::now();
            #[cfg(feature = "diagnostics")]
            self.each.line();
            crate::procmem::line();
            crate::cardledger::summary_line();
            crate::hwrt::report_line(frames);
            let table_slot_drops = crate::draw::take_table_slot_drops();
            let table_slot_frames = std::mem::take(&mut self.table_slot_frames);
            let table_slot_drops_per_frame = table_slot_drops as f64 / table_slot_frames as f64;
            tracing::info!(
                "placed texture views: {} writes of another view of the texture a slot showed (it kept the old view until the new was made)",
                crate::descriptor::host::KEPT_VIEWS.load(Ordering::Relaxed)
            );
            crate::texture::hoist::line();
            heap_order::line();
            crate::tiles::status();
            {
                let [queued, due, away, partly, oldest, again] =
                    [0, 1, 2, 3, 4, 5].map(|i| crate::draw::HEAP_TEXTURES_QUEUE[i].load(Ordering::Relaxed));
                let [same, parts, tails] =
                    [0, 1, 2].map(|i| crate::draw::HEAP_TEXTURES_PARTLY[i].load(Ordering::Relaxed));
                tracing::info!(
                    "textures picked by index, the queue: {queued} slots, {due} of them due (the oldest not uploaded yet written \
                     {oldest} frames ago), {away} waiting for their memory, {partly} uploaded in part, {again} uploaded whole and \
                     waiting to be looked at again; since the start: {} slots found uploaded already by \
                     the draws that read them through tables, {} writes of tables' slots (due some frames later), {} slots taken out \
                     as read through a table, {parts} uploads of textures not all mapped ({tails} of them without their first page), \
                     {same} looks that found no more mapped; {} slots made stale by a newer view of other memory there, \
                     {} ranges of memory mapped, unmapped or written under texture views ({} evicted from history), {} slots made due by them, \
                     {} made slots found unmapped and made null",
                    crate::draw::HEAP_TEXTURES_TABLED.load(Ordering::Relaxed),
                    crate::descriptor::host::TABLED_WRITES[0].load(Ordering::Relaxed),
                    crate::descriptor::host::TABLED_WRITES[1].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[0].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[1].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[2].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[3].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[4].load(Ordering::Relaxed)
                );
                if let Some([budget, used, blocks, buffers, targets, line, effective, filled]) =
                    crate::resource::room_terms(host().and_then(|h| h.video_memory()))
                {
                    let weighed = used.saturating_sub(blocks) + buffers + targets;
                    tracing::info!(
                        "the texture queue's room: {used} MB in use - {blocks} MB free in texture blocks + {buffers} MB kept for \
                         card copies of title buffers + {targets} MB kept for render targets = {weighed} MB against a line of \
                         {line} MB ({:.1} % of a budget of {budget} MB; {effective} MB after face headroom, {filled} MB in texture \
                         copies): {}",
                        line as f64 * 100.0 / budget.max(1) as f64,
                        if weighed < effective { "room" } else { "no room, new textures wait" }
                    );
                    {
                        let s = crate::resource::SMALL_COUNTS.each_ref().map(|n| n.load(Ordering::Relaxed));
                        let w = crate::resource::SMALL_WHY.each_ref().map(|n| n.load(Ordering::Relaxed));
                        let v = crate::resource::SMALL_NO_VIEW.each_ref().map(|n| n.load(Ordering::Relaxed));
                        if s[0] > 0 || w.iter().any(|&n| n > 0) {
                            tracing::info!(
                                "textures made from their small levels for want of room (LEILA_SMALL_WHEN_FULL), since the \
                                 start: {}, grown to their levels since {}, gone before they grew {}; waiting to grow now {}; \
                                 not made small: switch off {}, not filled by the title {}, not placed {}, an alias {}, refused \
                                 {}, no smaller level {}, the pass's count reached {}, the card past 97 % {}, no texture view {} \
                                 (none {}, of a buffer {}, unordered {}, other {}); shown from the host copy they had {}; made \
                                 whole, small whole {}",
                                s[0],
                                s[1],
                                s[2],
                                crate::resource::small_waiting(),
                                w[0],
                                w[1],
                                w[2],
                                w[3],
                                w[5],
                                w[6],
                                w[7],
                                w[8],
                                w[9],
                                v[0],
                                v[1],
                                v[2],
                                v[3],
                                w[4],
                                crate::resource::SMALL_COUNTS_WHOLE.load(Ordering::Relaxed)
                            );
                        }
                    }
                }
                let first_full = crate::draw::HEAP_TEXTURES_FIRST_FULL.swap(0, Ordering::Relaxed);
                let [allow, explicit, no_memory, allowance_off, filled, whole] =
                    crate::resource::first_upload_reasons();
                tracing::info!(
                    "first host textures admitted just over the room line in the last 5 seconds: {first_full}; \
                     first-upload room decisions: {allow} allowed, {explicit} refused by an explicit byte limit, {no_memory} without memory info, \
                     {allowance_off} with the allowance off, {filled} at the texture-copy ceiling, {whole} at the whole-card budget"
                );
                let [looks, mapped, same, staged, all, made, views] =
                    [0, 1, 2, 3, 4, 5, 6].map(|i| crate::draw::HEAP_TEXTURE_NANOS[i].swap(0, Ordering::Relaxed) / 1_000_000);
                let rest = all.saturating_sub(looks + mapped + same + staged + made + views);
                let parts = crate::draw::HEAP_TEXTURE_REST.each_ref().map(|n| n.swap(0, Ordering::Relaxed) / 1_000_000);
                let waits = crate::descriptor::LOCK_WAITS.each_ref().map(|n| n.swap(0, Ordering::Relaxed) / 1_000_000);
                let passes = crate::draw::HEAP_TEXTURE_PASSES.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                let slots = crate::draw::HEAP_TEXTURE_SLOTS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                if all > 0 {
                    tracing::info!(
                        "the pass over textures picked by index, in the last 5 seconds: {all} ms in all, of them {looks} ms looking \
                         again at slots uploaded whole, {mapped} ms asking what of a texture's memory is mapped, {same} ms asking \
                         whether a host copy holds what memory holds, {made} ms making host copies (creation and residency), \
                         {views} ms making the slots' views, {staged} ms staging uploads, {} ms the rest; uploaded since the start: \
                         {} textures, {} MB",
                        all.saturating_sub(looks + mapped + same + staged + made + views),
                        crate::draw::HEAP_TEXTURES.load(Ordering::Relaxed),
                        crate::draw::HEAP_TEXTURE_BYTES.load(Ordering::Relaxed) >> 20
                    );
                }
                let served = std::array::from_fn::<u64, 6, _>(|i| {
                    take(&crate::descriptor::host::SERVED[i], &crate::descriptor::host::SERVED_TAKEN[i])
                });
                if served[0] + served[3] > 0 {
                    tracing::info!(
                        "textures picked by index served for the first time in the last 5 seconds: {} at their first look, \
                         {:.1} frames after they were due ({} at most: the pass's own lateness), {} after their memory was \
                         found not there, {:.1} frames after their write ({} at most)",
                        served[0],
                        served[1] as f64 / served[0].max(1) as f64,
                        served[2],
                        served[3],
                        served[4] as f64 / served[3].max(1) as f64,
                        served[5]
                    );
                }
                if all > 0 || parts[7] > 0 {
                    let [queue, records, prints, ahead, shown, whole, checks, before] = parts;
                    let [n_frame, n_early, n_bake, t_frame, t_early, t_bake, at_time, at_bytes] = passes;
                    tracing::info!(
                        "the pass over textures picked by index, its rest in the last 5 seconds: {queue} ms telling the queue \
                         what came of each slot, {records} ms reading the slots' records, {prints} ms fingerprints after uploads \
                         and looks that found the host copy the same, {ahead} ms handing first uploads to the copy queue ahead, \
                         {shown} ms slots shown after their upload, flipped or made at once, {whole} ms asking whether a staged \
                         texture's memory is all there, {checks} ms other checks, {} ms not told apart; waited for locks: the \
                         queue's {} ms by the pass ({} ms by other threads), the views' {} ms by the pass ({} ms by other threads); \
                         {before} ms before the passes' loops (not in the line above); passes: {n_frame} the frame's ({} ms), \
                         {n_early} early ({} ms), {n_bake} before bakes ({} ms), {at_time} stopped at their time, {at_bytes} at their \
                         bytes; slots taken {}: {} looked at again and unchanged, {} memory not there, {} no more of it there, \
                         {} nothing to bring up to date, {} held back for room, {} the same as their host copy, {} uploaded \
                         ahead, {} uploaded in the pass's list, {} read through tables",
                        rest.saturating_sub(queue + records + prints + ahead + shown + whole + checks),
                        waits[0],
                        waits[1],
                        waits[2],
                        waits[3],
                        t_frame / 1_000_000,
                        t_early / 1_000_000,
                        t_bake / 1_000_000,
                        slots[0],
                        slots[1],
                        slots[2],
                        slots[3],
                        slots[4],
                        slots[5],
                        slots[6],
                        slots[7],
                        slots[8],
                        slots[9],
                    );
                }
                if crate::texture::claim::on() {
                    tracing::info!(
                        "slots of textures picked by index passed over in the last 5 seconds as another run of the pass                          worked on them (LEILA_TEX_PASS_CLAIM=1): {}",
                        crate::texture::claim::PASSED.swap(0, Ordering::Relaxed)
                    );
                }
                let shown = crate::draw::HEAP_TEXTURE_SHOWN.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                let nothing = crate::draw::HEAP_TEXTURE_NOTHING.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                let ahead_of = crate::draw::HEAP_TEXTURE_BEFORE.each_ref().map(|n| n.swap(0, Ordering::Relaxed) / 1_000_000);
                if all > 0 || parts[7] > 0 {
                    let [made_ns, after_ns, flipped_ns, made, after, flipped] = shown;
                    let [due_by_memory, remade, due_list] = ahead_of;
                    tracing::info!(
                        "the pass over textures picked by index, its parts in the last 5 seconds: slots shown: {} ms made at \
                         once ({made}), {} ms shown after their upload ({after}), {} ms flipped ({flipped}); nothing to bring \
                         up to date: {} views of textures the host writes, {} without a texture, {} the host's own texture, {} of \
                         them made at once; before the loops: {due_by_memory} ms making slots due, {remade} ms views made again \
                         and slots flipped, {due_list} ms taking the slots due, {} ms the rest",
                        made_ns / 1_000_000,
                        after_ns / 1_000_000,
                        flipped_ns / 1_000_000,
                        nothing[0],
                        nothing[1],
                        nothing[2],
                        nothing[3],
                        parts[7].saturating_sub(due_by_memory + remade + due_list),
                    );
                }
                if crate::descriptor::host::show_new_later() {
                    tracing::info!(
                        "slots of textures made while lists sent before them ran, shown once those had run \
                         (LEILA_SHOW_NEW_LATER=1), since the start: {}",
                        crate::descriptor::host::NEW_LATER.load(Ordering::Relaxed)
                    );
                }
                let lock = crate::descriptor::QUEUE_LOCK.each_ref().map(|row| row.each_ref().map(|n| n.swap(0, Ordering::Relaxed)));
                let [taken, waited, held, skipped] = lock;
                if taken.iter().sum::<u64>() + skipped.iter().sum::<u64>() > 0 {
                    let ms = |ns: u64| ns / 1_000_000;
                    tracing::info!(
                        "the texture queue's lock in the last 5 seconds: taken {} times ({} by the pass asking of or telling of a \
                         slot, {} taking the slots due, {} making slots due, {} noting a slot's record, {} by table reads, {} for \
                         stale views, {} else); waited for {} ms ({}, {}, {}, {}, {}, {}, {} ms by the same places); held {} ms \
                         taking the slots due, {} ms making slots due, {} ms for stale views; not taken {} times, as nothing would \
                         have changed ({} noting a slot's record, {} by table reads, {} for stale views); since the start, {} slots \
                         taken out by a table read after the first of their frame (LEILA_TABLED_REREAD=1), {} records of textures \
                         the host writes left out of the queue (LEILA_QUEUE_HOST_TEXTURES=0)",
                        taken.iter().sum::<u64>(),
                        taken[0],
                        taken[1],
                        taken[2],
                        taken[3],
                        taken[4],
                        taken[5],
                        taken[6],
                        ms(waited.iter().sum::<u64>()),
                        ms(waited[0]),
                        ms(waited[1]),
                        ms(waited[2]),
                        ms(waited[3]),
                        ms(waited[4]),
                        ms(waited[5]),
                        ms(waited[6]),
                        ms(held[1]),
                        ms(held[2]),
                        ms(held[5]),
                        skipped.iter().sum::<u64>(),
                        skipped[3],
                        skipped[4],
                        skipped[5],
                        crate::descriptor::host::TABLED_WRITES[2].load(Ordering::Relaxed),
                        crate::descriptor::host::HOST_TEXTURES_LEFT_OUT.load(Ordering::Relaxed),
                    );
                }
            }
            if crate::resource::held_only() {
                let [copies, bytes, grown, whole] = [0, 1, 2, 3].map(|i| crate::resource::HELD[i].load(Ordering::Relaxed));
                let [flipped, missed] = [0, 1].map(|i| crate::descriptor::host::FLIPPED[i].load(Ordering::Relaxed));
                tracing::info!(
                    "textures from the first level viewed (LEILA_HELD_LEVELS=0: whole), since the start: {copies} host copies of the \
                     levels viewed alone ({} MB on the card, {} MB of title memory whole), {grown} replaced by one with more levels, \
                     {flipped} slots made from their new view after its upload had run ({missed} written again first); {} uploads left \
                     out as the host copy held those bytes (LEILA_TEXTURE_SAME=0: made); {} MB of texture blocks free; \
                     {} looks for textures to let go, {:.2} ms each, the longest {:.1}",
                    bytes >> 20,
                    whole >> 20,
                    crate::draw::HEAP_TEXTURES_SAME.load(Ordering::Relaxed),
                    crate::pool::texture_room() >> 20,
                    crate::resource::SWEPT_US[0].load(Ordering::Relaxed),
                    crate::resource::SWEPT_US[1].load(Ordering::Relaxed) as f64
                        / 1e3
                        / crate::resource::SWEPT_US[0].load(Ordering::Relaxed).max(1) as f64,
                    crate::resource::SWEPT_US[2].load(Ordering::Relaxed) as f64 / 1e3
                );
            }
            if crate::resource::slot_evict_on() {
                let e = crate::resource::SLOT_EVICT.each_ref().map(|a| a.load(Ordering::Relaxed));
                let s = crate::resource::SLOT_STATE.each_ref().map(|a| a.load(Ordering::Relaxed));
                tracing::info!(
                    "textures let go with their slots under pressure (LEILA_SLOT_EVICT), since the start: {} textures ({} MB), \
                     {} slots put back to waiting, {} made again ({} of them within 2 s, away {:.1} s on average), {} given up \
                     as a draw used them meanwhile; the last look: {}, of {} idle-looking textures {} kept as a table showed \
                     them lately and {} not to be taken (a slot shaders pick by index shows them)",
                    e[0],
                    e[1] >> 20,
                    e[2],
                    e[3],
                    e[4],
                    e[5] as f64 / 10.0 / e[3].max(1) as f64,
                    e[6],
                    if s[0] != 0 { "evicting" } else { "not evicting" },
                    s[3],
                    s[1],
                    s[2]
                );
            }
            {
                let mode = crate::watch::page_writes();
                let [writes, bytes, guarded, plain] = [0, 1, 2, 3].map(|i| crate::watch::WRITTEN[i].load(Ordering::Relaxed));
                let [kept, dropped, slots, uploaded] =
                    [0, 1, 2, 3].map(|i| crate::descriptor::host::PAGE_WRITES[i].load(Ordering::Relaxed));
                tracing::info!(
                    "writes behind the guards, since the start: {writes} DirectStorage writes into physical pages at addresses the                      title had mapped ({} MB); {guarded} guarded 64 KiB blocks of host copies lay under them ({}); {plain} reads to                      plain addresses finished ({}); {kept} ranges under texture views kept for the texture pass ({dropped} dropped);                      {slots} slots of placed textures held their bytes, {uploaded} of them uploaded before the write ({})                      (LEILA_PAGE_WRITES: unset or guards opens the guarded blocks, 0 counts only, 1, slots, all)",
                    bytes >> 20,
                    if mode & 1 != 0 { "opened, taken again" } else { "left as they were" },
                    if mode & 4 != 0 { "told as well" } else { "counted only" },
                    if mode & 2 != 0 { "made due again" } else { "left as they were" }
                );
            }
            #[cfg(feature = "diagnostics")]
            tracing::info!(
                "write-watch askings of a millisecond or more: {:.1} a frame, {:.1} ms a frame; the longest asking {:.1} ms",
                slow[0] as f64 / frames,
                slow[1] as f64 / 1e3 / frames,
                slow[2] as f64 / 1e3
            );
            if crate::shadow::cards() {
                let per_frame = |i: usize| card[i] as f64 / frames;
                tracing::info!(
                    "host copies in the card's memory: {} copies {} MB, their bytes from before {} MB, second sides \
                     in the PC's memory {} MB; per frame: \
                     {:.1} MB sent up in {:.0} ranges, {:.0} pieces compared on the card, {:.0} of them fetched \
                     ({:.1} MB) with {:.1} more waits for the card ({:.1} ms)",
                    card[7],
                    card[8] >> 20,
                    card[9] >> 20,
                    card[10] >> 20,
                    per_frame(0) / 1e6,
                    per_frame(1),
                    per_frame(2),
                    per_frame(3),
                    per_frame(4) / 1e6,
                    per_frame(5),
                    per_frame(6) / 1e3
                );
            }
            crate::shadow::mirror_line();
            {
                let [looks, look_bytes, kept] =
                    [0, 1, 2].map(|i| crate::shadow::MEMO_SAVED[i].swap(0, Ordering::Relaxed) as f64 / frames);
                if looks != 0.0 || kept != 0.0 {
                    tracing::info!(
                        "ranges of copies known as taken whole by the memo alone, per frame (LEILA_RANGE_MEMO=0: \
                         the last and the longest only): {looks:.0} refreshes found to copy nothing ({:.1} MB not read \
                         again), {:.1} MB more left out of refreshes that copied",
                        look_bytes / 1e6,
                        kept / 1e6
                    );
                }
            }
            let [raw_srv, raw_uav] = crate::descriptor::host::raw_view_counts();
            tracing::info!(
                "{fps:.1} fps, {ms:.1} ms/frame ({cpu:.1} preparing: copies {copy_ms:.1} ms \
                 {copy_mb:.1} MB, textures {texture_ms:.1} ms {texture_mb:.1} MB; {gpu:.1} on the \
                 GPU; {back_ms:.1} copying back {back_mb:.1} MB), {draws:.0} draws/frame, \
                 dropped {dropped:.0} draws or dispatches ({making} being made) and \
                 {indirect:.0} indirect ({left_out:.0} of all these left out on purpose: \
                 ray-tracing passes without the structure builder); heap buffers {picked:.1} passes {picked_ms:.1} ms;                  texture slots written so far: {placed} placed, {objects} of objects; \
                 textures picked by index: {picked_textures} uploaded so far ({picked_mb} MB), \
                 {picked_waiting} waiting, {picked_away} passed over unmapped; depth textures with                  unordered access: {du0} made, bound as depth {du1}x, cleared as depth {du2}x,                  unordered views refused {du3}x; buffer views left null as the host would refuse them: {refused}; \
                 raw view clamp (past end, shortened, sub-dword, unaligned) since start: SRV {raw_srv:?}, UAV {raw_uav:?}; \
                 binds dropped for lack of contiguous slots for fresh descriptor tables: {table_slot_drops_per_frame:.2}/frame \
                 ({table_slot_drops} direct and indirect in this interval)",
                picked_textures = crate::draw::HEAP_TEXTURES.load(Ordering::Relaxed),
                picked_mb = crate::draw::HEAP_TEXTURE_BYTES.load(Ordering::Relaxed) >> 20,
                picked_waiting = crate::draw::HEAP_TEXTURES_WAITING.load(Ordering::Relaxed),
                picked_away = crate::draw::HEAP_TEXTURES_AWAY.load(Ordering::Relaxed),
                du0 = crate::resource::DEPTH_UNORDERED[0].load(Ordering::Relaxed),
                du1 = crate::resource::DEPTH_UNORDERED[1].load(Ordering::Relaxed),
                du2 = crate::resource::DEPTH_UNORDERED[2].load(Ordering::Relaxed),
                du3 = crate::resource::DEPTH_UNORDERED[3].load(Ordering::Relaxed),
                refused = format!(
                    "{} ({} copies made of views off their buffer's elements); depth twins: {} alive, {} depth textures left without one; twin copies per frame: {twin_to_depth:.1} into depth textures, {twin_to_colour:.1} into twins; depth planes: {planes:.1} drawn from their twins per frame, {} times not given back to a twin, {} times used before the pass",
                    crate::descriptor::host::REFUSED_VIEWS.load(Ordering::Relaxed),
                    crate::shadow::OWN_MADE.load(Ordering::Relaxed),
                    crate::resource::TWINS[0].load(Ordering::Relaxed),
                    crate::resource::TWINS[1].load(Ordering::Relaxed),
                    crate::resource::PLANES[1].load(Ordering::Relaxed),
                    crate::resource::PLANES[2].load(Ordering::Relaxed)
                ),
                making = crate::pipeline::making(),
                placed = crate::descriptor::host::PLACED_TEXTURE_SLOTS.load(Ordering::Relaxed),
                objects = crate::descriptor::host::OBJECT_TEXTURE_SLOTS.load(Ordering::Relaxed)
            );
            let (defrag_dispatches, defrag_groups, defrag_indirect) = crate::draw::defrag_counts();
            if defrag_dispatches > 0 || defrag_indirect > 0 {
                tracing::info!(
                    dispatches = defrag_dispatches,
                    groups = defrag_groups,
                    indirect = defrag_indirect,
                    sites = leila_shader::emit::defrag_meet_sites(),
                    lds_reads = leila_shader::emit::defrag_lds_sites().0,
                    lds_writes = leila_shader::emit::defrag_lds_sites().1,
                    "CS_DefragHeap_ComputeRelocations since start"
                );
            }
            #[cfg(feature = "diagnostics")]
            {
                let put = [0, 1, 2, 3].map(|i| crate::shadow::PUT[i].swap(0, Ordering::Relaxed) as f64 / frames);
                tracing::info!(
                    "what shaders wrote put into title memory per frame (LEILA_EXACT_BACK): {:.0} pieces in {:.0} writes, {:.1} MB; {:.0} pieces joined over gaps",
                    put[0],
                    put[1],
                    put[2] / 1e6,
                    put[3]
                );
                traffic::line(self.copy_stats_frames as f64);
                crate::copystat::log(std::mem::take(&mut self.copy_stats_frames) as f64);
                for (why, n) in drops.iter().take(40) {
                    tracing::info!(
                        "dropped {:.1}/frame without a host pipeline: {why}",
                        *n as f64 / frames
                    );
                }
            }
        }
        let shown = fps * f64::from(crate::streamline::shown_per_frame().max(1));
        let text = format!("Leila  |  {shown:.0} FPS  |  {ms:.1} MS");
        let mut text: Vec<u16> = text.encode_utf16().collect();
        text.push(0);
        static PENDING: Mutex<Option<(usize, Vec<u16>)>> = Mutex::new(None);
        static SETTER: std::sync::Once = std::sync::Once::new();
        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some((hwnd.0 as usize, text));
        SETTER.call_once(|| {
            let _ = std::thread::Builder::new()
                .name("leila-caption".into())
                .spawn(|| {
                    loop {
                        let next = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
                        match next {
                            Some((hwnd, text)) => unsafe {
                                let _ = SetWindowTextW(HWND(hwnd as *mut _), PCWSTR(text.as_ptr()));
                            },
                            None => std::thread::sleep(std::time::Duration::from_millis(100)),
                        }
                    }
                });
        });
    }
}

impl Host {
    #[allow(dead_code)]
    pub(crate) fn present(&self, texture: &ID3D12Resource, state: u32, frame: u64) -> Option<bool> {
        self.present_planes(texture, state, None, frame, false)
    }

    pub(crate) fn present_planes(
        &self,
        texture: &ID3D12Resource,
        state: u32,
        overlay: Option<(&ID3D12Resource, u32)>,
        frame: u64,
        video: bool,
    ) -> Option<bool> {
        self.present_placed(texture, state, overlay, [crate::compose::Placement::WHOLE; 2], frame, video)
    }

    pub(crate) fn present_placed(
        &self,
        texture: &ID3D12Resource,
        state: u32,
        overlay: Option<(&ID3D12Resource, u32)>,
        placement: [crate::compose::Placement; 2],
        frame: u64,
        video: bool,
    ) -> Option<bool> {
        let desc = unsafe { texture.GetDesc() };
        let base_view = crate::compose::view(&desc);
        let over = overlay.and_then(|(over, over_state)| {
            let over_desc = unsafe { over.GetDesc() };
            Some((over, D3D12_RESOURCE_STATES(over_state as i32), crate::compose::view(&over_desc)?))
        });
        let planes = match (base_view, over) {
            (Some(base_fmt), Some(over)) => Some((base_fmt, Some(over))),
            (Some(base_fmt), None) if !placement[0].is_whole(desc.Width, desc.Height) => Some((base_fmt, None)),
            _ => None,
        };
        let single = (planes.is_none() && swap_format(desc.Format).is_none())
            .then(|| crate::compose::view(&desc))
            .flatten();
        let format = swap_format(desc.Format)
            .or((planes.is_some() || single.is_some()).then_some(DXGI_FORMAT_R16G16B16A16_FLOAT));
        let Some(format) = format else {
            tracing::warn!(format = desc.Format.0, "cannot present this format");
            return None;
        };
        let (width, height) = (desc.Width as u32, desc.Height);
        wait_sent();
        let mut presentation = self.presenter.lock().unwrap_or_else(|e| e.into_inner());
        let Presentation { presenter, retry } = &mut *presentation;
        if presenter.is_none() {
            *presenter = match retry.attempt(Instant::now(), || self.presenter(width, height, format))? {
                Ok(p) => Some(p),
                Err(e) => {
                    tracing::warn!(error = %e, width, height, format = format.0, "no swap chain");
                    return None;
                }
            };
        }
        let state_u32 = state;
        let p = presenter.as_mut()?;
        if let Some(held) = p.pace.take(true) {
            p.show(held, None, None);
        }
        if present_aside::on() && present_aside::wait() {
            p.presents_tearing = false;
        }
        if planes.is_some() && p.composer.as_ref().is_none_or(|c| c.format() != format) {
            let made = if composer_aside_on() {
                let Some(made) = composer_aside(format) else {
                    drop(presentation);
                    return self.present_planes(texture, state_u32, None, frame, video);
                };
                made
            } else {
                crate::compose::Composer::new(self, format).map_err(|e| e.to_string())
            };
            match made {
                Ok(c) => p.composer = Some(c),
                Err(e) => {
                    tracing::warn!(error = %e, "two-plane composer not made; showing base plane only");
                    drop(presentation);
                    return self.present_planes(texture, state_u32, None, frame, video);
                }
            }
        }
        let buffers = swap_buffers_for(swap_buffers_switch(), crate::streamline::fsr::live_swap_chain(), crate::streamline::framegen_asked());
        if (p.width, p.height, p.format, p.buffers) != (width, height, format, buffers) {
            settle_now(WHY_SYNC);
            crate::streamline::resizing();
            crate::streamline::fsr::resizing();
            let resized = retry.attempt(Instant::now(), || {
                unsafe {
                    p.swap_chain
                        .ResizeBuffers(buffers, width, height, format, chain_flags(p.tearing))
                }
            })?;
            match resized {
                Ok(()) => {
                    if p.format != format {
                        p.composer = None;
                        hdr::reset(&mut p.color_space);
                    }
                    (p.width, p.height, p.format, p.buffers) = (width, height, format, buffers);
                    SWAP_BUFFERS_NOW.store(buffers, Ordering::Relaxed);
                    crate::cardledger::swap_chain(&self.device, width, height, format, buffers);
                    tracing::info!(
                        width,
                        height,
                        format = format.0,
                        frame,
                        "the swap chain's buffers were made again for another size or format"
                    );
                    self.log_video_memory("right after the swap chain's buffers were made again");
                }
                Err(e) => {
                    tracing::warn!(error = %e, width, height, "swap chain not resized");
                    return None;
                }
            }
        }
        hdr::show_color_space(&p.swap_chain, &mut p.color_space, format, frame);
        if planes.is_some() && p.composer.is_none() {
            match crate::compose::Composer::new(self, format) {
                Ok(c) => p.composer = Some(c),
                Err(e) => {
                    tracing::warn!(error = %e, "two-plane composer not made after resize; showing base plane only");
                    drop(presentation);
                    return self.present_planes(texture, state_u32, None, frame, video);
                }
            }
        }
        if single.is_some() && p.single.is_none() {
            match crate::compose::Composer::single(self, format) {
                Ok(c) => p.single = Some(c),
                Err(e) => {
                    tracing::warn!(error = %e, format = desc.Format.0, "cannot present this format without the compositor");
                    return None;
                }
            }
        }
        let state = D3D12_RESOURCE_STATES(state_u32 as i32);
        unsafe {
            let back = match p.own.as_mut() {
                Some(own) => own.stand_in(&self.device, width, height, format)?,
                None => {
                    let index = p.swap_chain.GetCurrentBackBufferIndex();
                    let Ok(back) = p.swap_chain.GetBuffer::<ID3D12Resource>(index) else {
                        return None;
                    };
                    back
                }
            };
            #[cfg(feature = "diagnostics")]
            let read_now = (crate::capture::wanted(frame) && !crate::capture::ahead()) || crate::capture::listed(frame);
            #[cfg(not(feature = "diagnostics"))]
            let read_now = false;
            #[cfg(test)]
            let read_now = read_now || present_seen::wanted();
            let shot = crate::screenshot::take();
            let read_now = read_now || shot.is_some();
            let slot = if late_free_present() && !read_now {
                let finished = FINISHED.load(Ordering::Acquire);
                p.ahead.iter().position(|(_, flown)| *flown <= finished).or_else(|| {
                    let list = self.new_list().ok()?;
                    list.close();
                    p.ahead.push((list, 0));
                    Some(p.ahead.len() - 1)
                })
            } else {
                None
            };
            let copy = match slot {
                Some(i) => &p.ahead[i].0,
                None => &p.copy,
            };
            copy.reset();
            copy.keep(texture);
            let list = &copy.list;
            let sharpened = match planes {
                Some((_, Some(_))) if p.composer.is_some() => crate::sharpen::at_present(self, copy, texture, state, video),
                _ => None,
            };
            let (scene, scene_state) = sharpened.as_ref().map_or((texture, state), |(t, s)| (t, *s));
            let composed = if let Some((base_fmt, over)) = planes {
                if let Some((over, ..)) = over {
                    copy.keep(over);
                }
                if let Some(composer) = p.composer.as_mut() {
                    let mut pre = Vec::with_capacity(3);
                    if scene_state != D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE {
                        pre.push(transition(scene, scene_state, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE));
                    }
                    if let Some((over, over_state, _)) = over
                        && over_state != D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
                    {
                        pre.push(transition(over, over_state, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE));
                    }
                    pre.push(transition(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET));
                    crate::barstat::rb(list, &pre);
                    let compose_slot = slot.map_or(0, |i| i + 1);
                    if let Err(err) = composer.record(
                        self,
                        compose_slot,
                        list,
                        (scene, base_fmt, placement[0]),
                        over.map(|(over, _, over_fmt)| (over, over_fmt, placement[1])),
                        &back,
                        (width, height),
                    ) {
                        copy.close();
                        drop(back);
                        drop(presentation);
                        tracing::warn!(%err, "could not record display composite; presenting the base plane");
                        return self.present_planes(texture, state_u32, None, frame, video);
                    }
                    static ONCE: [std::sync::atomic::AtomicBool; 2] = [const { std::sync::atomic::AtomicBool::new(false) }; 2];
                    if !ONCE[usize::from(over.is_none())].swap(true, Ordering::Relaxed) {
                        tracing::info!(
                            frame,
                            width,
                            height,
                            base_format = base_fmt.0,
                            overlay_format = over.map(|(_, _, f)| f.0),
                            ?placement,
                            "display output: compositing the planes (an overlay, or part of a plane or a place on the screen)"
                        );
                    }
                    let mut post = Vec::with_capacity(3);
                    if scene_state != D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE {
                        post.push(transition(scene, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, scene_state));
                    }
                    if let Some((over, over_state, _)) = over
                        && over_state != D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
                    {
                        post.push(transition(over, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, over_state));
                    }
                    post.push(transition(
                        &back,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    ));
                    crate::barstat::rb(list, &post);
                    true
                } else {
                    false
                }
            } else if let (Some(view), Some(composer)) = (single, p.single.as_mut()) {
                let mut pre = Vec::with_capacity(2);
                if state != D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE {
                    pre.push(transition(texture, state, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE));
                }
                pre.push(transition(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET));
                list.ResourceBarrier(&pre);
                if let Err(err) = composer.record(
                    self,
                    slot.map_or(0, |i| i + 1),
                    list,
                    (texture, view, crate::compose::Placement::WHOLE),
                    None,
                    &back,
                    (width, height),
                ) {
                    copy.close();
                    tracing::warn!(%err, format = desc.Format.0, "could not record the single-plane draw; frame not shown");
                    return None;
                }
                let mut post = Vec::with_capacity(2);
                if state != D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE {
                    post.push(transition(texture, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, state));
                }
                post.push(transition(&back, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST));
                list.ResourceBarrier(&post);
                true
            } else {
                false
            };
            if !composed {
                let mut pre = Vec::with_capacity(2);
                if state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                    pre.push(transition(texture, state, D3D12_RESOURCE_STATE_COPY_SOURCE));
                }
                pre.push(transition(
                    &back,
                    D3D12_RESOURCE_STATE_PRESENT,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                ));
                crate::barstat::rb(list, &pre);
                { let _m = crate::marks::copy(list, "ours: present placed"); list.CopyResource(&back, texture); }
            }
            #[cfg(feature = "diagnostics")]
            let capture = read_now
                .then(|| {
                    if composed {
                        crate::barstat::rb(list, &[transition(
                            &back,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                        )]);
                        let res = crate::capture::read_back(&self.device, list, &back);
                        crate::barstat::rb(list, &[transition(
                            &back,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )]);
                        res
                    } else {
                        crate::capture::read_back(&self.device, list, texture)
                    }
                })
                .flatten();
            let shot = shot.and_then(|path| {
                let read = if composed {
                    list.ResourceBarrier(&[transition(
                        &back,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                    let read = crate::screenshot::read_back(&self.device, list, &back, 0);
                    list.ResourceBarrier(&[transition(
                        &back,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                    read
                } else {
                    crate::screenshot::read_back(&self.device, list, texture, 0)
                };
                if read.is_none() {
                    tracing::warn!("screenshot not taken: no read-back buffer");
                }
                read.map(|(buffer, footprint)| (path, buffer, footprint))
            });
            #[cfg(feature = "diagnostics")]
            let probe = if slot.is_some() || composed {
                None
            } else {
                crate::capture::probe(&self.device, list, texture)
            };
            #[cfg(feature = "diagnostics")]
            let watched = if composed {
                None
            } else {
                crate::popwatch::take(&self.device, list, texture)
            };
            #[cfg(test)]
            present_seen::read(&self.device, list, &back);
            #[cfg(feature = "diagnostics")]
            let flicker_slot = p.flicker.as_mut().and_then(|d| d.record(self, list, &back, format, (width, height), frame));
            p.splash.draw(self, copy, &back, (width, height), format);
            p.panel.draw(self, copy, &back, (width, height), format);
            p.notice.draw(self, copy, &back, (width, height), format);
            p.low_commit.check();
            p.menu.draw(self, copy, &back, (width, height), format);
            p.leila.draw(self, copy, &back, (width, height), format);
            #[cfg(not(feature = "diagnostics"))]
            let _ = frame;
            if composed {
                crate::barstat::rb(list, &[transition(
                    &back,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_PRESENT,
                )]);
            } else {
                let mut post = Vec::with_capacity(2);
                if state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                    post.push(transition(texture, D3D12_RESOURCE_STATE_COPY_SOURCE, state));
                }
                post.push(transition(
                    &back,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_PRESENT,
                ));
                crate::barstat::rb(list, &post);
            }
            let sampled_copied = crate::sampled::on_present(self, list, frame);
            let defrag_copied = crate::resource::tex_defrag_on_present(self, list, frame);
            crate::streamline::fsr::before_present(
                &self.device,
                &p.swap_chain,
                list,
                [width, height],
                format,
                (scene, scene_state.0 as u32),
                composed && overlay.is_some(),
                video,
            );
            copy.close();
            let flown = match slot {
                Some(i) => {
                    let flown = self.execute_own(copy);
                    p.ahead[i].1 = flown;
                    flown
                }
                None => {
                    self.execute(&[copy]);
                    0
                }
            };
            if sampled_copied {
                crate::sampled::sent(flown, frame);
            }
            if defrag_copied {
                crate::resource::tex_defrag_sent(flown);
            }
            #[cfg(feature = "diagnostics")]
            if let Some(taken) = watched {
                crate::popwatch::sent(taken, flown, frame);
            }
            #[cfg(feature = "diagnostics")]
            if let (Some(detector), Some(slot)) = (p.flicker.as_mut(), flicker_slot) {
                detector.sent(slot, flown);
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = flown;
            if let Some((path, buffer, footprint)) = shot {
                crate::screenshot::save(path, &buffer, &footprint);
            }
            #[cfg(feature = "diagnostics")]
            if let Some((buffer, footprint)) = capture {
                if slot.is_some() {
                    crate::capture::save_after(frame, buffer, footprint, flown);
                } else {
                    crate::capture::save_read_back(frame, &buffer, &footprint);
                }
            }
            #[cfg(any(feature = "diagnostics", feature = "record"))]
            crate::replay::record::present(texture, state);
            let showing = crate::timeline::span("the host's Present");
            #[cfg(all(windows, feature = "diagnostics"))]
            crate::timeline::title_thread();
            let presenting = crate::streamline::present_begins(
                frame,
                crate::streamline::Planes {
                    base: (scene, scene_state.0 as u32),
                    overlay: overlay.filter(|_| composed),
                    size: [width, height],
                },
                video,
            );
            let now = Instant::now();
            let due = p.pace.ready(now).filter(|_| {
                pace::on()
                    && presenting.is_none()
                    && p.own.is_none()
                    && !present_aside::on()
                    && !crate::streamline::swap_chain_proxied()
                    && !crate::streamline::fsr::live_swap_chain()
            });
            match due {
                Some(due) if pace::wake_at(due) => p.pace.hold(frame, due, now),
                _ => p.show(frame, presenting, Some((&self.queue, &back))),
            }
            showing.end();
            #[cfg(feature = "diagnostics")]
            let black = probe.is_some_and(|b| crate::capture::black(&b));
            crate::sampled::wake_pending();
            #[cfg(feature = "diagnostics")]
            return Some(black);
            #[cfg(not(feature = "diagnostics"))]
            Some(false)
        }
    }

    fn show_held(&self) -> Option<Instant> {
        let mut presentation = self.presenter.lock().unwrap_or_else(|e| e.into_inner());
        let p = presentation.presenter.as_mut()?;
        let (_, due) = p.pace.held?;
        if Instant::now() < due {
            return Some(due);
        }
        if let Some(frame) = p.pace.take(false) {
            p.show(frame, None, None);
        }
        None
    }

    pub(crate) fn drop_presenter(&self) {
        settle_now(WHY_SYNC);
        if present_aside::on() {
            present_aside::wait();
        }
        *self.presenter.lock().unwrap_or_else(|e| e.into_inner()) = Presentation::default();
    }

    pub(crate) fn present_counts(&self) -> Option<(u32, Option<(u32, u32)>)> {
        let presentation = self.presenter.lock().unwrap_or_else(|e| e.into_inner());
        let p = presentation.presenter.as_ref()?;
        unsafe {
            let last = p.swap_chain.GetLastPresentCount().ok()?;
            let mut stats = DXGI_FRAME_STATISTICS::default();
            let frame = p.swap_chain.GetFrameStatistics(&mut stats).ok().map(|()| (stats.PresentCount, stats.PresentRefreshCount));
            Some((last, frame))
        }
    }

    pub(crate) fn present_window_focused(&self) -> Option<bool> {
        let presentation = self.presenter.lock().unwrap_or_else(|e| e.into_inner());
        let hwnd = presentation.presenter.as_ref()?.hwnd;
        Some(unsafe { GetForegroundWindow() } == hwnd)
    }

    pub(crate) fn foreground_owner(&self) -> String {
        let ours = self.presenter.lock().unwrap_or_else(|e| e.into_inner()).presenter.as_ref().map(|p| p.hwnd);
        unsafe {
            let front = GetForegroundWindow();
            let mut pid = 0;
            GetWindowThreadProcessId(front, Some(&mut pid));
            let mut class = [0u16; 128];
            let n = GetClassNameW(front, &mut class).max(0) as usize;
            format!(
                "foreground={front:?} pid={pid} class={} ours={ours:?} our_pid={}",
                String::from_utf16_lossy(&class[..n]),
                std::process::id()
            )
        }
    }

    pub(crate) fn focus_present_window(&self) -> Option<bool> {
        let hwnd = self.presenter.lock().unwrap_or_else(|e| e.into_inner()).presenter.as_ref()?.hwnd;
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
            Some(GetForegroundWindow() == hwnd)
        }
    }

    fn presenter(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> windows::core::Result<Presenter> {
        let hwnd = match title_window() {
            Some(hwnd) => hwnd,
            None => window(width, height)?,
        };
        self.log_video_memory("right before the swap chain is made");
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let tearing = tearing(&factory);
            tracing::info!(tearing, "swap chain: frames shown as soon as presented (LEILA_TEARING=0: at the next refresh)");
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT | flicker_usage(),
                BufferCount: BUFFERS,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: chain_flags(tearing).0 as u32,
                ..Default::default()
            };
            let fsr = crate::streamline::fsr::swap_chain(&factory, &self.device, &self.queue, hwnd, &desc);
            let mut own = None;
            let proxied = if fsr.is_some() { None } else { crate::streamline::swap_chain_factory(&factory) }.map(|(proxy, queue)| {
                proxy
                    .CreateSwapChainForHwnd(&queue, hwnd, &desc, None, None)
                    .and_then(|s| s.cast::<IDXGISwapChain3>())
            });
            let swap_chain = if let Some(swap_chain) = fsr { swap_chain } else { match proxied {
                Some(Ok(swap_chain)) => {
                    crate::streamline::swap_chain_made(true, None);
                    swap_chain
                }
                Some(Err(e)) => {
                    crate::streamline::swap_chain_made(false, Some(&e));
                    factory.CreateSwapChainForHwnd(&self.queue, hwnd, &desc, None, None)?.cast::<IDXGISwapChain3>()?
                }
                None => {
                    if present_aside::own_queue() {
                        match present_aside::Own::new(&self.device) {
                            Ok(made) => own = Some(made),
                            Err(e) => tracing::warn!(error = %e, "no queue of the swap chain's own (LEILA_PRESENT_QUEUE=1): it is made on the main queue"),
                        }
                    }
                    match &own {
                        Some(own) => factory.CreateSwapChainForHwnd(&own.queue, hwnd, &desc, None, None)?.cast::<IDXGISwapChain3>()?,
                        None => crate::streamline::present_hooked(
                            factory.CreateSwapChainForHwnd(&self.queue, hwnd, &desc, None, None)?.cast::<IDXGISwapChain3>()?,
                        ),
                    }
                }
            } };
            no_alt_enter(&swap_chain, hwnd);
            crate::cardledger::swap_chain(&self.device, width, height, format, BUFFERS);
            let copy = self.new_list()?;
            copy.close();
            tracing::info!(width, height, format = format.0, "presenting to a window");
            self.log_video_memory("right after the swap chain is made");
            Ok(Presenter {
                swap_chain,
                width,
                height,
                format,
                color_space: hdr::new_swap_chain(),
                buffers: BUFFERS,
                copy,
                ahead: Vec::new(),
                hwnd,
                meter: Meter::new(),
                composer: None,
                single: None,
                panel: panel::Panel::new(),
                notice: panel::Notice::new(),
                low_commit: low_commit::Watch::default(),
                menu: menu::Menu::new(),
                leila: leila::Leila::new(),
                splash: splash::Splash::new(),
                tearing,
                presents_tearing: tearing,
                present_refused: false,
                own,
                smooth: smooth::on().then(|| {
                    let mut hz = 0i64;
                    windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut hz);
                    smooth::Smoothness::new(hz)
                }),
                #[cfg(feature = "diagnostics")]
                flicker: flicker::Detector::asked(),
                pace: pace::Pace::default(),
            })
        }
    }
}

fn flicker_usage() -> DXGI_USAGE {
    #[cfg(feature = "diagnostics")]
    if crate::asked_for!("LEILA_FLICKER_DETECT") {
        return DXGI_USAGE_SHADER_INPUT;
    }
    DXGI_USAGE(0)
}

fn no_alt_enter(swap_chain: &IDXGISwapChain3, hwnd: HWND) {
    unsafe {
        match swap_chain.GetParent::<IDXGIFactory1>() {
            Ok(parent) => {
                if let Err(e) = parent.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER) {
                    tracing::warn!(error = %e, "MakeWindowAssociation(NO_ALT_ENTER) failed");
                }
            }
            Err(e) => tracing::warn!(error = %e, "swap chain has no parent factory; Alt+Enter not taken from DXGI"),
        }
    }
}

const TITLE_HOOK: PCWSTR = w!("leila.wndproc");

#[derive(Clone, Copy, Debug, PartialEq)]
struct Candidate {
    hwnd: usize,
    hooked: bool,
    sized: bool,
}

fn pick_title_window(candidates: &[Candidate]) -> Option<usize> {
    candidates
        .iter()
        .find(|c| c.hooked)
        .or_else(|| candidates.iter().find(|c| c.sized))
        .map(|c| c.hwnd)
}

fn title_window() -> Option<HWND> {
    extern "system" fn visit(hwnd: HWND, found: LPARAM) -> windows::core::BOOL {
        let mut process = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            if process == windows::Win32::System::Threading::GetCurrentProcessId()
                && IsWindowVisible(hwnd).as_bool()
            {
                let mut area = RECT::default();
                let sized = GetClientRect(hwnd, &mut area).is_ok() && area.right > area.left && area.bottom > area.top;
                let hooked = !GetPropW(hwnd, TITLE_HOOK).0.is_null();
                (*(found.0 as *mut Vec<Candidate>)).push(Candidate { hwnd: hwnd.0 as usize, hooked, sized });
            }
        }
        true.into()
    }
    let mut found: Vec<Candidate> = Vec::new();
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut found as isize)) };
    let picked = pick_title_window(&found);
    if !found.iter().any(|c| c.hooked) {
        tracing::info!(
            windows = found.len(),
            "no window of the title's among ours: presenting to the first with a client area, if any"
        );
    }
    picked.map(|hwnd| HWND(hwnd as *mut _))
}

#[cfg(test)]
mod present_seen {
    use super::*;

    type Seen = Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>;

    thread_local! {
        static SEEN: std::cell::RefCell<Option<Seen>> = const { std::cell::RefCell::new(None) };
    }

    pub(super) fn wanted() -> bool {
        SEEN.with_borrow(Option::is_some)
    }

    pub(super) fn read(device: &ID3D12Device, list: &ID3D12GraphicsCommandList, back: &ID3D12Resource) {
        if !wanted() {
            return;
        }
        let seen = unsafe {
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut total = 0;
            device.GetCopyableFootprints(&back.GetDesc(), 0, 1, 0, Some(&mut footprint), None, None, Some(&mut total));
            let mut buffer: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_READBACK,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: total,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut buffer,
                )
                .ok()
                .and(buffer)
                .map(|buffer| {
                    list.ResourceBarrier(&[transition(back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    list.CopyTextureRegion(
                        &D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(&buffer),
                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                        },
                        0,
                        0,
                        0,
                        &D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(back),
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                        },
                        None,
                    );
                    list.ResourceBarrier(&[transition(back, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    (buffer, footprint)
                })
        };
        SEEN.set(Some(seen));
    }

    pub(super) fn present(host: &Host, texture: &ID3D12Resource, state: u32, frame: u64) -> (Option<bool>, Seen) {
        SEEN.set(Some(None));
        let shown = host.present(texture, state, frame);
        (shown, SEEN.take().flatten())
    }
}

#[cfg(test)]
mod packed_present_tests {
    use super::*;

    #[test]
    fn packed_float_single_planes_are_presented() {
        let Some(host) = host() else {
            eprintln!("skipping packed-float present: no D3D12 device");
            return;
        };
        let on_warp = unsafe {
            let own = host.device.GetAdapterLuid();
            warp_adapter()
                .and_then(|a| a.GetDesc())
                .is_ok_and(|d| (d.AdapterLuid.LowPart, d.AdapterLuid.HighPart) == (own.LowPart, own.HighPart))
        };
        eprintln!("host device on {}", if on_warp { "WARP" } else { "a hardware adapter" });
        const SIDE: u32 = 32;
        const BLACK: u32 = 0;
        const RGB9E5_EXPONENT: u32 = 18 << 27;
        let r11 = |r: u32, g: u32, b: u32| (r << 6) | (g << 17) | (b << 27);
        let rgb9e5 = |r: u32, g: u32, b: u32| r | (g << 9) | (b << 18) | RGB9E5_EXPONENT;
        let expected: [[u16; 4]; 4] = [
            [0x3800, 0x4000, 0x4400, 0x3c00],
            [0x4400, 0x3800, 0x4000, 0x3c00],
            [0x4000, 0x4400, 0x3800, 0x3c00],
            [0x0000, 0x0000, 0x0000, 0x3c00],
        ];
        let quadrant = |x, y| usize::from(x >= SIDE / 2) + 2 * usize::from(y >= SIDE / 2);
        let list = host.new_list().unwrap();
        let upload = |format, quadrants: [u32; 4]| {
            let pitch = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;
            let (upload, data) = host.upload_buffer(u64::from(pitch * SIDE)).unwrap();
            let mut texture: Option<ID3D12Resource> = None;
            unsafe {
                for y in 0..SIDE {
                    for x in 0..SIDE {
                        data.add((y * pitch + x * 4) as usize)
                            .cast::<u32>()
                            .write_unaligned(quadrants[quadrant(x, y)]);
                    }
                }
                host.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: u64::from(SIDE),
                            Height: SIDE,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: format,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut texture,
                    )
                    .unwrap();
                let texture = texture.unwrap();
                list.list.CopyTextureRegion(
                    &D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&texture),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    },
                    0,
                    0,
                    0,
                    &D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&upload),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: 0,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: format,
                                    Width: SIDE,
                                    Height: SIDE,
                                    Depth: 1,
                                    RowPitch: pitch,
                                },
                            },
                        },
                    },
                    None,
                );
                (texture, upload)
            }
        };
        let (rgba8, rgba8_upload) = upload(DXGI_FORMAT_R8G8B8A8_UNORM, [0xff00_00ff; 4]);
        let (r11g11b10, r11_upload) = upload(
            DXGI_FORMAT_R11G11B10_FLOAT,
            [r11(14, 16, 17), r11(17, 14, 16), r11(16, 17, 14), BLACK],
        );
        let (rgb9e5_plane, rgb9e5_upload) = upload(
            DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
            [rgb9e5(32, 128, 256), rgb9e5(256, 32, 128), rgb9e5(128, 256, 32), BLACK],
        );
        list.close();
        host.execute(&[&list]);
        drop((rgba8_upload, r11_upload, rgb9e5_upload));

        let state = D3D12_RESOURCE_STATE_COPY_DEST.0 as u32;
        let mut checked = 0;
        for (frame, (name, texture, output_format)) in [
            ("R8G8B8A8_UNORM", &rgba8, DXGI_FORMAT_R8G8B8A8_UNORM),
            ("R11G11B10_FLOAT", &r11g11b10, DXGI_FORMAT_R16G16B16A16_FLOAT),
            ("R9G9B9E5_SHAREDEXP", &rgb9e5_plane, DXGI_FORMAT_R16G16B16A16_FLOAT),
            ("R8G8B8A8_UNORM", &rgba8, DXGI_FORMAT_R8G8B8A8_UNORM),
            ("R9G9B9E5_SHAREDEXP", &rgb9e5_plane, DXGI_FORMAT_R16G16B16A16_FLOAT),
        ]
        .into_iter()
        .enumerate()
        {
            let (shown, seen) = present_seen::present(host, texture, state, 100 + frame as u64);
            eprintln!("frame {frame} ({name}): presented {shown:?}, read back {}", seen.is_some());
            assert!(shown.is_some(), "frame {frame} ({name}) was not presented");
            let (buffer, footprint) =
                seen.unwrap_or_else(|| panic!("frame {frame} ({name}): nothing reached the back buffer"));
            let layout = footprint.Footprint;
            assert_eq!(
                (layout.Width, layout.Height, layout.Format),
                (SIDE, SIDE, output_format),
                "frame {frame} ({name}): the back buffer's size and format"
            );
            let mut pixels = Vec::with_capacity((SIDE * SIDE) as usize);
            let mut mapped = std::ptr::null_mut();
            unsafe {
                buffer.Map(0, None, Some(&mut mapped)).unwrap();
                let start = mapped.cast::<u8>().add(footprint.Offset as usize);
                for y in 0..SIDE {
                    let row = start.add((y * layout.RowPitch) as usize);
                    for x in 0..SIDE as usize {
                        pixels.push(if output_format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                            row.cast::<[u16; 4]>().add(x).read_unaligned()
                        } else {
                            row.cast::<[u8; 4]>().add(x).read().map(u16::from)
                        });
                    }
                }
                buffer.Unmap(0, None);
            }
            for (i, pixel) in pixels.into_iter().enumerate() {
                let (x, y) = (i as u32 % SIDE, i as u32 / SIDE);
                let reference = if output_format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                    expected[quadrant(x, y)]
                } else {
                    [255, 0, 0, 255]
                };
                assert_eq!(pixel, reference, "frame {frame} ({name}) at ({x}, {y})");
                checked += 1;
            }
        }
        eprintln!("checked {checked} RGBA8 or FP16 pixels across five swap chain frames");
    }
}

#[cfg(test)]
mod title_window_tests {
    use super::{Candidate, pick_title_window};

    fn window(hwnd: usize, hooked: bool, sized: bool) -> Candidate {
        Candidate { hwnd, hooked, sized }
    }

    #[test]
    fn the_titles_window_wins_over_a_pseudo_console_above_it() {
        let found = [window(1, false, false), window(2, true, true)];
        assert_eq!(pick_title_window(&found), Some(2));
    }

    #[test]
    fn the_titles_window_counts_even_while_its_client_area_is_empty() {
        let found = [window(1, false, true), window(2, true, false)];
        assert_eq!(pick_title_window(&found), Some(2));
    }

    #[test]
    fn without_one_of_the_titles_the_first_with_a_client_area() {
        let found = [window(1, false, false), window(2, false, true), window(3, false, true)];
        assert_eq!(pick_title_window(&found), Some(2));
    }

    #[test]
    fn a_pseudo_console_alone_is_no_window_to_present_to() {
        assert_eq!(pick_title_window(&[window(1, false, false)]), None);
        assert_eq!(pick_title_window(&[]), None);
    }
}

pub(crate) fn legal_state(texture: &ID3D12Resource, state: u32) -> u32 {
    legal_for(unsafe { texture.GetDesc() }.Flags.0 as u32, state)
}

pub(crate) fn legal_for(flags: u32, state: u32) -> u32 {
    const FORBIDDEN: [(u32, bool, u32); 4] = [
        (0x1, false, 0x4),
        (0x4, false, 0x8),
        (0x2, false, 0x10 | 0x20),
        (0x8, true, 0x40 | 0x80),
    ];
    FORBIDDEN
        .iter()
        .filter(|&&(flag, deny, _)| (flags & flag != 0) == deny)
        .fold(state, |s, &(_, _, bits)| s & !bits)
}

impl Host {
    fn sweep_every_ms(&self) -> u64 {
        static PRESSED_EVERY: OnceLock<u64> = OnceLock::new();
        let pressed_ms = *PRESSED_EVERY.get_or_init(|| {
            std::env::var("LEILA_SWEEP_PRESSED_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1500)
        });
        static EVERY: OnceLock<u64> = OnceLock::new();
        let every = *EVERY.get_or_init(|| {
            std::env::var("LEILA_SWEEP_EVERY_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(15_000)
        });
        if every <= pressed_ms {
            return every;
        }
        static LOOKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        static PRESSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        let now = now_ms();
        if now >= LOOKED.load(Ordering::Relaxed) + 500 {
            LOOKED.store(now, Ordering::Relaxed);
            crate::residency::refresh();
            static BY_ROOM: OnceLock<bool> = OnceLock::new();
            let by_room = *BY_ROOM.get_or_init(|| std::env::var_os("LEILA_SWEEP_PRESS_BY_ROOM").is_none_or(|v| v != "0"));
            let memory = self.video_memory();
            let card = if by_room {
                !crate::resource::room(memory)
            } else {
                memory.is_none_or(|[budget, used, ..]| {
                    used.saturating_sub(crate::pool::texture_room()) >= crate::resource::texture_line(budget)
                })
            };
            let pressed = crate::residency::pressured() || card;
            if PRESSED.swap(pressed, Ordering::Relaxed) != pressed {
                tracing::info!(pressed, every_ms = if pressed { pressed_ms } else { every }, "sweeps behind flights");
            }
        }
        if PRESSED.load(Ordering::Relaxed) { pressed_ms } else { every }
    }

    #[cfg(test)]
    pub(crate) fn adapter_name(&self) -> Option<(String, bool)> {
        let desc = unsafe { self.adapter.as_ref()?.GetDesc1() }.ok()?;
        let n = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        Some((String::from_utf16_lossy(&desc.Description[..n]), desc.Flags & 2 != 0))
    }

    pub(crate) fn video_memory(&self) -> Option<[u64; 4]> {
        self.video_memory_with_windows_budget().map(|(memory, _)| memory)
    }

    fn video_memory_with_windows_budget(&self) -> Option<([u64; 4], u64)> {
        let adapter = self.adapter.as_ref()?;
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        unsafe {
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared)
                .ok()?;
        }
        static LAST: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
        let now = [own.Budget, own.CurrentUsage, shared.CurrentUsage];
        let last = [0, 1, 2].map(|i| LAST[i].swap(now[i], Ordering::Relaxed));
        if last[0] != 0 && last[0].abs_diff(own.Budget) >= (256u64 << 20) {
            tracing::info!(
                "the system changed the budget of the card's memory from {} MB to {} MB (frame {}); at the last look {} MB of the card's and {} MB of the PC's shared memory were in use",
                last[0] >> 20,
                own.Budget >> 20,
                crate::frame::current(),
                last[1] >> 20,
                last[2] >> 20
            );
            self.log_video_memory("right after that change");
        }
        if crate::bench::on() {
            let readings = [own.Budget, own.CurrentUsage, shared.CurrentUsage, shared.Budget];
            for (cell, value) in VIDEO_MEMORY.iter().zip(readings) {
                cell.store(value, Ordering::Relaxed);
            }
            VIDEO_MEMORY_AT.store(now_ms() + 1, Ordering::Release);
        }
        let budget = planned_budget(own.Budget, vram_budget_cap(), small_card_headroom());
        static SAID: std::sync::Once = std::sync::Once::new();
        if budget < own.Budget && vram_budget_cap().is_none() {
            SAID.call_once(|| {
                tracing::info!(
                    system_mb = own.Budget >> 20,
                    planned_mb = budget >> 20,
                    "small card: planned under the system's budget (LEILA_SMALL_CARD_HEADROOM_MB=0 turns it off)"
                );
            });
        }
        Some(([budget, own.CurrentUsage, shared.Budget, shared.CurrentUsage], own.Budget))
    }

    pub(crate) fn video_memory_groups(&self) -> Option<[[u64; 4]; 2]> {
        let adapter = self.adapter.as_ref()?;
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        unsafe {
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared)
                .ok()?;
        }
        let all = |m: &DXGI_QUERY_VIDEO_MEMORY_INFO| {
            [m.Budget, m.CurrentUsage, m.AvailableForReservation, m.CurrentReservation]
        };
        Some([all(&own), all(&shared)])
    }

    pub(crate) fn log_video_memory(&self, when: &str) {
        let Some([own, shared]) = self.video_memory_groups() else {
            return;
        };
        tracing::info!(
            "video memory as the system counts it, {}: the card's own: budget {} MB, in use {} MB, {} MB could still be reserved, {} MB reserved; the PC's shared with the card: budget {} MB, in use {} MB, {} MB could still be reserved, {} MB reserved (the layer reserves none)",
            when,
            own[0] >> 20,
            own[1] >> 20,
            own[2] >> 20,
            own[3] >> 20,
            shared[0] >> 20,
            shared[1] >> 20,
            shared[2] >> 20,
            shared[3] >> 20
        );
    }

    #[allow(dead_code)]
    fn fetch_buffer(&self, total: u64) -> Option<(ID3D12Resource, usize, u64)> {
        crate::fetchmem::buffer(
            total,
            crate::residency::pressured(),
            |size| self.shared_buffer(size),
            || std::thread::sleep(std::time::Duration::from_millis(5)),
        )
        .map(|((buffer, data), size)| {
            crate::cardledger::shared_use(&buffer, crate::cardledger::Use::Fetch);
            (buffer, data as usize, size)
        })
    }

    pub(crate) fn shared_buffer(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        if size == crate::ahead::SIZE
            && let Some(made) = crate::ahead::shared()
        {
            return Some(made);
        }
        self.shared_buffer_now(size)
    }

    pub(crate) fn shared_buffer_now(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        if let Some(cut) = crate::pool::cpu_buffer(&self.device, crate::pool::CpuBuffer::Shared, size) {
            return Some(cut);
        }
        self.shared_buffer_own(size)
    }

    pub(crate) fn shared_buffer_own(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        MADE[2].fetch_add(1, Ordering::Relaxed);
        MADE[3].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        let made = crate::memcalls::metered(crate::memcalls::Api::D3d12Made, size as usize, || unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    buffer_not_resident(),
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    buffer_resident(&self.device, b)?;
                    buffer_mapped(&self.device)?;
                    b.Map(0, None, Some(&mut data))
                })
        });
        #[cfg(feature = "diagnostics")]
        if made.is_ok()
            && let Some(b) = &buffer
        {
            crate::book::made(b, || "a shared buffer".into());
        }
        match made {
            Ok(()) => {
                let buffer = buffer?;
                crate::residency::placed(&buffer, size);
                crate::cardledger::made(&self.device, &buffer, crate::cardledger::Kind::OtherMapped);
                Some((buffer, data.cast()))
            }
            Err(e) => {
                tracing::warn!(error = %e, size, "no shared buffer");
                None
            }
        }
    }

    pub(crate) fn mapped_card_memory(&self) -> bool {
        static THERE: OnceLock<bool> = OnceLock::new();
        *THERE.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS16,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
            };
            let supported = ok && options.GPUUploadHeapSupported.as_bool();
            tracing::info!(supported, "card memory the CPU maps");
            if !supported {
                let build = crate::resource::windows_build();
                if !crate::resource::on_wine() && build.is_some_and(|b| b < crate::resource::SHARE_FROM_BUILD) {
                    tracing::warn!(
                        build = build.unwrap_or(0),
                        "the CPU cannot map the card's memory: this Windows is older than Windows 11 24H2 (build 26100), which GPU upload heaps need besides Resizable BAR; slower, and less tested"
                    );
                    crate::start_notice::add(&["The card's memory is not mapped: this needs Windows 11 24H2", "or newer (and Resizable BAR on) for speed", ""]);
                } else {
                    tracing::warn!(
                        "the CPU cannot map the card's memory: Resizable BAR is off in the BIOS (or the driver is too old for GPU upload heaps); slower, and less tested"
                    );
                    crate::start_notice::add(&["Resizable BAR is off: turn it on in the BIOS", "(Above 4G Decoding and Re-Size BAR) for speed", ""]);
                }
            }
            supported
        })
    }

    pub(crate) fn mapped_card_buffer(&self, size: u64, written: bool) -> Option<(ID3D12Resource, *mut u8)> {
        if !self.mapped_card_memory() {
            return None;
        }
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if written {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        let made = crate::memcalls::metered(crate::memcalls::Api::D3d12Made, size as usize, || unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    buffer_not_resident(),
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    buffer_resident(&self.device, b)?;
                    hot(&self.device, b);
                    buffer_mapped(&self.device)?;
                    b.Map(0, None, Some(&mut data))
                })
        });
        match made {
            Ok(()) => {
                let buffer = buffer?;
                crate::residency::placed(&buffer, size);
                crate::cardledger::made(&self.device, &buffer, crate::cardledger::Kind::OtherMapped);
                Some((buffer, data.cast()))
            }
            Err(e) => {
                tracing::warn!(error = %e, size, "no buffer in card memory the CPU maps");
                None
            }
        }
    }

    pub(crate) fn fence_reached(&self, value: u64) -> bool {
        if value == 0 {
            return true;
        }
        let completed = unsafe { self.fence.GetCompletedValue() };
        completed != u64::MAX && completed >= value
    }

    pub(crate) fn uav_buffer(&self, size: u64) -> Option<ID3D12Resource> {
        if size == crate::ahead::SIZE
            && let Some(made) = crate::ahead::card_if_ready()
        {
            crate::cardledger::retag(&made, crate::cardledger::Kind::OtherLocal);
            return Some(made);
        }
        self.uav_buffer_now(size)
    }

    pub(crate) fn uav_buffer_now(&self, size: u64) -> Option<ID3D12Resource> {
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let made = unsafe {
            self.device.CreateCommittedResource(
                &heap,
                buffer_not_resident(),
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buffer,
            )
        };
        #[cfg(feature = "diagnostics")]
        if let Some(b) = &buffer {
            crate::book::made(b, || "an unordered access buffer".into());
        }
        let made = made.and_then(|()| match &buffer {
            Some(b) if wait_resident_buffers() => resident_soon(&self.device, b, true),
            _ => buffer_mapped(&self.device),
        });
        if made.is_ok()
            && let Some(b) = &buffer
        {
            hot(&self.device, b);
        }
        match made {
            Ok(()) => {
                if let Some(buffer) = &buffer {
                    crate::residency::placed(buffer, size);
                    crate::cardledger::made(&self.device, buffer, crate::cardledger::Kind::OtherLocal);
                }
                buffer
            }
            Err(e) => {
                tracing::warn!(error = %e, size, "no unordered-access buffer");
                None
            }
        }
    }
}

fn last_notes(runs: &[&HostList]) -> String {
    #[cfg(feature = "diagnostics")]
    {
        let mut text = String::new();
        for (i, r) in runs.iter().enumerate() {
            let notes = r.notes.lock().unwrap_or_else(|e| e.into_inner());
            for (n, _) in notes.iter().rev().take(6).rev() {
                text.push_str(&format!("; list {i} of {}, of its {}: {n}", runs.len(), notes.len()));
            }
        }
        text
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = runs;
        String::new()
    }
}

#[cfg(feature = "diagnostics")]
fn fault_in(va: u64, (start, bytes): (u64, u64)) -> String {
    let end = start + bytes;
    if va < start {
        format!(" (fault {:#x} below its source)", start - va)
    } else if va < end {
        format!(" (fault at source +{:#x})", va - start)
    } else {
        format!(" (fault {:#x} past its source's end)", va - end)
    }
}

#[cfg(feature = "diagnostics")]
fn indirects_around(history: &[D3D12_AUTO_BREADCRUMB_OP], done: usize, all: &indirects::Shared) -> String {
    let indirect = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_EXECUTEINDIRECT;
    let all = all.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = String::new();
    let mut shown = 0;
    let mesh = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_DISPATCHMESH;
    for (at, op) in history.iter().enumerate().skip(done.saturating_sub(1)) {
        if shown == 4 || (at > done && *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER) {
            break;
        }
        if !indirect(op) && !mesh(op) {
            continue;
        }
        shown += 1;
        let direct = mesh(op);
        let nth = if direct { indirects::before(history, at, mesh) } else { indirects::before(history, at, indirect) };
        let Some((what, words)) = all.nth(nth, direct) else {
            continue;
        };
        text.push_str(&format!("; command {at} ran {what}"));
        for (word, slot, what) in crate::descriptor::host::describe_slots(words) {
            text.push_str(&format!(", word {word} slot {slot}: {what}"));
        }
    }
    text
}

fn in_flight(history: &[D3D12_AUTO_BREADCRUMB_OP], markers: &[(u32, String)], done: usize) -> String {
    let barrier = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER;
    let from = history[..done].iter().rposition(barrier).map_or(0, |b| b + 1);
    let to = history[done..]
        .iter()
        .position(barrier)
        .map_or(history.len(), |b| (done + b).max(done + 1));
    let mut text = format!(", commands {from}..{to} between its barriers:");
    let mut shown = 0;
    for i in from.max(done.saturating_sub(4))..to {
        let op = history[i];
        if op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER || shown == 12 {
            continue;
        }
        shown += 1;
        let marker = i
            .checked_sub(1)
            .filter(|&m| history[m] == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
            .and_then(|m| markers.iter().find(|(at, _)| *at as usize == m))
            .map_or("no marker", |(_, s)| s.as_str());
        text.push_str(&format!("; command {i} (op {}): {marker}", op.0));
    }
    text
}

struct DefragCounter {
    gpu: ID3D12Resource,
    upload: ID3D12Resource,
    readback: ID3D12Resource,
    va: u64,
    armed: bool,
}

static DEFRAG_COUNTER: Mutex<Option<DefragCounter>> = Mutex::new(None);

fn defrag_buffer(
    device: &ID3D12Device,
    kind: D3D12_HEAP_TYPE,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<ID3D12Resource> {
    let mut made: Option<ID3D12Resource> = None;
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 16,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            },
            state,
            None,
            &mut made,
        )?;
    }
    made.ok_or_else(windows::core::Error::empty)
}

pub(crate) fn bind_defrag_counter(list: &ID3D12GraphicsCommandList) -> Option<u64> {
    let host = host()?;
    let mut slot = DEFRAG_COUNTER.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        let gpu = defrag_buffer(
            &host.device,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )
        .ok()?;
        let upload = defrag_buffer(
            &host.device,
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )
        .ok()?;
        let readback = defrag_buffer(
            &host.device,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )
        .ok()?;
        unsafe {
            let mut data = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut data)).ok()?;
            std::ptr::write_bytes(data, 0, 16);
            upload.Unmap(0, None);
        }
        let va = unsafe { gpu.GetGPUVirtualAddress() };
        *slot = Some(DefragCounter { gpu, upload, readback, va, armed: false });
    }
    let counter = slot.as_mut()?;
    if !counter.armed {
        unsafe {
            { let _m = crate::marks::copy(list, "ours: defrag counter"); list.CopyBufferRegion(&counter.gpu, 0, &counter.upload, 0, 16); }
            crate::barstat::rb(list, &[transition(
                &counter.gpu,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
        counter.armed = true;
    }
    Some(counter.va)
}

pub fn log_defrag_counters() {
    let (dispatches, groups, indirect) = crate::draw::defrag_counts();
    let sites = leila_shader::emit::defrag_meet_sites();
    let (lds_reads, lds_writes) = leila_shader::emit::defrag_lds_sites();
    let Some(host) = host() else {
        tracing::info!(
            dispatches,
            groups,
            indirect,
            sites,
            lds_reads,
            lds_writes,
            "CS_DefragHeap_ComputeRelocations counters, no device to read the waits"
        );
        return;
    };
    let read = host.read_defrag_counters();
    let (meetings, polls, atomics) = read.unwrap_or((0, 0, 0));
    let per_group = if groups == 0 { 0.0 } else { meetings as f64 / groups as f64 };
    let per_meet = if meetings == 0 { 0.0 } else { polls as f64 / meetings as f64 };
    tracing::info!(
        dispatches,
        groups,
        indirect,
        sites,
        lds_reads,
        lds_writes,
        meetings,
        wait_iterations = polls,
        wait_atomics = atomics,
        meetings_per_group = format!("{per_group:.2}"),
        iterations_per_meeting = format!("{per_meet:.2}"),
        "CS_DefragHeap_ComputeRelocations counters"
    );
}

impl Host {
    fn read_defrag_counters(&self) -> Option<(u64, u64, u64)> {
        let slot = DEFRAG_COUNTER.lock().unwrap_or_else(|e| e.into_inner());
        let counter = slot.as_ref()?;
        if !counter.armed {
            return Some((0, 0, 0));
        }
        unsafe {
            let allocator: ID3D12CommandAllocator = self
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .ok()?;
            let list: ID3D12GraphicsCommandList = self
                .device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                .ok()?;
            crate::barstat::rb(&list, &[transition(
                &counter.gpu,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            { let _m = crate::marks::copy(&*list, "ours: defrag counter"); list.CopyBufferRegion(&counter.readback, 0, &counter.gpu, 0, 16); }
            list.Close().ok()?;
            self.queue.ExecuteCommandLists(&[Some(list.cast().ok()?)]);
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
            self.queue.Signal(&fence, 1).ok()?;
            if fence.GetCompletedValue() < 1 {
                let event = CreateEventW(None, false, false, None).ok()?;
                fence.SetEventOnCompletion(1, event).ok()?;
                WaitForSingleObject(event, INFINITE);
            }
            let mut data = std::ptr::null_mut();
            counter.readback.Map(0, None, Some(&mut data)).ok()?;
            let words = std::slice::from_raw_parts(data as *const u32, 4);
            let out = (u64::from(words[0]), u64::from(words[1]), u64::from(words[2]));
            counter.readback.Unmap(0, None);
            Some(out)
        }
    }
}

pub(crate) fn transition(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

pub(crate) fn uav_barrier(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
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

pub(crate) fn scoped_uav_barriers<'a>(
    resources: impl IntoIterator<Item = &'a ID3D12Resource>,
) -> Vec<D3D12_RESOURCE_BARRIER> {
    let mut seen: Vec<*mut std::ffi::c_void> = Vec::new();
    let mut barriers: Vec<D3D12_RESOURCE_BARRIER> = Vec::new();
    for res in resources {
        let raw = res.as_raw();
        if !seen.contains(&raw) {
            seen.push(raw);
            barriers.push(uav_barrier(res));
        }
    }
    barriers
}

fn require_direct_heaps(device: &ID3D12Device) {
    let mut model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut model).cast(), size_of_val(&model) as u32)
    };
    let model_ok = asked.is_ok() && model.HighestShaderModel.0 >= D3D_SHADER_MODEL_6_6.0;
    let root_ok = root_with_direct_heaps(device);
    if model_ok && root_ok {
        return;
    }
    let text = format!(
        "Error: this PC's Direct3D 12 cannot run the translated shaders: they need Shader Model 6.6 with directly indexed descriptor heaps (highest shader model here {:#x}; such a root signature was {}). Windows 10's built-in Direct3D 12 does not have it, Windows 11 does; a current graphics driver is needed too.",
        model.HighestShaderModel.0,
        if root_ok { "made" } else { "refused" }
    );
    tracing::error!("{text}");
    println!("{text}");
    std::process::exit(3);
}

fn root_with_direct_heaps(device: &ID3D12Device) -> bool {
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
                ..Default::default()
            },
        },
    };
    unsafe {
        let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
        if D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).is_err() {
            return false;
        }
        let Some(blob) = blob else { return false };
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature::<ID3D12RootSignature>(0, bytes).is_ok()
    }
}

fn window(width: u32, height: u32) -> windows::core::Result<HWND> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("leila-window".into())
        .spawn(move || {
            let made = make_window(width, height);
            let ok = made.is_ok();
            let _ = sender.send(made.map(|h| h.0 as usize));
            if ok {
                pump();
            }
        })
        .map_err(|_| windows::core::Error::empty())?;
    let hwnd = receiver
        .recv()
        .map_err(|_| windows::core::Error::empty())??;
    Ok(HWND(hwnd as *mut _))
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn make_window(width: u32, height: u32) -> windows::core::Result<HWND> {
    const CLASS: PCWSTR = w!("Leila");
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassExW(&class);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        AdjustWindowRect(&mut rect, WS_OVERLAPPEDWINDOW, false)?;
        let off = std::env::var_os("LEILA_WINDOW_OFFSCREEN").is_some_and(|v| v == "1");
        let (ex, at) = if off {
            (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, -32000)
        } else {
            (WINDOW_EX_STYLE(0), CW_USEDEFAULT)
        };
        CreateWindowExW(
            ex,
            CLASS,
            w!("Leila"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            at,
            at,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
}

fn pump() {
    let mut message = MSG::default();
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod frame_times {
    use super::FrameTimes;

    #[test]
    fn each_interval_adds_a_length() {
        let mut times = FrameTimes::default();
        times.add(&[]);
        assert!(times.each.is_empty());
        times.add(&[2.0, 16.65, 0.04]);
        assert_eq!(times.each, [20, 167, 1]);
        times.each.resize(FrameTimes::MAX, 1);
        times.add(&[3.0]);
        assert_eq!((times.each.len(), times.lost), (FrameTimes::MAX, 1));
    }
}

#[cfg(test)]
mod trail {
    #[test]
    fn the_removal_report_says_the_newest_things_done() {
        for n in 0..super::TRAIL_MOST + 5 {
            super::trail(|| format!("thing {n} done"));
        }
        let text = super::removal_context();
        assert!(text.contains("the submitting thread was"));
        assert!(text.contains("pipeline library: no call running"));
        assert!(text.contains(&format!("thing {} done", super::TRAIL_MOST + 4)));
        assert!(!text.contains("thing 4 done"), "the oldest entries are dropped");
    }
}

#[cfg(test)]
mod spare {
    use super::{Spare, make_or_free_and_retry};

    #[test]
    fn an_out_of_memory_refusal_is_tried_again_once_memory_is_given_back() {
        use std::cell::Cell;
        use windows::Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY};
        use windows::core::{Error, HRESULT};
        let tries = Cell::new(0);
        let refused_once = || {
            tries.set(tries.get() + 1);
            if tries.get() == 1 { Err(Error::from(E_OUTOFMEMORY)) } else { Ok(7) }
        };
        let (made, freed) = make_or_free_and_retry(refused_once, || 4 << 20);
        assert_eq!((made.ok(), freed, tries.get()), (Some(7), 4 << 20, 2));
        let refused = |code: HRESULT| {
            tries.set(tries.get() + 1);
            Err::<u32, _>(Error::from(code))
        };
        tries.set(0);
        let (made, freed) = make_or_free_and_retry(|| refused(E_OUTOFMEMORY), || 0);
        assert_eq!((made.map_err(|e| e.code()), freed, tries.get()), (Err(E_OUTOFMEMORY), 0, 1));
        let asked_to_free = Cell::new(false);
        tries.set(0);
        let (made, freed) = make_or_free_and_retry(
            || refused(E_INVALIDARG),
            || {
                asked_to_free.set(true);
                1
            },
        );
        assert_eq!((made.map_err(|e| e.code()), freed, tries.get()), (Err(E_INVALIDARG), 0, 1));
        assert!(!asked_to_free.get());
    }

    fn legacy<T>(pool: &mut super::Spare<T>, most: u64) -> Vec<(T, u64)> {
        let mut out = Vec::new();
        while pool.bytes > most {
            let entry = pool.kept.remove(0);
            pool.bytes -= entry.1;
            out.push(entry);
        }
        pool.low = pool.low.min(pool.bytes);
        out
    }

    #[test]
    fn pressure_trim_preserves_eviction_order_and_low_watermark() {
        for n in 0..24 {
            for most in 0..80 {
                let make = || {
                    let mut p = super::Spare::new();
                    for i in 0..n { p.give(i, 1 << (i % 4), u64::MAX); }
                    p.low = p.bytes / 2;
                    p
                };
                let (mut a, mut b) = (make(), make());
                assert_eq!(legacy(&mut a, most), b.trim_to(most));
                assert_eq!((a.bytes, a.low, a.kept), (b.bytes, b.low, b.kept));
            }
        }
    }

    #[test]
    #[ignore = "timing comparison of pressure-sweep bookkeeping, not driver release"]
    fn time_pressure_sweep() {
        for n in [64, 1024, 8192] {
            for most in [0, (n/4) << 16] {
                for optimized in [false, true] {
                    let mut timings = Vec::new();
                    for _ in 0..17 {
                        let mut p = super::Spare::new();
                        for i in 0..n { p.give([i;2], 1<<16, u64::MAX); }
                        let now = std::time::Instant::now();
                        let freed = if optimized {p.trim_to(most)} else {legacy(&mut p,most)};
                        std::hint::black_box((&freed,&p));
                        timings.push(now.elapsed().as_nanos());
                    }
                    timings.sort_unstable();
                    eprintln!("n={n} keep={most} optimized={optimized} median_ns={}", timings[8]);
                }
            }
        }
    }

    #[test]
    fn kept_things_come_back_by_size_within_the_limit() {
        let mut spare: Spare<u32> = Spare::new();
        assert_eq!(spare.take(4), None);
        assert_eq!(spare.give(1, 4, 10), None);
        assert_eq!(spare.give(2, 1, 10), None);
        assert_eq!(spare.give(3, 4, 10), None);
        assert_eq!(spare.bytes, 9);
        assert_eq!(spare.give(4, 4, 10), Some(4));
        assert_eq!(spare.bytes, 9);
        assert_eq!(spare.take(2), None, "no thing of that size");
        assert_eq!(spare.take(4), Some(3));
        assert_eq!(spare.take(4), Some(1));
        assert_eq!(spare.take(4), None);
        assert_eq!(spare.take(1), Some(2));
        assert_eq!(spare.bytes, 0);
        assert!(spare.kept.is_empty());
    }

    #[test]
    fn a_trim_frees_only_what_was_never_asked_for_since_the_last() {
        let mut spare: Spare<u32> = Spare::new();
        for (thing, size) in [(1, 4), (2, 4), (3, 4)] {
            assert_eq!(spare.give(thing, size, 100), None);
        }
        assert!(spare.trim().is_empty());
        assert_eq!(spare.bytes, 12);
        assert_eq!(spare.take(4), Some(3));
        assert_eq!(spare.give(3, 4, 100), None);
        let gone = spare.trim();
        assert_eq!(gone.iter().map(|g| g.1).sum::<u64>(), 8);
        assert_eq!(gone.iter().map(|g| g.0).collect::<Vec<_>>(), vec![1, 2], "the oldest go");
        assert_eq!(spare.bytes, 4);
        assert_eq!(spare.take(4), Some(3));
    }

    #[test]
    fn a_small_first_chunk_takes_a_kept_4_mib_one() {
        use super::{SCRATCH_CHUNK, SCRATCH_FIRST, take_kept};
        let any = |_: &u32| true;
        let mut spare: Spare<u32> = Spare::new();
        assert_eq!(spare.give(1, SCRATCH_CHUNK, u64::MAX), None);
        assert_eq!(take_kept(&mut spare, SCRATCH_FIRST, false, any), None, "switched off: its own size only");
        assert_eq!(take_kept(&mut spare, 8 << 20, true, any), None, "only the small first chunk");
        assert_eq!(take_kept(&mut spare, SCRATCH_FIRST, true, |&c| c != 1), None, "not a chunk of the other memory");
        assert_eq!(take_kept(&mut spare, SCRATCH_FIRST, true, any), Some((1, SCRATCH_CHUNK)));
        assert_eq!(spare.bytes, 0);
        assert_eq!(spare.give(2, SCRATCH_CHUNK, u64::MAX), None);
        assert_eq!(spare.give(3, SCRATCH_FIRST, u64::MAX), None);
        assert_eq!(take_kept(&mut spare, SCRATCH_FIRST, true, any), Some((3, SCRATCH_FIRST)));
        assert_eq!(take_kept(&mut spare, SCRATCH_CHUNK, true, any), Some((2, SCRATCH_CHUNK)));
        assert_eq!(take_kept(&mut spare, SCRATCH_FIRST, true, any), None);
    }
}

#[cfg(test)]
mod refresh_tests {
    use super::Batch;
    use crate::shadow::Shadow;
    use std::sync::Arc;
    use crate::memcalls::sys::{
        CreateFileMappingW, FILE_MAP_WRITE, MEM_COMMIT, MEM_RESERVE, MapViewOfFile, PAGE_READWRITE,
        VirtualAlloc,
    };

    const PAGE: usize = 64 << 10;
    const MEM_WRITE_WATCH: u32 = 0x20_0000;

    fn title(len: usize, view: bool) -> usize {
        let at = unsafe {
            if view {
                let section =
                    CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, len as u32, std::ptr::null());
                let at = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, len).Value as usize;
                crate::title_memory_section(section as usize, len as u64, true);
                crate::title_memory_remapped(at, len);
                crate::title_memory_view(at, len, section as usize, 0);
                at
            } else {
                VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) as usize
            }
        };
        assert_ne!(at, 0);
        at
    }

    fn with_holes(blocks: usize) -> usize {
        use crate::memcalls::sys::{
            MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS,
            VirtualAlloc2, VirtualFree,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                blocks * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(at, 0);
            let len = blocks * PAGE;
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, (len >> 32) as u32, len as u32, std::ptr::null());
            for block in (0..blocks).filter(|b| b % 4 != 3) {
                let to = at + block * PAGE;
                VirtualFree(to as *mut _, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
                let view = MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    to as *const _,
                    (block * PAGE) as u64,
                    PAGE,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                );
                assert_eq!(view.Value as usize, to);
                crate::title_memory_remapped(to, PAGE);
            }
            at
        }
    }

    fn memory(len: usize) -> *mut u8 {
        unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast() }
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as usize % n
        }
    }

    fn one_submission() -> std::sync::MutexGuard<'static, ()> {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        ONE.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn submission(ranges: &[(Arc<Shadow>, usize, usize)], flushes: usize) {
        let _one = one_submission();
        let asked: Vec<(usize, usize)> = ranges.iter().filter(|r| !r.0.unwatched()).map(|r| (r.1, r.1 + r.2)).collect();
        crate::watch::ask_once(&asked);
        let mut batch = Batch::default();
        for part in ranges.chunks(ranges.len().div_ceil(flushes).max(1)) {
            for (shadow, at, len) in part {
                batch.add(shadow, *at, *len);
            }
            batch.flush();
        }
        crate::watch::ask_once_end();
    }

    #[test]
    #[ignore = "benchmark; run in its own process"]
    fn write_watched_submission_throughput() {
        const SPANS: usize = 4096;
        const WARM: usize = 8;
        const SAMPLES: usize = 64;
        let source = title(SPANS * PAGE, false);
        let copy = memory(SPANS * PAGE);
        assert!(!copy.is_null());
        let ranges: Vec<_> = (0..SPANS)
            .map(|i| {
                let start = source + i * PAGE;
                let data = unsafe { copy.add(i * PAGE) };
                (Shadow::unbacked(start as u64, data, PAGE as u64, false), start, PAGE)
            })
            .collect();

        for (label, flushes) in [("wide", 8), ("small", 64)] {
            let mut samples = Vec::with_capacity(SAMPLES);
            for round in 0..WARM + SAMPLES {
                for (_, at, _) in ranges.iter().skip(round % 8).step_by(8) {
                    unsafe { (*at as *mut u8).write_volatile((round + 1) as u8) };
                }
                let began = std::time::Instant::now();
                submission(&ranges, flushes);
                let took = began.elapsed().as_secs_f64() * 1000.0;
                if round >= WARM {
                    samples.push(took);
                }
                for (i, &(_, at, _)) in ranges.iter().enumerate() {
                    unsafe { assert_eq!(copy.add(i * PAGE).read_volatile(), (at as *const u8).read_volatile()) };
                }
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "{label}: {SPANS} spans, {flushes} flushes, {SAMPLES} submissions, median {:.3} ms, p95 {:.3} ms",
                samples[SAMPLES / 2],
                samples[(SAMPLES * 95).div_ceil(100) - 1]
            );
        }
    }

    #[test]
    fn a_title_write_flushes_only_the_copies_it_writes() {
        let _view = crate::watch::one_view_test();
        let _one = one_submission();
        const LEN: usize = 4 * PAGE;
        let region = title(2 * LEN, false);
        let (a_at, b_at) = (region, region + LEN);
        let (a_data, b_data) = (memory(LEN), memory(LEN));
        let a = Shadow::unbacked(a_at as u64, a_data, LEN as u64, false);
        let b = Shadow::unbacked(b_at as u64, b_data, LEN as u64, false);
        let fill = |at: usize, byte: u8| unsafe { std::ptr::write_bytes(at as *mut u8, byte, LEN) };
        let held = |data: *mut u8| unsafe { std::slice::from_raw_parts(data, LEN).to_vec() };
        let title_bytes = |at: usize| unsafe { std::slice::from_raw_parts(at as *const u8, LEN).to_vec() };
        fill(a_at, 1);
        fill(b_at, 2);
        a.update(a_at, LEN);
        b.update(b_at, LEN);
        fill(a_at, 3);
        fill(b_at, 4);
        crate::watch::ask_once(&[(a_at, a_at + LEN), (b_at, b_at + LEN)]);
        let mut batch = Batch::default();
        batch.add(&a, a_at, LEN);
        batch.add(&b, b_at, LEN);
        let (dst, n) = (a_at + PAGE + 64, 256);
        batch.title_wrote(dst, n);
        assert_eq!(held(a_data), vec![3; LEN], "the refresh of the copy written is done before the write");
        if super::scoped_writes() {
            assert_eq!(held(b_data), vec![2; LEN], "the refresh of another copy stays pending");
            assert_eq!(batch.refreshes.len(), 1);
            assert_eq!(batch.index.get(&(Arc::as_ptr(&b) as usize)), Some(&0));
        }
        unsafe { std::ptr::write_bytes(dst as *mut u8, 5, n) };
        crate::watch::wrote(dst, n);
        batch.add(&a, a_at, LEN);
        batch.flush();
        crate::watch::ask_once_end();
        assert!(batch.refreshes.is_empty() && batch.index.is_empty());
        let mut a_now = vec![3; LEN];
        a_now[PAGE + 64..PAGE + 64 + n].fill(5);
        assert_eq!(title_bytes(a_at), a_now);
        assert_eq!(held(a_data), a_now, "the refresh after the write has what it put");
        assert_eq!(held(b_data), vec![4; LEN], "the pending refresh got the title's bytes at the last flush");
    }

    #[test]
    fn a_title_write_flushes_copies_of_its_pages_at_other_addresses() {
        let _view = crate::watch::one_view_test();
        let _one = one_submission();
        const LEN: usize = 4 * PAGE;
        let (first, second) = unsafe {
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, LEN as u32, std::ptr::null());
            let first = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, LEN).Value as usize;
            let second = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, LEN).Value as usize;
            assert!(first != 0 && second != 0);
            crate::title_memory_section(section as usize, LEN as u64, true);
            for at in [first, second] {
                crate::title_memory_remapped(at, LEN);
                crate::title_memory_view(at, LEN, section as usize, 0);
            }
            (first, second)
        };
        let (dst, n) = (first + PAGE + 64, 256);
        assert!(
            crate::watch::elsewhere_blocks(dst, n).contains(&(second + PAGE)),
            "the runtime's views name the written block at the other address"
        );
        let (a_data, b_data) = (memory(LEN), memory(LEN));
        let a = Shadow::unbacked(first as u64, a_data, LEN as u64, false);
        let b = Shadow::unbacked(second as u64, b_data, LEN as u64, false);
        let held = |data: *mut u8| unsafe { std::slice::from_raw_parts(data, LEN).to_vec() };
        unsafe { std::ptr::write_bytes(first as *mut u8, 1, LEN) };
        a.update(first, LEN);
        b.update(second, LEN);
        unsafe { std::ptr::write_bytes(first as *mut u8, 3, LEN) };
        crate::watch::ask_once(&[(first, first + LEN), (second, second + LEN)]);
        let mut batch = Batch::default();
        batch.add(&a, first, LEN);
        batch.add(&b, second, LEN);
        batch.title_wrote_as(true, dst, n);
        assert!(batch.refreshes.is_empty(), "both copies show the written page");
        unsafe { std::ptr::write_bytes(dst as *mut u8, 5, n) };
        crate::watch::wrote(dst, n);
        batch.flush();
        crate::watch::ask_once_end();
        assert_eq!(held(a_data), vec![3; LEN]);
        assert_eq!(held(b_data), vec![3; LEN], "the copy of the other view holds the bytes of before the write");
    }

    #[test]
    fn scoped_title_writes_end_as_writes_that_flush_everything() {
        let _view = crate::watch::one_view_test();
        let _one = one_submission();
        const LEN: usize = 16 * PAGE;
        let region = title(LEN, false);
        let spans = [(0, 4 * PAGE), (4 * PAGE, 3 * PAGE + 100), (8 * PAGE + 50, 2 * PAGE), (10 * PAGE, 6 * PAGE), (2 * PAGE, 9 * PAGE)];
        let mut random = Random(0x9E37_79B9_7F4A_7C15);
        let set = |at: usize, bytes: &[u8]| unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len()) };
        let get = |at: usize, n: usize| unsafe { std::slice::from_raw_parts(at as *const u8, n).to_vec() };
        for round in 0..24 {
            enum S {
                Refresh(usize, usize, usize),
                Write(usize, Vec<u8>),
            }
            let start: Vec<u8> = (0..LEN).map(|_| random.below(256) as u8).collect();
            let ahead: Vec<bool> = spans.iter().map(|_| random.below(2) == 0).collect();
            let steps: Vec<S> = (0..24)
                .map(|_| {
                    if random.below(3) == 0 {
                        let n = 1 + random.below(3000);
                        let at = random.below(LEN - n);
                        S::Write(at, (0..n).map(|_| random.below(256) as u8).collect())
                    } else {
                        let c = random.below(spans.len());
                        let from = random.below(spans[c].1);
                        S::Refresh(c, from, 1 + random.below(spans[c].1 - from))
                    }
                })
                .collect();
            let mut ends = Vec::new();
            for scoped in [false, true] {
                set(region, &start);
                let copies: Vec<(Arc<Shadow>, *mut u8)> = spans
                    .iter()
                    .map(|&(at, n)| {
                        let data = memory(n);
                        let shadow = Shadow::unbacked((region + at) as u64, data, n as u64, false);
                        shadow.update(region + at, n);
                        (shadow, data)
                    })
                    .collect();
                for k in 0..4 {
                    let at = region + random_at(round * 8 + k, LEN - 64);
                    set(at, &[round as u8 ^ 0x5a; 64]);
                }
                crate::watch::ask_once(&[(region, region + LEN)]);
                let mut batch = Batch::default();
                for (c, (shadow, _)) in copies.iter().enumerate() {
                    if ahead[c] {
                        let (at, n) = spans[c];
                        shadow.update(region + at, n);
                        batch.ahead.insert(Arc::as_ptr(shadow) as usize, (region + at, region + at + n));
                    }
                }
                for step in &steps {
                    match step {
                        S::Refresh(c, from, n) => batch.add(&copies[*c].0, region + spans[*c].0 + from, *n),
                        S::Write(at, bytes) => {
                            batch.title_wrote_as(scoped, region + at, bytes.len());
                            set(region + at, bytes);
                            crate::watch::wrote(region + at, bytes.len());
                        }
                    }
                }
                batch.flush();
                crate::watch::ask_once_end();
                ends.push(copies.iter().zip(spans).map(|((_, data), (_, n))| get(*data as usize, n)).collect::<Vec<_>>());
            }
            assert!(ends[0] == ends[1], "round {round}: the copies differ");
        }
    }

    fn random_at(seed: usize, below: usize) -> usize {
        Random((seed as u64).wrapping_mul(0x2545_F491_4F6C_DD1D) | 1).below(below)
    }

    #[test]
    fn refreshed_ranges_hold_title_memory() {
        let mut random = Random(0x1234_5678_9ABC_DEF1);
        const LEN: usize = 24 * PAGE;
        let regions = [title(LEN, false), title(LEN, true)];
        let mut copies = Vec::new();
        for &region in &regions {
            for (from, to) in [(0, LEN), (100, LEN - 5000), (3 * PAGE + 777, 9 * PAGE + 10), (8 * PAGE, 8 * PAGE + 300), (PAGE, 20 * PAGE)] {
                let data = memory(to - from);
                copies.push((Shadow::unbacked((region + from) as u64, data, (to - from) as u64, false), data));
            }
        }
        let byte = |at: usize| unsafe { (at as *const u8).read_volatile() };
        for round in 0..600 {
            for _ in 0..random.below(4) {
                let at = regions[random.below(2)] + random.below(LEN - 64);
                let n = 1 + random.below(60);
                if random.below(3) == 0 {
                    let was: Vec<u8> = (0..n).map(|i| byte(at + i)).collect();
                    let now: Vec<u8> = was.iter().map(|b| if random.below(2) == 0 { *b } else { random.below(256) as u8 }).collect();
                    Shadow::put(at, &was, &now);
                    assert!(now.iter().enumerate().all(|(i, &b)| byte(at + i) == b), "not put");
                    continue;
                }
                for i in 0..n {
                    unsafe { ((at + i) as *mut u8).write_volatile(random.below(256) as u8) };
                }
            }
            let mut ranges = Vec::new();
            for (shadow, _) in &copies {
                if random.below(3) == 0 {
                    continue;
                }
                let (start, len) = shadow.span();
                let (start, len) = (start as usize, len as usize);
                let from = if random.below(2) == 0 { 0 } else { random.below(len) };
                let n = if random.below(2) == 0 { len - from } else { 1 + random.below(len - from) };
                ranges.push((shadow.clone(), start + from, n));
            }
            if ranges.is_empty() {
                continue;
            }
            let flushes = 1 + random.below(3);
            submission(&ranges, flushes);
            for (shadow, at, n) in &ranges {
                let data = copies.iter().find(|c| Arc::ptr_eq(&c.0, shadow)).unwrap().1;
                let start = shadow.span().0 as usize;
                let same = unsafe {
                    std::slice::from_raw_parts(*at as *const u8, *n) == std::slice::from_raw_parts(data.add(at - start), *n)
                };
                assert!(same, "round {round}: {at:#x}+{n:#x} of a copy at {start:#x}; first byte {}", byte(*at));
            }
        }
    }

    #[test]
    fn askings_of_other_threads_beside_a_submission() {
        const LEN: usize = 32 * PAGE;
        let mut random = Random(0x2468_1357_ACE0_BDF9);
        let regions = [title(LEN, false), title(LEN, true)];
        let elsewhere = title(LEN, false);
        unsafe {
            for r in regions.into_iter().chain([elsewhere]) {
                std::ptr::write_bytes(r as *mut u8, 1, LEN);
            }
        }
        let cut = |spans: &[(usize, usize)]| -> Vec<(Arc<Shadow>, *mut u8, usize, usize)> {
            regions
                .iter()
                .flat_map(|&region| {
                    spans.iter().map(move |&(from, to)| {
                        let data = memory(to - from);
                        (Shadow::unbacked((region + from) as u64, data, (to - from) as u64, false), data, region + from, to - from)
                    })
                })
                .collect()
        };
        let ours = cut(&(0..8).map(|i| (i * 4 * PAGE, (i + 1) * 4 * PAGE)).collect::<Vec<_>>());
        let theirs = cut(&[(100, 6 * PAGE + 9), (6 * PAGE + 9, 19 * PAGE), (19 * PAGE, LEN - 3), (3 * PAGE, 4 * PAGE + 1)]);
        let ranges: Vec<(Arc<Shadow>, usize, usize)> = ours.iter().map(|c| (c.0.clone(), c.2, c.3)).collect();
        let same = |c: &(Arc<Shadow>, *mut u8, usize, usize)| unsafe {
            std::slice::from_raw_parts(c.2 as *const u8, c.3) == std::slice::from_raw_parts(c.1, c.3)
        };
        let stop = std::sync::atomic::AtomicBool::new(false);
        struct Stop<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        const ROUNDS: usize = 300;
        struct Sent<T>(T);
        unsafe impl<T> Send for Sent<T> {}
        unsafe impl<T> Sync for Sent<T> {}
        let theirs = Sent(theirs);
        std::thread::scope(|s| {
            s.spawn(|| {
                let mut n = 0usize;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let at = elsewhere + (n * 7 % 31) * PAGE;
                    unsafe { (at as *mut u8).write_volatile(n as u8) };
                    let _ = crate::watch::writes(at, at + PAGE, false);
                    n += 1;
                }
            });
            let _stop = Stop(&stop);
            for round in 0..ROUNDS {
                for _ in 0..1 + random.below(8) {
                    let at = regions[random.below(2)] + random.below(LEN - 64);
                    for i in 0..1 + random.below(60) {
                        unsafe { ((at + i) as *mut u8).write_volatile(random.below(256) as u8) };
                    }
                }
                std::thread::scope(|s| {
                    let theirs = &theirs;
                    s.spawn(move || {
                        for c in &theirs.0 {
                            c.0.update(c.2, c.3);
                        }
                    });
                    submission(&ranges, 1 + random.below(3));
                });
                for c in &ours {
                    assert!(same(c), "round {round}: a copy the submission refreshed at {:#x}+{:#x} differs", c.2, c.3);
                }
                for c in &theirs.0 {
                    assert!(same(c), "round {round}: a copy refreshed beside it at {:#x}+{:#x} differs", c.2, c.3);
                }
            }
        });
    }

    struct Carded {
        shadow: Arc<Shadow>,
        data: usize,
        start: usize,
        len: usize,
        card: std::sync::Mutex<(u64, u64, Vec<u8>)>,
        flying: std::sync::atomic::AtomicBool,
        class: usize,
    }

    impl Carded {
        fn new(start: usize, len: usize, class: usize) -> Carded {
            let data = memory(len);
            Carded {
                shadow: Shadow::unbacked(start as u64, data, len as u64, true),
                data: data as usize,
                start,
                len,
                card: std::sync::Mutex::new((0, 0, vec![0; len])),
                flying: std::sync::atomic::AtomicBool::new(false),
                class,
            }
        }

        fn send(&self) {
            let mut card = self.card.lock().unwrap();
            card.0 += 1;
            let (number, merged) = (card.0, card.1);
            for (a, b) in self.shadow.send_up(number, merged) {
                unsafe { std::ptr::copy_nonoverlapping((self.data + a) as *const u8, card.2[a..b].as_mut_ptr(), b - a) };
            }
        }
    }

    #[test]
    fn landings_title_writes_and_light_refreshes_at_once() {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        assert!(crate::safecopy::on());
        const LEN: usize = 24 * PAGE;
        let rounds: usize = std::env::var("LEILA_TEST_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(120);
        let region = title(LEN, true);
        let dword = |at: usize| unsafe { &*((region + at) as *const AtomicU32) };
        let carded = [Carded::new(region, LEN, 3), Carded::new(region + 4 * PAGE + 1000, LEN - 6 * PAGE - 4, 5)];
        let plain = {
            let (start, len) = (region + 700, LEN - 9000);
            let data = memory(len);
            (Shadow::unbacked(start as u64, data, len as u64, false), start, len, data as usize)
        };
        let mut undeclared = std::collections::HashMap::new();
        let exact = std::env::var_os("LEILA_SEND_CHANGED").is_some_and(|v| v != "0");
        let stop = AtomicBool::new(false);
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let still = std::sync::RwLock::new(());
        let (fly, flights) = std::sync::mpsc::channel::<(usize, Vec<(usize, usize)>, u32)>();
        std::thread::scope(|s| {
            for t in 0..2usize {
                let (stop, still) = (&stop, &still);
                s.spawn(move || {
                    let mut random = Random(0x7777_1234_0000_0001 + t as u64 * 0x1111);
                    let mut value = 0u32;
                    while !stop.load(Ordering::Relaxed) {
                        {
                            let _moving = still.read().unwrap();
                            for _ in 0..3 {
                                value += 1;
                                let at = random.below(LEN / 32) * 32 + 4 * (1 + t);
                                dword(at).store(value, Ordering::Relaxed);
                            }
                        }
                        std::thread::sleep(std::time::Duration::from_micros(20));
                    }
                });
            }
            {
                let (carded, stop) = (&carded, &stop);
                s.spawn(move || {
                    let _stop = Stop(stop);
                    while let Ok((which, ranges, value)) = flights.recv() {
                        let c = &carded[which];
                        let (after, now) = {
                            let card = c.card.lock().unwrap();
                            (card.0, card.2.clone())
                        };
                        let mut pieces = Vec::new();
                        for &(from, to) in &ranges {
                            let mut at = from;
                            while at < to {
                                let next = ((c.start + at) / PAGE * PAGE + PAGE - c.start).min(to);
                                pieces.push((at, next, now.as_ptr() as usize + at));
                                at = next;
                            }
                        }
                        let parts: Vec<_> = pieces.chunks(3).collect();
                        crate::land::each(parts.len(), &|i| {
                            let mut notes = crate::land::Notes::default();
                            unsafe { c.shadow.land_card(parts[i], after, &mut notes) };
                            notes.flush();
                        });
                        for &(from, to) in &ranges {
                            for at in (from..to).filter(|at| (c.start - region + at) % 32 == 4 * c.class) {
                                assert!(dword(c.start - region + at).load(Ordering::Relaxed) >= value, "not landed");
                            }
                        }
                        let done: Vec<_> = ranges.iter().map(|&(a, b)| (c.start + a, c.start + b)).collect();
                        c.shadow.copy_back_done(&done);
                        c.card.lock().unwrap().1 = after;
                        c.flying.store(false, Ordering::Release);
                    }
                });
            }
            let _stop = Stop(&stop);
            let mut random = Random(0xABCD_EF01_2345_6789);
            let check = |round: usize, random: &mut Random, quiet: bool| {
                for c in &carded {
                    if c.shadow.writes_pending() {
                        let mut runs = usize::MAX;
                        assert!(!c.shadow.merge_under_writes(c.start, c.len, &mut runs), "round {round}");
                    }
                }
                let mut ranges = Vec::new();
                for (shadow, start, len) in
                    carded.iter().map(|c| (&c.shadow, c.start, c.len)).chain([(&plain.0, plain.1, plain.2)])
                {
                    let (from, n) = match random.below(3) {
                        _ if quiet => (0, len),
                        0 => (0, len),
                        1 => (len / 3 / 4 * 4, len / 2 / 4 * 4),
                        _ => {
                            let from = random.below(len / 4) * 4;
                            (from, (4 + random.below((len - from) / 4) * 4).min(len - from))
                        }
                    };
                    ranges.push((shadow.clone(), start + from, n));
                }
                submission(&ranges, 1 + random.below(3));
                carded.iter().for_each(Carded::send);
            };
            let mut value = 1u32;
            for round in 0..rounds {
                check(round, &mut random, false);
                if exact {
                    let c = &carded[0];
                    let mut card = c.card.lock().unwrap();
                    for _ in 0..40 {
                        value += 1;
                        let at = random.below(LEN / 32) * 32 + 4 * 6;
                        card.2[at..at + 4].copy_from_slice(&value.to_le_bytes());
                        undeclared.insert(at, value);
                    }
                }
                for (which, c) in carded.iter().enumerate() {
                    if c.flying.swap(true, Ordering::Acquire) {
                        continue;
                    }
                    value += 1;
                    let mut ranges: Vec<(usize, usize)> = Vec::new();
                    let first = random.below(6) * PAGE / 2;
                    for k in 0..2 {
                        let from = first + k * 9 * PAGE + 4 * random.below(9000);
                        let to = (from + 4 * (1 + random.below(7 * PAGE / 4))).min(c.len);
                        if from < to {
                            ranges.push((from, to));
                        }
                    }
                    for &(from, to) in &ranges {
                        c.shadow.writing(c.start + from, to - from);
                    }
                    {
                        let mut card = c.card.lock().unwrap();
                        for &(from, to) in &ranges {
                            for at in (from..to).filter(|at| (c.start - region + at) % 32 == 4 * c.class) {
                                card.2[at..at + 4].copy_from_slice(&value.to_le_bytes());
                            }
                        }
                    }
                    fly.send((which, ranges, value)).unwrap();
                }
                if round % 20 != 19 {
                    continue;
                }
                let _still = still.write().unwrap();
                while carded.iter().any(|c| c.flying.load(Ordering::Acquire)) {
                    assert!(!stop.load(Ordering::Relaxed), "the landing thread failed");
                    std::thread::yield_now();
                }
                check(round, &mut random, true);
                let bytes = |at: usize, len: usize| unsafe { std::slice::from_raw_parts(at as *const u8, len) };
                let first = |a: &[u8], b: &[u8]| a.iter().zip(b).position(|(x, y)| x != y);
                for c in &carded {
                    let (held, there) = (bytes(c.data, c.len), bytes(c.start, c.len));
                    assert_eq!(first(held, there), None, "round {round}: a card copy's CPU side (class {})", c.class);
                    let card = c.card.lock().unwrap();
                    let mut side = card.2.clone();
                    if c.class == carded[0].class {
                        for (&at, &value) in &undeclared {
                            let on_card = u32::from_le_bytes(side[at..at + 4].try_into().unwrap());
                            assert_eq!(on_card, value, "round {round}: an older value at {at:#x}");
                            side[at..at + 4].copy_from_slice(&there[at..at + 4]);
                        }
                    }
                    assert_eq!(first(&side, there), None, "round {round}: a card copy's card side (class {})", c.class);
                }
                assert_eq!(first(bytes(plain.3, plain.2), bytes(plain.1, plain.2)), None, "round {round}: the other copy");
            }
            drop(fly);
        });
    }

    #[test]
    #[ignore]
    fn bytes_under_overlapping_ranges() {
        const BIG: usize = 174 << 20;
        let big = title(BIG, true);
        unsafe { std::ptr::write_bytes(big as *mut u8, 1, BIG) };
        let copy = Shadow::unbacked(big as u64, memory(BIG), BIG as u64, true);
        copy.update(big, BIG);
        copy.take_dirty();
        for i in 0..40 {
            copy.writing(big + i * 5920, BIG - i * 5920);
        }
        let mut best = f64::MAX;
        for round in 0..30 {
            for i in 0..12 {
                unsafe { ((big + (i * 211 + round) % 2700 * PAGE + 64) as *mut u8).write_volatile(round as u8) };
            }
            let started = std::time::Instant::now();
            let mut runs = usize::MAX;
            assert!(!copy.merge_under_writes(big, BIG, &mut runs));
            best = best.min(started.elapsed().as_secs_f64() * 1e3);
            copy.take_dirty();
        }
        println!("LEILA_LIGHT_REFRESH {}: best {best:.3} ms", crate::watch::light());
    }

    #[test]
    fn unchanged_ranges_are_known() {
        for view in [false, true] {
            let region = title(8 * PAGE, view);
            unsafe { std::ptr::write_bytes(region as *mut u8, 1, 8 * PAGE) };
            let data = memory(8 * PAGE);
            let copy = Shadow::unbacked(region as u64, data, (8 * PAGE) as u64, false);
            let (at, len) = (region + 500, 5 * PAGE);
            let look = |expected: bool, what: &str| {
                let _one = one_submission();
                let mut known = false;
                for _ in 0..100 {
                    crate::watch::ask_once(&[(at, at + len), (region + 7 * PAGE, region + 8 * PAGE)]);
                    known = copy.nothing_new(at, len);
                    if known || !expected {
                        break;
                    }
                }
                assert_eq!(known, expected, "view {view}: {what}");
                let copied = copy.update(at, len);
                crate::watch::ask_once_end();
                copied
            };
            assert_eq!(look(false, "never taken"), len);
            assert_eq!(look(true, "taken"), 0);
            assert_eq!(look(true, "taken"), 0);
            unsafe { ((region + 600) as *mut u8).write_volatile(1) };
            assert_eq!(look(false, "written at its end"), if view { PAGE } else { 4096 } - 500);
            assert_eq!(look(true, "taken again"), 0);
            unsafe { ((region + 5 * PAGE + 600) as *mut u8).write_volatile(1) };
            assert_eq!(look(false, "written on its last page"), 500);
            assert!(!copy.nothing_new(region, 6 * PAGE));
        }
    }

    #[test]
    fn only_what_differs_goes_up() {
        let region = title(4 * PAGE, true);
        let data = memory(4 * PAGE);
        let copy = Shadow::unbacked(region as u64, data, (4 * PAGE) as u64, true);
        copy.update(region, 4 * PAGE);
        assert_eq!(copy.take_dirty(), [(0, 4 * PAGE)], "all of it, though zeros are no change");
        crate::watch::landing(region + PAGE + 640, 64);
        unsafe {
            std::ptr::write_bytes((region + PAGE + 640) as *mut u8, 7, 64);
            std::ptr::write_bytes(data.add(PAGE + 640), 7, 64);
        }
        copy.update(region, 4 * PAGE);
        let again = copy.take_dirty();
        unsafe {
            ((region + 2 * PAGE + 129) as *mut u8).write_volatile(9);
            ((region + 2 * PAGE + 136) as *mut u32).write_volatile(9);
            ((region + 2 * PAGE + 140) as *mut u32).write_volatile(9);
            ((region + 2 * PAGE + 132) as *mut u32).write_volatile(0);
        }
        copy.update(region, 4 * PAGE);
        let written = copy.take_dirty();
        if std::env::var_os("LEILA_SEND_CHANGED").is_some_and(|v| v != "0") {
            assert_eq!(again, []);
            assert_eq!(written, [(2 * PAGE + 128, 2 * PAGE + 132), (2 * PAGE + 136, 2 * PAGE + 144)]);
        } else {
            assert_eq!(again, [(PAGE, 2 * PAGE)]);
            assert_eq!(written, [(2 * PAGE, 3 * PAGE)]);
        }
        assert_eq!(unsafe { data.add(2 * PAGE + 129).read() }, 9);
    }

    #[test]
    #[ignore]
    fn frame_of_refreshes() {
        let mut random = Random(0x9876_5432_1234_5671);
        const EACH: usize = 224 << 10;
        const BIG: usize = 174 << 20;
        let watched = title(3000 * EACH, false);
        let holes = std::env::var_os("LEILA_BENCH_HOLES").is_none_or(|v| v != "0");
        let views = if holes { with_holes(1400 * EACH / PAGE) } else { title(1400 * EACH, true) };
        let there = |at: usize| !holes || (at - views) / PAGE % 4 != 3;
        let big = title(BIG, true);
        unsafe {
            std::ptr::write_bytes(watched as *mut u8, 1, 3000 * EACH);
            for at in (views..views + 1400 * EACH).step_by(PAGE).filter(|&at| there(at)) {
                std::ptr::write_bytes(at as *mut u8, 1, PAGE);
            }
            std::ptr::write_bytes(big as *mut u8, 1, BIG);
        }
        let mut small = Vec::new();
        for i in 0..4400 {
            let (start, at) = if i < 3000 { (watched, i * EACH) } else { (views, (i - 3000) * EACH) };
            let data = memory(EACH);
            small.push((Shadow::unbacked((start + at) as u64, data, EACH as u64, false), start + at + 4000, EACH - 9000));
        }
        let heap = (Shadow::unbacked(big as u64, memory(BIG), BIG as u64, true), big, BIG);
        let lands = Shadow::unbacked(big as u64, memory(BIG), BIG as u64, true);
        let (mut best, mut asking) = ([f64::MAX; 2], [0f64; 2]);
        let (mut sum, mut landing) = (0.0, 0.0);
        const FRAMES: usize = 12;
        for frame in 0..FRAMES {
            let mut took = [0f64; 2];
            for i in 0..30 {
                for _ in 0..9 {
                    let at = views + random.below(1400 * EACH / 8) * 8;
                    if there(at) {
                        unsafe { (at as *mut u64).write_volatile(frame as u64) };
                    }
                }
                for _ in 0..60 {
                    let at = watched + random.below(3000 * EACH / 8) * 8;
                    unsafe { (at as *mut u64).write_volatile(frame as u64) };
                }
                let first = random.below(BIG / PAGE - 60);
                let lands = lands.clone();
                let land = std::thread::spawn(move || {
                    let now = vec![frame as u8 ^ i as u8 ^ 0x55; PAGE];
                    let started = std::time::Instant::now();
                    for pieces in (first..first + 55).collect::<Vec<_>>().chunks(4) {
                        let pieces: Vec<_> =
                            pieces.iter().map(|p| (p * PAGE + 8, (p + 1) * PAGE - 8, now.as_ptr() as usize)).collect();
                        let mut notes = crate::land::Notes::default();
                        unsafe { lands.land_card(&pieces, 0, &mut notes) };
                        notes.flush();
                    }
                    started.elapsed().as_secs_f64() * 1e3
                });
                let ranges: Vec<(Arc<Shadow>, usize, usize)> = if i == 0 {
                    small.iter().cloned().chain([heap.clone()]).collect()
                } else {
                    (0..60).map(|_| small[random.below(4400)].clone()).chain([heap.clone()]).collect()
                };
                let started = std::time::Instant::now();
                submission(&ranges, 3);
                took[usize::from(i != 0)] += started.elapsed().as_secs_f64() * 1e3;
                let put = land.join().unwrap();
                if frame >= 2 {
                    landing += put;
                }
                heap.0.take_dirty();
            }
            if frame >= 2 {
                sum += took[0] + took[1];
                for k in 0..2 {
                    best[k] = best[k].min(took[k]);
                    asking[k] += took[k];
                }
            }
        }
        println!(
            "LEILA_LIGHT_REFRESH {}: a frame's refreshes {:.2} ms in the mean; the submission of all copies {:.2} (best {:.2}), the 29 \
             others {:.2} (best {:.2}); the landing thread's puts {:.2}",
            crate::watch::light(),
            sum / (FRAMES - 2) as f64,
            asking[0] / (FRAMES - 2) as f64,
            best[0],
            asking[1] / (FRAMES - 2) as f64,
            best[1],
            landing / (FRAMES - 2) as f64,
        );
        #[cfg(feature = "diagnostics")]
        println!("per frame, as `crate::watch::asks`: {:?}", crate::watch::asks().map(|n| n / FRAMES as u64));
    }

    #[test]
    fn chunked_nothing_new_with_matches_individual() {
        let _view = crate::watch::one_view_test();
        let _one = one_submission();
        const STRIDE: usize = 3 * PAGE;
        let watched = title(4 * STRIDE, false);
        let views = title(4 * STRIDE, true);
        unsafe {
            std::ptr::write_bytes(watched as *mut u8, 0x11, 4 * STRIDE);
            std::ptr::write_bytes(views as *mut u8, 0x22, 4 * STRIDE);
        }

        let make = |base: usize, slot: usize| {
            let start = base + slot * STRIDE;
            let data = memory(STRIDE);
            (Shadow::unbacked(start as u64, data, STRIDE as u64, false), start, data)
        };
        let (w_clean, w_clean_at, _) = make(watched, 0);
        let (w_part, w_part_at, _) = make(watched, 1);
        let (w_dirty, w_dirty_at, w_dirty_data) = make(watched, 2);
        let (w_fresh, w_fresh_at, _) = make(watched, 3);
        let (g_clean, g_clean_at, _) = make(views, 0);
        let (g_part, g_part_at, _) = make(views, 1);
        let (g_dirty, g_dirty_at, g_dirty_data) = make(views, 2);
        let (w_empty, w_empty_at, _) = make(watched, 0);

        let entries: Vec<(Arc<Shadow>, usize, usize)> = vec![
            (w_clean.clone(), w_clean_at, w_clean_at + 2 * PAGE),
            (w_part.clone(), w_part_at + 1234, w_part_at + 2 * PAGE + 567),
            (w_dirty.clone(), w_dirty_at, w_dirty_at + 2 * PAGE),
            (w_fresh.clone(), w_fresh_at, w_fresh_at + PAGE),
            (g_clean.clone(), g_clean_at, g_clean_at + 2 * PAGE),
            (g_part.clone(), g_part_at + 4000, g_part_at + 2 * PAGE + 123),
            (g_dirty.clone(), g_dirty_at, g_dirty_at + 2 * PAGE),
            (w_empty.clone(), w_empty_at + STRIDE, w_empty_at + STRIDE + 64),
        ];

        for (i, (shadow, from, to)) in entries.iter().enumerate() {
            if i != 3 {
                shadow.update(*from, *to - *from);
            }
        }
        for &i in &[4, 5, 6] {
            let (shadow, from, to) = &entries[i];
            shadow.update(*from, *to - *from);
        }

        unsafe {
            ((w_dirty_at + PAGE + 16) as *mut u32).write_volatile(0xCAFE_BABE);
            ((g_dirty_at + PAGE + 32) as *mut u32).write_volatile(0xDEAD_BEEF);
        }

        let ask_ranges: Vec<(usize, usize)> = entries.iter().map(|&(_, from, to)| (from, to)).collect();
        crate::watch::ask_once(&ask_ranges);

        let expected: Vec<bool> = entries.iter().map(|(s, from, to)| s.nothing_new(*from, *to - *from)).collect();
        assert_eq!(
            expected,
            [true, true, false, false, true, true, false, true],
            "unexpected baseline nothing_new classification: {expected:?}"
        );

        let mut ahead_snap = Vec::new();
        crate::watch::ahead_snapshot_into(&mut ahead_snap);
        let with_snap: Vec<bool> =
            entries.iter().map(|(s, from, to)| s.nothing_new_with(&ahead_snap, *from, *to - *from)).collect();
        assert_eq!(with_snap, expected, "nothing_new_with diverged from Shadow::nothing_new");

        let sifted = super::sift_spans(entries.clone(), &ahead_snap);
        let kept_ptrs: Vec<usize> = sifted.iter().map(|e| Arc::as_ptr(&e.0) as usize).collect();
        let expected_dirty_ptrs: Vec<usize> = entries
            .iter()
            .zip(&expected)
            .filter(|(_, same)| !**same)
            .map(|(e, _)| Arc::as_ptr(&e.0) as usize)
            .collect();
        assert_eq!(kept_ptrs, expected_dirty_ptrs);

        let mut batch = Batch::default();
        for _ in 0..40 {
            batch.refreshes.extend(entries.iter().cloned());
        }
        assert!(batch.refreshes.len() > 256);
        let cap_before = batch.refreshes.capacity();
        batch.flush();
        assert!(batch.refreshes.is_empty());
        assert!(batch.refreshes.capacity() >= cap_before, "Batch::flush dropped refreshes capacity");

        let got_watched = unsafe { (w_dirty_data.add(PAGE + 16) as *const u32).read() };
        let got_guarded = unsafe { (g_dirty_data.add(PAGE + 32) as *const u32).read() };
        assert_eq!(got_watched, 0xCAFE_BABE, "chunked flush did not update dirty watched copy");
        assert_eq!(got_guarded, 0xDEAD_BEEF, "chunked flush did not update dirty guarded copy");

        crate::watch::ask_once_end();
    }

    #[test]
    fn refresh_front_zero_arc_matches_and_runs_due() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let _view = crate::watch::one_view_test();
        let _one = one_submission();
        const STRIDE: usize = 2 * PAGE;
        let watched = title(4 * STRIDE, false);
        let views = title(4 * STRIDE, true);
        unsafe {
            std::ptr::write_bytes(watched as *mut u8, 0x33, 4 * STRIDE);
            std::ptr::write_bytes(views as *mut u8, 0x44, 4 * STRIDE);
        }

        let make = |base: usize, slot: usize| {
            let start = base + slot * STRIDE;
            let data = memory(STRIDE);
            let s = Shadow::unbacked(start as u64, data, STRIDE as u64, false);
            s.update(start, STRIDE);
            (s, start, start + STRIDE, data)
        };
        let mut copies = Vec::new();
        for slot in 0..4 {
            copies.push(make(watched, slot));
        }
        for slot in 0..4 {
            let entry = make(views, slot);
            entry.0.update(entry.1, STRIDE);
            copies.push(entry);
        }

        let mut batch = Batch::default();
        for (i, (s, from, to, _)) in copies.iter().enumerate() {
            let key = Arc::as_ptr(s) as usize;
            batch.spans_at.insert(key, i);
            batch.spans.push((s.clone(), *from, *to));
        }

        unsafe {
            ((copies[1].1 + 64) as *mut u32).write_volatile(0x1122_3344);
            ((copies[5].1 + 96) as *mut u32).write_volatile(0x5566_7788);
        }
        let ask_ranges: Vec<(usize, usize)> = copies.iter().map(|&(_, from, to, _)| (from, to)).collect();
        crate::watch::ask_once(&ask_ranges);

        let mut ahead_snap = Vec::new();
        crate::watch::ahead_snapshot_into(&mut ahead_snap);
        let mut indexed: Vec<(usize, usize, usize)> =
            copies.iter().enumerate().map(|(i, &(_, from, to, _))| (i, from, to)).collect();
        super::sift_indexed(&mut indexed, &batch.spans, &ahead_snap);
        let dirty_indices: Vec<usize> = indexed.iter().map(|&(i, _, _)| i).collect();
        assert_eq!(dirty_indices, [1, 5], "sift_indexed kept wrong dirty subset");

        let counts_before: Vec<usize> = copies.iter().map(|(s, ..)| Arc::strong_count(s)).collect();
        for (s, from, to, _) in &copies {
            batch.front_spans.push((Arc::as_ptr(s) as usize, *from, *to));
        }
        batch.refresh_front_spans::<()>(&mut [], |_| 0, &|_| {});
        let counts_after: Vec<usize> = copies.iter().map(|(s, ..)| Arc::strong_count(s)).collect();
        assert_eq!(counts_after, counts_before, "refresh_front_spans leaked Arc<Shadow> references");
        assert_eq!(batch.ahead.len(), copies.len(), "self.ahead must record clean and dirty spans alike");
        assert_eq!(batch.front_dirty.len(), 2, "only dirty spans should enter front_dirty");
        let dirty_cap = batch.front_dirty.capacity();
        assert!(dirty_cap >= 2);
        for (s, from, to, _) in &copies {
            batch.add(s, *from, *to - *from);
        }
        assert!(batch.refreshes.is_empty(), "Batch::add did not skip spans recorded in self.ahead");

        assert_eq!(unsafe { (copies[1].3.add(64) as *const u32).read() }, 0x1122_3344);
        assert_eq!(unsafe { (copies[5].3.add(96) as *const u32).read() }, 0x5566_7788);
        crate::watch::ask_once_end();

        unsafe {
            ((copies[2].1 + 128) as *mut u32).write_volatile(0xAABB_CCDD);
            ((copies[6].1 + 160) as *mut u32).write_volatile(0xEEFF_0011);
        }
        crate::watch::ask_once(&ask_ranges);
        batch.ahead.clear();
        for (s, from, to, _) in &copies {
            batch.front_spans.push((Arc::as_ptr(s) as usize, *from, *to));
        }
        let mut fake_due: Vec<(usize, AtomicUsize)> =
            (0..5).map(|i| ((i + 1) * 4096, AtomicUsize::new(0))).collect();
        batch.refresh_front_spans(&mut fake_due, |d| d.0, &|d| {
            d.1.fetch_add(1, Ordering::Relaxed);
        });
        assert!(batch.front_dirty.capacity() >= dirty_cap, "front_dirty capacity was not reused");
        for (i, (_, hits)) in fake_due.iter().enumerate() {
            assert_eq!(hits.load(Ordering::Relaxed), 1, "due item {i} was not refreshed exactly once");
        }
        assert_eq!(unsafe { (copies[2].3.add(128) as *const u32).read() }, 0xAABB_CCDD);
        assert_eq!(unsafe { (copies[6].3.add(160) as *const u32).read() }, 0xEEFF_0011);

        crate::watch::ask_once_end();
    }

    #[test]
    #[ignore]
    fn frame_of_refresh_front() {
        let _view = crate::watch::one_view_test();
        let _one = one_submission();
        let mut random = Random(0x1357_2468_9ACE_BDF1);
        const TOTAL: usize = 1000;
        const WATCHED: usize = 600;
        const VIEWS: usize = TOTAL - WATCHED;
        const EACH: usize = PAGE;
        const SUBS: usize = 30;
        const SPANS_PER_SUB: usize = 200;
        const DIRTY_PER_SUB: usize = 34;
        const WARMUP: usize = 5;
        const FRAMES: usize = 40;

        let watched = title(WATCHED * EACH, false);
        let views = title(VIEWS * EACH, true);
        unsafe {
            std::ptr::write_bytes(watched as *mut u8, 0x11, WATCHED * EACH);
            std::ptr::write_bytes(views as *mut u8, 0x22, VIEWS * EACH);
        }

        let mut copies: Vec<(Arc<Shadow>, usize, usize)> = Vec::with_capacity(TOTAL);
        for i in 0..TOTAL {
            let at = if i < WATCHED { watched + i * EACH } else { views + (i - WATCHED) * EACH };
            let data = memory(EACH);
            let s = Shadow::unbacked(at as u64, data, EACH as u64, false);
            s.update(at, EACH);
            if i >= WATCHED {
                s.update(at, EACH);
            }
            copies.push((s, at, at + EACH));
        }

        let mut batch = Batch::default();
        for (i, (s, from, to)) in copies.iter().enumerate() {
            let key = Arc::as_ptr(s) as usize;
            batch.spans_at.insert(key, i);
            batch.spans.push((s.clone(), *from, *to));
        }
        let ask_ranges: Vec<(usize, usize)> = copies.iter().map(|&(_, from, to)| (from, to)).collect();

        let mut sum_ms = 0.0f64;
        let mut best_ms = f64::MAX;
        let mut clean_sum_ms = 0.0f64;
        for frame in 0..FRAMES {
            let mut frame_ms = 0.0f64;
            let mut clean_ms = 0.0f64;
            for sub in 0..SUBS {
                let base = (sub * 31 + frame * 17) % TOTAL;
                for d in 0..DIRTY_PER_SUB {
                    let idx = (base + d * 5) % TOTAL;
                    let at = copies[idx].1 + random.below(EACH / 8) * 8;
                    unsafe { (at as *mut u64).write_volatile((frame * SUBS + sub) as u64) };
                }
                crate::watch::ask_once(&ask_ranges);
                batch.ahead.clear();
                batch.front_spans.clear();
                for k in 0..SPANS_PER_SUB {
                    let idx = (base + k) % TOTAL;
                    let (ref s, from, to) = copies[idx];
                    batch.front_spans.push((Arc::as_ptr(s) as usize, from, to));
                }
                let t0 = std::time::Instant::now();
                batch.refresh_front_spans::<()>(&mut [], |_| 0, &|_| {});
                frame_ms += t0.elapsed().as_secs_f64() * 1e3;

                batch.ahead.clear();
                batch.front_spans.clear();
                for k in 0..SPANS_PER_SUB {
                    let idx = (base + k) % TOTAL;
                    let (ref s, from, to) = copies[idx];
                    batch.front_spans.push((Arc::as_ptr(s) as usize, from, to));
                }
                let t1 = std::time::Instant::now();
                batch.refresh_front_spans::<()>(&mut [], |_| 0, &|_| {});
                clean_ms += t1.elapsed().as_secs_f64() * 1e3;

                crate::watch::ask_once_end();
            }
            if frame >= WARMUP {
                sum_ms += frame_ms;
                best_ms = best_ms.min(frame_ms);
                clean_sum_ms += clean_ms;
            }
        }
        let measured = (FRAMES - WARMUP) as f64;
        println!(
            "refresh_front (6000 spans/frame, 83% noop): {:.3} ms/frame mean (best {:.3} ms); 100%-noop pass: {:.3} ms/frame",
            sum_ms / measured,
            best_ms,
            clean_sum_ms / measured,
        );
    }
}

#[cfg(test)]
mod batch {
    use super::Batch;
    use std::sync::Arc;

    #[test]
    fn a_texture_is_checked_once_per_submission() {
        let mut batch = Batch::default();
        let (a, b) = (Arc::new([0u8; 16]), Arc::new([0u8; 16]));
        assert!(batch.texture_due(&a));
        assert!(batch.texture_due(&b));
        assert!(!batch.texture_due(&a));
        assert!(!batch.texture_due(&a.clone()));
        assert!(!batch.texture_due(&b));
    }

    #[test]
    fn title_writes_make_textures_due_again() {
        let mut batch = Batch::default();
        let a = Arc::new(1u32);
        assert!(batch.texture_due(&a));
        assert!(!batch.texture_due(&a));
        batch.title_written();
        assert!(batch.texture_due(&a));
        assert!(!batch.texture_due(&a));
        let mut next = Batch::default();
        assert!(next.texture_due(&a));
    }

    #[test]
    fn scoped_title_writes_invalidate_only_overlapping_entries() {
        let mut batch = Batch::default();
        let (a, b, c) = (Arc::new(1u32), Arc::new(2u32), Arc::new(3u32));
        assert!(batch.texture_due_range(&a, 0x10_0000, 0x1_0000));
        assert!(batch.texture_due_range(&b, 0x20_0000, 0x1_0000));
        assert!(batch.texture_due_range(&c, 0x30_0000, 0x1_0000));
        batch.ahead.insert(1, (0x10_0000, 0x11_0000));
        batch.ahead.insert(2, (0x20_0000, 0x21_0000));
        batch.ahead.insert(3, (0x30_0000, 0x31_0000));

        batch.invalidate_written(0x10_2000, 0x1000, &[0x30_0000]);
        assert!(batch.texture_due_range(&a, 0x10_0000, 0x1_0000));
        assert!(!batch.texture_due_range(&b, 0x20_0000, 0x1_0000));
        assert!(batch.texture_due_range(&c, 0x30_0000, 0x1_0000));
        assert!(!batch.ahead.contains_key(&1));
        assert!(batch.ahead.contains_key(&2));
        assert!(!batch.ahead.contains_key(&3));
    }

    #[test]
    #[ignore = "benchmark"]
    fn texture_checks_per_submission() {
        const TEXTURES: usize = 48;
        const SIZE: usize = 4 << 20;
        const LISTS: usize = 12;
        let textures: Vec<Arc<Vec<u8>>> = (0..TEXTURES)
            .map(|t| Arc::new((0..SIZE).map(|i| (i * 31 + t) as u8).collect()))
            .collect();
        let submit = |dedupe: bool| {
            let mut batch = Batch::default();
            let mut hashed = 0usize;
            let started = std::time::Instant::now();
            for _ in 0..LISTS {
                for t in &textures {
                    if !dedupe || batch.texture_due(t) {
                        std::hint::black_box(blake3::hash(t));
                        hashed += 1;
                    }
                }
            }
            (started.elapsed(), hashed)
        };
        submit(false);
        let (before, n_before) = submit(false);
        let (after, n_after) = submit(true);
        assert_eq!((n_before, n_after), (TEXTURES * LISTS, TEXTURES));
        println!(
            "{LISTS} lists sampling {TEXTURES} textures of {} MiB: \
             before {n_before} hashes in {before:?}, after {n_after} in {after:?} ({:.1}x)",
            SIZE >> 20,
            before.as_secs_f64() / after.as_secs_f64()
        );
    }

    #[test]
    fn vram_idle_ms_scales_with_pressure() {
        let vram_idle_ms = |memory| super::vram_idle_for(memory, false);
        let keeps = |memory| super::vram_idle_for(memory, true);
        let gib = 1024 * 1024 * 1024;
        assert_eq!(keeps(Some([100, 67, 0, 0])), 600_000);
        assert_eq!(keeps(Some([100, 68, 0, 0])), 30_000);
        assert_eq!(keeps(Some([100, 75, 0, 0])), 2_500);
        assert_eq!(keeps(Some([100, 85, 0, 0])), 1_000);
        assert_eq!(keeps(None), 5_000);
        assert_eq!(vram_idle_ms(Some([10 * gib, 0, 0, 0])), 5_000);
        assert_eq!(vram_idle_ms(Some([10 * gib, 7 * gib, 0, 0])), 5_000);
        assert_eq!(vram_idle_ms(Some([100, 74, 0, 0])), 5_000);
        assert_eq!(vram_idle_ms(Some([100, 75, 0, 0])), 2_500);
        assert_eq!(vram_idle_ms(Some([100, 84, 0, 0])), 2_500);
        assert_eq!(vram_idle_ms(Some([100, 85, 0, 0])), 1_000);
        assert_eq!(vram_idle_ms(Some([10 * gib, 12 * gib, 0, 0])), 1_000);
        assert_eq!(vram_idle_ms(None), 5_000);
        assert_eq!(vram_idle_ms(Some([0, 100, 0, 0])), 5_000);
    }

    #[test]
    fn textures_are_kept_while_the_card_has_room() {
        use super::vram_keep;
        let gib = 1 << 30;
        assert_eq!(vram_keep(100 * gib, 87 * gib).0, 600_000);
        let (ms, bytes) = vram_keep(100 * gib, 90 * gib);
        assert_eq!((ms, bytes), (5_000, 5 * gib));
        assert_eq!(vram_keep(100 * gib, 120 * gib), (1_500, 35 * gib));
        assert_eq!(vram_keep(0, 7).0, 5_000);
        use super::vram_keep_below;
        assert_eq!(vram_keep_below(100 * gib, 90 * gib, 93 * gib).0, 600_000);
        assert_eq!(vram_keep_below(100 * gib, 92 * gib, 93 * gib), (5_000, 4 * gib));
        assert_eq!(vram_keep_below(100 * gib, 99 * gib, 93 * gib), (1_500, 11 * gib));
    }

    #[test]
    fn ram_idle_ms_scales_with_pressure() {
        let ram_idle_ms = |avail| super::ram_idle_for(avail, false);
        assert_eq!(super::ram_idle_for(Some(12 << 30), true), 300_000);
        assert_eq!(super::ram_idle_for(Some((12 << 30) - 1), true), 10_000);
        assert_eq!(super::ram_idle_for(None, true), 10_000);
        let gib = 1024 * 1024 * 1024;
        assert_eq!(ram_idle_ms(Some(8 * gib)), 10_000);
        assert_eq!(ram_idle_ms(Some(4 * gib)), 10_000);
        assert_eq!(ram_idle_ms(Some(4 * gib - 1)), 5_000);
        assert_eq!(ram_idle_ms(Some(2 * gib)), 5_000);
        assert_eq!(ram_idle_ms(Some(2 * gib - 1)), 2_000);
        assert_eq!(ram_idle_ms(Some(0)), 2_000);
        assert_eq!(ram_idle_ms(None), 10_000);
    }

    #[test]
    fn joinable_waits_for_texture_backs_and_joins_disjoint_parts() {
        let Some(host) = super::host() else {
            return;
        };
        let ahead = host.new_list().unwrap();
        let (a, b) = (0x20_0000usize, 0x28_0000usize);
        ahead.deferred().texture_backs.push(crate::texback::Back::test_range(a, b));

        let next_overlap = host.new_list().unwrap();
        next_overlap.defer_fill(0x1000 as *mut u8, (a + 0x1_0000) as *const u8, 0x2_0000);
        assert!(!super::joinable(std::iter::once(&ahead), &[&next_overlap]));

        let next_edge = host.new_list().unwrap();
        next_edge.defer_fill(0x1000 as *mut u8, (a - 0x2_0000 + 1) as *const u8, 0x2_0000);
        assert!(!super::joinable(std::iter::once(&ahead), &[&next_edge]));

        let next_before = host.new_list().unwrap();
        next_before.defer_fill(0x1000 as *mut u8, (a - 0x2_0000) as *const u8, 0x2_0000);
        assert!(super::joinable(std::iter::once(&ahead), &[&next_before]));

        let next_after = host.new_list().unwrap();
        next_after.defer_fill(0x1000 as *mut u8, b as *const u8, 0x2_0000);
        assert!(super::joinable(std::iter::once(&ahead), &[&next_after]));

        for list in [&ahead, &next_overlap, &next_edge, &next_before, &next_after] {
            list.close();
            list.reset();
        }
    }

    #[test]
    fn spares_are_trimmed_to_a_hot_floor_while_memory_is_short() {
        use crate::host::{SPARE_FLOOR, SPARE_MOST, spare_trim_to};
        assert_eq!(spare_trim_to(true, false), SPARE_MOST);
        assert_eq!(spare_trim_to(false, false), SPARE_FLOOR);
        assert_eq!(spare_trim_to(false, true), 0);
        assert_eq!(spare_trim_to(true, true), SPARE_MOST);
    }

    #[test]
    fn packed_hash_slots_compare_as_buffers_of_their_own() {
        use super::{CARD_COMPARE, card_pass, compile};
        use crate::pack::{BEFORE, LEAST};
        use windows::Win32::Graphics::Direct3D12::*;

        let Some((_, adapter, _)) = leila_shader::emit::host::hardware_adapter() else {
            return;
        };
        eprintln!("packed_hash_slots_compare_as_buffers_of_their_own: adapter {adapter}");
        if adapter.contains("5070") || std::env::var_os("LEILA_ADAPTER").is_none() {
            eprintln!("not run: LEILA_ADAPTER must name a card other than the RTX 5070");
            return;
        }
        let Some(host) = super::host() else {
            return;
        };
        const COPY: u64 = 128 * 1024;
        let (copy_a, a_ptr) = host.shared_buffer(COPY).unwrap();
        let (copy_b, b_ptr) = host.shared_buffer(COPY).unwrap();
        let (own, _) = host.shared_buffer(4096).unwrap();
        let (differs, d_ptr) = host.shared_buffer(4096).unwrap();
        let hashes = crate::shadow::card_hash_bytes(COPY);
        let slot_a = BEFORE.take(host, hashes).expect("slot a");
        let slot_b = BEFORE.take(host, hashes).expect("slot b");
        assert_eq!(slot_a.resource(), slot_b.resource(), "one chunk");
        assert_ne!(slot_a.gpu(), slot_b.gpu());
        assert!(slot_a.gpu().is_multiple_of(LEAST) && slot_b.gpu().is_multiple_of(LEAST));
        assert!(slot_a.bytes() >= hashes);
        let code = compile(CARD_COMPARE, windows::core::s!("main"), windows::core::s!("cs_5_1")).unwrap();
        let (root, pso) = unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
            let pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
                .unwrap();
            (root, pso)
        };
        let span = crate::shadow::CardSpan { first: 0, pieces: 2, skew: 0, from: 0, to: 128 * 1024 };
        let own_gpu = unsafe { own.GetGPUVirtualAddress() };
        let pass = |copy: &ID3D12Resource, before: u64, at: u32, mode: u32| {
            let list = host.new_list().unwrap();
            unsafe {
                list.list.SetComputeRootSignature(&root);
                list.list.SetPipelineState(&pso);
                list.list.SetComputeRootShaderResourceView(1, copy.GetGPUVirtualAddress());
                list.list.SetComputeRootUnorderedAccessView(2, before);
                list.list.SetComputeRootUnorderedAccessView(3, differs.GetGPUVirtualAddress());
                card_pass(&list.list, &span, COPY as u32, at, mode, [0; 3]);
            }
            list.close();
            list
        };
        unsafe {
            std::ptr::write_bytes(a_ptr, 0x11, COPY as usize);
            std::ptr::write_bytes(b_ptr, 0x22, COPY as usize);
            std::ptr::write_bytes(d_ptr, 0xff, 4096);
        }
        let seeds = [pass(&copy_a, slot_a.gpu(), 0, 0), pass(&copy_b, slot_b.gpu(), 0, 0), pass(&copy_a, own_gpu, 0, 0)];
        host.execute(&seeds.iter().collect::<Vec<_>>());
        unsafe { b_ptr.add(65536 + 64).write(0x7f) };
        let checks = [pass(&copy_a, slot_a.gpu(), 0, 1), pass(&copy_b, slot_b.gpu(), 2, 1), pass(&copy_a, own_gpu, 4, 1)];
        host.execute(&checks.iter().collect::<Vec<_>>());
        assert_eq!(host.log_messages(), None);
        let got = unsafe { std::slice::from_raw_parts(d_ptr.cast::<u32>(), 6) }.to_vec();
        assert_eq!([got[0] & 1, got[1] & 1], [0, 0], "copy a unchanged: {got:x?}");
        assert_eq!([got[2] & 1, got[3] & 1], [0, 1], "copy b's piece 1 changed: {got:x?}");
        assert_eq!(&got[0..2], &got[4..6], "a slot compares as a buffer of its own: {got:x?}");
        unsafe { std::ptr::write_bytes(d_ptr, 0xff, 4096) };
        let lists = [pass(&copy_b, slot_a.gpu(), 0, 0), pass(&copy_b, slot_a.gpu(), 0, 1)];
        host.execute(&lists.iter().collect::<Vec<_>>());
        assert_eq!(host.log_messages(), None);
        let got = unsafe { std::slice::from_raw_parts(d_ptr.cast::<u32>(), 2) }.to_vec();
        assert_eq!([got[0] & 1, got[1] & 1], [0, 0], "nothing of the old owner's hashes is left: {got:x?}");
        let lists = [pass(&copy_b, slot_b.gpu(), 0, 1)];
        host.execute(&lists.iter().collect::<Vec<_>>());
        let got = unsafe { std::slice::from_raw_parts(d_ptr.cast::<u32>(), 2) }.to_vec();
        assert_eq!([got[0] & 1, got[1] & 1], [0, 1], "slot b keeps b's first hashes: {got:x?}");
        assert_eq!(host.log_messages(), None);
    }

    #[test]
    fn scoped_uav_barriers_dedup_and_sync_card_compare() {
        use super::{CARD_COMPARE, card_pass, compile, scoped_uav_barriers};
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::core::Interface;

        let Some(host) = super::host() else {
            return;
        };
        let (shadow_buf, shadow_ptr) = host.shared_buffer(128 * 1024).unwrap();
        let (before_buf, before_ptr) = host.shared_buffer(4096).unwrap();
        let (differs_buf, differs_ptr) = host.shared_buffer(4096).unwrap();

        assert!(scoped_uav_barriers(std::iter::empty()).is_empty());
        let barriers = scoped_uav_barriers([&shadow_buf, &before_buf, &shadow_buf, &differs_buf, &before_buf]);
        assert_eq!(barriers.len(), 3);
        let want_raws = [shadow_buf.as_raw(), before_buf.as_raw(), differs_buf.as_raw()];
        for (b, want) in barriers.iter().zip(want_raws) {
            assert_eq!(b.Type, D3D12_RESOURCE_BARRIER_TYPE_UAV);
            let res = unsafe { &b.Anonymous.UAV.pResource };
            let ptr = res.as_ref().expect("scoped UAV barrier must carry non-null resource").as_raw();
            assert_eq!(ptr, want);
        }

        const MUTATE_PIECE1: &str = r#"
#define RS "UAV(u0)"
RWByteAddressBuffer buf : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 tid : SV_DispatchThreadID) {
    uint acc = tid.x + 1u;
    [loop]
    for (uint i = 0u; i < 4000u; ++i) {
        acc = acc * 1664525u + 1013904223u;
    }
    if (tid.x == 0u && (acc | 1u) != 0u) {
        buf.Store(65536 + 16, 0xCAFEBABEu);
    }
}
"#;
        let cmp_code = compile(CARD_COMPARE, windows::core::s!("main"), windows::core::s!("cs_5_1")).unwrap();
        let mut_code = compile(MUTATE_PIECE1, windows::core::s!("main"), windows::core::s!("cs_5_1")).unwrap();
        let (cmp_root, cmp_pso, mut_root, mut_pso) = unsafe {
            let cmp_root: ID3D12RootSignature = host.device.CreateRootSignature(0, &cmp_code).unwrap();
            let cmp_pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&cmp_root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: cmp_code.as_ptr().cast(), BytecodeLength: cmp_code.len() },
                    ..Default::default()
                })
                .unwrap();
            let mut_root: ID3D12RootSignature = host.device.CreateRootSignature(0, &mut_code).unwrap();
            let mut_pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&mut_root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: mut_code.as_ptr().cast(), BytecodeLength: mut_code.len() },
                    ..Default::default()
                })
                .unwrap();
            (cmp_root, cmp_pso, mut_root, mut_pso)
        };
        unsafe {
            std::ptr::write_bytes(shadow_ptr, 0x33, 128 * 1024);
            std::ptr::write_bytes(before_ptr, 0, 4096);
            std::ptr::write_bytes(differs_ptr, 0xFF, 4096);
        }
        let span = crate::shadow::CardSpan { first: 0, pieces: 2, skew: 0, from: 0, to: 128 * 1024 };

        let seed = host.new_list().unwrap();
        unsafe {
            seed.list.SetComputeRootSignature(&cmp_root);
            seed.list.SetPipelineState(&cmp_pso);
            seed.list.SetComputeRootShaderResourceView(1, shadow_buf.GetGPUVirtualAddress());
            seed.list.SetComputeRootUnorderedAccessView(2, before_buf.GetGPUVirtualAddress());
            seed.list.SetComputeRootUnorderedAccessView(3, differs_buf.GetGPUVirtualAddress());
            card_pass(&seed.list, &span, 128 * 1024, 0, 0, [0; 3]);
        }
        seed.close();

        let writer = host.new_list().unwrap();
        unsafe {
            writer.list.SetComputeRootSignature(&mut_root);
            writer.list.SetPipelineState(&mut_pso);
            writer.list.SetComputeRootUnorderedAccessView(0, shadow_buf.GetGPUVirtualAddress());
            writer.list.Dispatch(256, 1, 1);
        }
        writer.close();

        let check = host.new_list().unwrap();
        unsafe {
            let uav = scoped_uav_barriers([&shadow_buf, &before_buf, &differs_buf]);
            crate::barstat::rb(&check.list, &uav);
            check.list.SetComputeRootSignature(&cmp_root);
            check.list.SetPipelineState(&cmp_pso);
            check.list.SetComputeRootShaderResourceView(1, shadow_buf.GetGPUVirtualAddress());
            check.list.SetComputeRootUnorderedAccessView(2, before_buf.GetGPUVirtualAddress());
            check.list.SetComputeRootUnorderedAccessView(3, differs_buf.GetGPUVirtualAddress());
            card_pass(&check.list, &span, 128 * 1024, 0, 1, [0; 3]);
        }
        check.close();

        host.execute(&[&seed, &writer, &check]);
        assert_eq!(host.log_messages(), None);

        let got = unsafe { std::slice::from_raw_parts(differs_ptr.cast::<u32>(), 2) };
        assert_eq!(got[0] & 1, 0, "piece 0 must remain unchanged");
        assert_eq!(got[1] & 1, 1, "piece 1 must be flagged after heavy UAV write");
        assert_ne!(got[0] >> 1, got[1] >> 1, "piece hashes must differ after mutation");
    }

    fn reference_normalize_ranges(ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut sorted = ranges.to_vec();
        sorted.sort_unstable();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for (from, to) in sorted {
            match spans.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => spans.push((from, to)),
            }
        }
        spans
    }

    #[test]
    fn normalized_ranges_matches_reference_across_shapes() {
        use super::normalized_ranges;
        let mut scratch = Vec::new();

        let empty: [(usize, usize); 0] = [];
        let out = normalized_ranges(&empty, &mut scratch);
        assert!(out.is_empty());
        assert_eq!(scratch.capacity(), 0);

        let single = [(0x1000, 0x2000)];
        let out = normalized_ranges(&single, &mut scratch);
        assert_eq!(out, &single[..]);
        assert_eq!(out.as_ptr(), single.as_ptr());
        assert_eq!(scratch.capacity(), 0);

        let disjoint = [(0x100, 0x200), (0x201, 0x300), (0x1000, 0x1800)];
        let out = normalized_ranges(&disjoint, &mut scratch);
        assert_eq!(out, &disjoint[..]);
        assert_eq!(out.as_ptr(), disjoint.as_ptr());
        assert_eq!(scratch.capacity(), 0);

        let cases: &[&[(usize, usize)]] = &[
            &[(0x100, 0x200), (0x200, 0x300)],
            &[(0x100, 0x300), (0x200, 0x400)],
            &[(0x100, 0x500), (0x200, 0x300)],
            &[(0x500, 0x600), (0x100, 0x250), (0x200, 0x300), (0x300, 0x350), (0x550, 0x580)],
            &[(0x100, 0x100), (0x100, 0x100)],
            &[(10, 5), (8, 12)],
            &[(10, 5), (10, 4)],
            &[(10, 5), (10, 12)],
        ];
        for &case in cases {
            assert_eq!(normalized_ranges(case, &mut scratch), reference_normalize_ranges(case).as_slice());
        }

        let out = normalized_ranges(&disjoint, &mut scratch);
        assert_eq!(out, &disjoint[..]);
        assert_eq!(out.as_ptr(), disjoint.as_ptr());

        let mut seed = 0x5eed_cafe_1234_5678u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 32) as usize
        };
        let mut input = Vec::new();
        for _ in 0..500 {
            input.clear();
            let n = next() % 16;
            for _ in 0..n {
                let a = (next() % 64) * 64;
                let len = (next() % 12) * 64;
                input.push((a, a + len));
            }
            let expected = reference_normalize_ranges(&input);
            let actual = normalized_ranges(&input, &mut scratch);
            assert_eq!(actual, expected.as_slice());
        }
    }

    #[test]
    fn card_batcher_matches_reference_grouping_and_order() {
        use super::{CARD_BATCH_LINEAR_LIMIT, CARD_RECORD_SCRATCH_CAP, CardBatchKey, CardBatcher};

        let reference = |items: &[(CardBatchKey, usize, u64)]| -> Vec<(CardBatchKey, u64, Vec<usize>)> {
            let mut groups: Vec<(CardBatchKey, u64, Vec<usize>)> = Vec::new();
            for &(key, idx, pieces) in items {
                if let Some((_, p, indices)) = groups.iter_mut().find(|(k, _, _)| *k == key) {
                    *p += pieces;
                    indices.push(idx);
                } else {
                    groups.push((key, pieces, vec![idx]));
                }
            }
            groups
        };

        let make_key = |id: u64, mode: u32| CardBatchKey {
            buf_gpu: 0x1000_0000 + id * 0x10_0000,
            before_gpu: 0x8000_0000 + id * 0x4_0000,
            skew: (id % 4) as u32 * 4096,
            size: (64 << 10) + ((id % 3) as u32) * (64 << 10),
            mode,
        };

        let mut batcher = CardBatcher::default();
        let assert_eq_ref = |batcher: &mut CardBatcher, items: &[(CardBatchKey, usize, u64)]| {
            batcher.clear();
            for &(key, idx, pieces) in items {
                batcher.push(key, idx, pieces);
            }
            let actual: Vec<(CardBatchKey, u64, Vec<usize>)> = batcher
                .groups()
                .iter()
                .map(|g| {
                    let indices: Vec<usize> = batcher.iter_group(g).collect();
                    assert_eq!(indices.len(), g.count);
                    (g.key, g.pieces, indices)
                })
                .collect();
            assert_eq!(actual, reference(items));
        };

        assert_eq_ref(&mut batcher, &[]);
        assert_eq_ref(&mut batcher, &[(make_key(1, 1), 0, 4)]);

        let same: Vec<_> = (0..25).map(|i| (make_key(7, 2), i * 2, (i % 5 + 1) as u64)).collect();
        assert_eq_ref(&mut batcher, &same);

        for distinct in [CARD_BATCH_LINEAR_LIMIT - 1, CARD_BATCH_LINEAR_LIMIT, CARD_BATCH_LINEAR_LIMIT + 1, 12] {
            let mut items = Vec::new();
            for round in 0..3 {
                for k in 0..distinct {
                    items.push((make_key(k as u64, (k % 2 + 1) as u32), round * distinct + k, (k % 7 + 1) as u64));
                }
            }
            assert_eq_ref(&mut batcher, &items);
        }

        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 32) as usize
        };
        for cycle in 0..20 {
            let mut items = Vec::with_capacity(200);
            for idx in 0..200 {
                let k = if cycle % 4 == 0 { idx } else { next() % 64 };
                let mode = (next() % 2 + 1) as u32;
                items.push((make_key(k as u64, mode), idx, (next() % 16 + 1) as u64));
            }
            assert_eq_ref(&mut batcher, &items);
        }

        batcher.clear();
        for i in 0..(CARD_RECORD_SCRATCH_CAP + 64) {
            batcher.push(make_key(i as u64, 1), i, 1);
        }
        batcher.clear();
        batcher.shrink_if_oversized();
        assert_eq!(batcher.groups.capacity(), 0);
        assert_eq!(batcher.nodes.capacity(), 0);
        assert_eq!(batcher.index.capacity(), 0);
    }

    #[test]
    #[ignore = "synthetic release microbenchmark"]
    fn bench_card_record_bookkeeping_before_vs_after() {
        use super::{CardBatchKey, CardBatcher, normalized_ranges};
        use std::hint::black_box;
        use std::time::Instant;

        const SUBS_PER_FRAME: usize = 30;
        const FRAMES: usize = 100;
        const TOTAL_SUBS: usize = SUBS_PER_FRAME * FRAMES;

        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 32) as usize
        };

        let declared_ranges: Vec<Vec<(usize, usize)>> = (0..150)
            .map(|i| match i % 20 {
                0 => vec![(0x4000, 0x5000), (0x1000, 0x2800), (0x2000, 0x3000), (0x4800, 0x5800)],
                1..=3 => vec![(0x1000, 0x2000), (0x4000, 0x5000), (0x8000, 0x9000)],
                _ => vec![(0x10000 + i * 0x1000, 0x10800 + i * 0x1000)],
            })
            .collect();

        let batch_items: Vec<(CardBatchKey, usize, u64)> = (0..200)
            .map(|idx| {
                let id = if idx % 3 == 0 { (idx / 3) % 64 } else { next() % 64 } as u64;
                let key = CardBatchKey {
                    buf_gpu: 0x1000_0000 + id * 0x10_0000,
                    before_gpu: 0x8000_0000 + id * 0x4_0000,
                    skew: (id % 4) as u32 * 4096,
                    size: 64 << 10,
                    mode: (id % 2 + 1) as u32,
                };
                (key, idx, (idx % 8 + 1) as u64)
            })
            .collect();

        let mut before_sum = 0u64;
        let t0 = Instant::now();
        for _ in 0..TOTAL_SUBS {
            let mut range_acc = 0u64;
            for ranges in &declared_ranges {
                let mut sorted = ranges.clone();
                sorted.sort_unstable();
                let mut spans: Vec<(usize, usize)> = Vec::new();
                for (from, to) in sorted {
                    match spans.last_mut() {
                        Some(last) if from <= last.1 => last.1 = last.1.max(to),
                        _ => spans.push((from, to)),
                    }
                }
                for (from, to) in spans {
                    range_acc = range_acc.wrapping_add((from ^ to) as u64);
                }
            }
            let mut groups: Vec<(CardBatchKey, u64, Vec<usize>)> = Vec::new();
            for &(key, idx, pieces) in &batch_items {
                if let Some((_, p, indices)) = groups.iter_mut().find(|(k, _, _)| *k == key) {
                    *p += pieces;
                    indices.push(idx);
                } else {
                    groups.push((key, pieces, vec![idx]));
                }
            }
            let mut batch_acc = 0u64;
            for (g_idx, (key, pieces, indices)) in groups.into_iter().enumerate() {
                batch_acc = batch_acc.wrapping_add(pieces ^ key.buf_gpu ^ (g_idx as u64));
                for idx in indices {
                    batch_acc = batch_acc.wrapping_add(idx as u64);
                }
            }
            before_sum = before_sum.wrapping_add(black_box(range_acc ^ batch_acc));
        }
        let before_ns = t0.elapsed().as_nanos() as f64;

        let mut range_scratch = Vec::new();
        let mut batcher = CardBatcher::default();
        let mut after_sum = 0u64;
        let t1 = Instant::now();
        for _ in 0..TOTAL_SUBS {
            let mut range_acc = 0u64;
            for ranges in &declared_ranges {
                for &(from, to) in normalized_ranges(ranges, &mut range_scratch) {
                    range_acc = range_acc.wrapping_add((from ^ to) as u64);
                }
            }
            batcher.clear();
            for &(key, idx, pieces) in &batch_items {
                batcher.push(key, idx, pieces);
            }
            let mut batch_acc = 0u64;
            for (g_idx, group) in batcher.groups().iter().enumerate() {
                batch_acc = batch_acc.wrapping_add(group.pieces ^ group.key.buf_gpu ^ (g_idx as u64));
                for idx in batcher.iter_group(group) {
                    batch_acc = batch_acc.wrapping_add(idx as u64);
                }
            }
            after_sum = after_sum.wrapping_add(black_box(range_acc ^ batch_acc));
        }
        let after_ns = t1.elapsed().as_nanos() as f64;

        assert_eq!(before_sum, after_sum);
        let before_sub_us = before_ns / TOTAL_SUBS as f64 / 1000.0;
        let after_sub_us = after_ns / TOTAL_SUBS as f64 / 1000.0;
        println!(
            "card_record bookkeeping (150 declared + 200 compare items, 30 subs/frame): \
             before={before_sub_us:.2} us/sub ({:.1} us/frame), after={after_sub_us:.2} us/sub ({:.1} us/frame), \
             speedup={:.2}x",
            before_sub_us * SUBS_PER_FRAME as f64,
            after_sub_us * SUBS_PER_FRAME as f64,
            before_ns / after_ns,
        );
    }

    #[test]
    fn refresh_within_skips_covered_subranges_and_merges() {
        use super::refresh_within_covers_or_insert;
        let mut spans = Vec::new();
        assert!(!refresh_within_covers_or_insert(&mut spans, 0x1000, 0x2000));
        assert!(refresh_within_covers_or_insert(&mut spans, 0x1200, 0x1800));
        assert!(refresh_within_covers_or_insert(&mut spans, 0x1000, 0x2000));
        assert!(!refresh_within_covers_or_insert(&mut spans, 0x2000, 0x3000));
        assert_eq!(spans, vec![(0x1000, 0x3000)]);
        assert!(refresh_within_covers_or_insert(&mut spans, 0x1800, 0x2800));
        assert!(!refresh_within_covers_or_insert(&mut spans, 0x5000, 0x6000));
        assert!(!refresh_within_covers_or_insert(&mut spans, 0x2800, 0x5200));
        assert_eq!(spans, vec![(0x1000, 0x6000)]);
        assert!(refresh_within_covers_or_insert(&mut spans, 0x1000, 0x6000));
    }
}
