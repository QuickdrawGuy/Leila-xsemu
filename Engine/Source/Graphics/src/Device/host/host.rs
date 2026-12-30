use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_ADAPTER_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DisplayConfigGetDeviceInfo,
};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, w};

use crate::askwhy::{Ask, Who};
use crate::hostmem::Pool;
use crate::pipeline::{WindowsIdentity, set_windows_identity};

pub(crate) fn pc_state(state: u32) -> u32 {
    state & 0x01ff_ffff
}

pub(crate) fn texture_state(state: u32) -> u32 {
    const BUFFER_ONLY: u32 = 0x1 | 0x2 | 0x100 | 0x200;
    pc_state(state) & !BUFFER_ONLY
}

const TARGET_SLOTS: u32 = D3D12_SIMULTANEOUS_RENDER_TARGET_COUNT;

const RTV_CACHE_SLOTS: usize = 64;
const DSV_CACHE_SLOTS: usize = 32;
const RTV_PIN_WINDOW: u64 = 16;
const DSV_PIN_WINDOW: u64 = 4;

static TARGET_VIEW_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[inline]
pub(crate) fn invalidate_target_views() {
    TARGET_VIEW_EPOCH.fetch_add(1, Ordering::Release);
}

type RtvKey = (usize, Option<[u32; 6]>);
type DsvKey = (usize, Option<[u32; 6]>);

fn rtv_desc_key(d: &D3D12_RENDER_TARGET_VIEW_DESC) -> Option<[u32; 6]> {
    let fmt = d.Format.0 as u32;
    let dim = d.ViewDimension.0 as u32;
    unsafe {
        Some(match d.ViewDimension {
            D3D12_RTV_DIMENSION_BUFFER => {
                let b = d.Anonymous.Buffer;
                [fmt, dim, b.FirstElement as u32, (b.FirstElement >> 32) as u32, b.NumElements, 0]
            }
            D3D12_RTV_DIMENSION_TEXTURE1D => [fmt, dim, d.Anonymous.Texture1D.MipSlice, 0, 0, 0],
            D3D12_RTV_DIMENSION_TEXTURE1DARRAY => {
                let t = d.Anonymous.Texture1DArray;
                [fmt, dim, t.MipSlice, t.FirstArraySlice, t.ArraySize, 0]
            }
            D3D12_RTV_DIMENSION_TEXTURE2D => {
                let t = d.Anonymous.Texture2D;
                [fmt, dim, t.MipSlice, t.PlaneSlice, 0, 0]
            }
            D3D12_RTV_DIMENSION_TEXTURE2DARRAY => {
                let t = d.Anonymous.Texture2DArray;
                [fmt, dim, t.MipSlice, t.FirstArraySlice, t.ArraySize, t.PlaneSlice]
            }
            D3D12_RTV_DIMENSION_TEXTURE2DMS => [fmt, dim, 0, 0, 0, 0],
            D3D12_RTV_DIMENSION_TEXTURE2DMSARRAY => {
                let t = d.Anonymous.Texture2DMSArray;
                [fmt, dim, t.FirstArraySlice, t.ArraySize, 0, 0]
            }
            D3D12_RTV_DIMENSION_TEXTURE3D => {
                let t = d.Anonymous.Texture3D;
                [fmt, dim, t.MipSlice, t.FirstWSlice, t.WSize, 0]
            }
            _ => return None,
        })
    }
}

fn dsv_desc_key(d: &D3D12_DEPTH_STENCIL_VIEW_DESC) -> Option<[u32; 6]> {
    let fmt = d.Format.0 as u32;
    let dim = d.ViewDimension.0 as u32;
    let flags = d.Flags.0 as u32;
    unsafe {
        Some(match d.ViewDimension {
            D3D12_DSV_DIMENSION_TEXTURE1D => [fmt, dim, flags, d.Anonymous.Texture1D.MipSlice, 0, 0],
            D3D12_DSV_DIMENSION_TEXTURE1DARRAY => {
                let t = d.Anonymous.Texture1DArray;
                [fmt, dim, flags, t.MipSlice, t.FirstArraySlice, t.ArraySize]
            }
            D3D12_DSV_DIMENSION_TEXTURE2D => [fmt, dim, flags, d.Anonymous.Texture2D.MipSlice, 0, 0],
            D3D12_DSV_DIMENSION_TEXTURE2DARRAY => {
                let t = d.Anonymous.Texture2DArray;
                [fmt, dim, flags, t.MipSlice, t.FirstArraySlice, t.ArraySize]
            }
            D3D12_DSV_DIMENSION_TEXTURE2DMS => [fmt, dim, flags, 0, 0, 0],
            D3D12_DSV_DIMENSION_TEXTURE2DMSARRAY => {
                let t = d.Anonymous.Texture2DMSArray;
                [fmt, dim, flags, t.FirstArraySlice, t.ArraySize, 0]
            }
            _ => return None,
        })
    }
}

struct ViewSlotCache<K: Copy + Eq + std::hash::Hash, const N: usize, const PIN: u64> {
    map: FastMap<K, usize>,
    keys: [Option<K>; N],
    last_used: [u64; N],
    next: usize,
    tick: u64,
}

impl<K: Copy + Eq + std::hash::Hash, const N: usize, const PIN: u64> ViewSlotCache<K, N, PIN> {
    fn new() -> Self {
        Self {
            map: FastMap::default(),
            keys: [None; N],
            last_used: [0; N],
            next: 0,
            tick: PIN,
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.keys.fill(None);
    }

    fn lookup_or_alloc(&mut self, key: K) -> (usize, bool) {
        self.tick = self.tick.wrapping_add(1);
        if let Some(&slot) = self.map.get(&key) {
            self.last_used[slot] = self.tick;
            return (slot, true);
        }
        let mut slot = self.next;
        for _ in 0..N {
            if self.tick.wrapping_sub(self.last_used[slot]) >= PIN {
                break;
            }
            slot = (slot + 1) % N;
        }
        if let Some(old) = self.keys[slot].replace(key) {
            self.map.remove(&old);
        }
        self.map.insert(key, slot);
        self.last_used[slot] = self.tick;
        self.next = (slot + 1) % N;
        (slot, false)
    }
}

struct TargetViews {
    _rtvs: ID3D12DescriptorHeap,
    _dsvs: ID3D12DescriptorHeap,
    rtv_start: usize,
    dsv_start: usize,
    epoch: u64,
    rtv_cache: ViewSlotCache<RtvKey, RTV_CACHE_SLOTS, RTV_PIN_WINDOW>,
    dsv_cache: ViewSlotCache<DsvKey, DSV_CACHE_SLOTS, DSV_PIN_WINDOW>,
}

thread_local! {
    static TARGET_VIEWS: std::cell::RefCell<Option<TargetViews>> = const { std::cell::RefCell::new(None) };
}

struct ComputeTwin {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    at: Mutex<(bool, u64)>,
    private_fence: ID3D12Fence,
    private: Mutex<PrivateOrder>,
}

#[derive(Default)]
struct PrivateOrder {
    last: Option<usize>,
    value: u64,
}

impl PrivateOrder {
    fn enter(&mut self, queue: usize, active: bool) -> Option<u64> {
        if (self.last.is_none() && !active) || self.last == Some(queue) {
            return None;
        }
        self.last = Some(queue);
        self.value += 1;
        Some(self.value)
    }
}

#[test]
fn private_images_join_old_work_and_order_reuse_even_after_disable() {
    use crate::queues::{COMPUTE, GRAPHICS};
    let mut order = PrivateOrder::default();
    assert_eq!(order.enter(COMPUTE, false), None);
    assert_eq!(order.enter(GRAPHICS, true), Some(1));
    assert_eq!(order.enter(GRAPHICS, true), None);
    assert_eq!(order.enter(COMPUTE, false), Some(2));
    assert_eq!(order.enter(GRAPHICS, false), Some(3));
}

#[derive(Default)]
pub(crate) struct OwnTouch {
    textures: Vec<(usize, bool)>,
    private: Vec<(usize, bool)>,
}

impl OwnTouch {
    pub(crate) fn texture_read(&mut self, copy: &crate::resource::HostTexture) {
        if crate::queues::tracked_features() {
            self.textures.push((std::ptr::from_ref(copy) as usize, false));
        }
    }

    pub(crate) fn private_read(&mut self, resource: &ID3D12Resource) {
        if crate::queues::tracked_features() {
            self.private.push((resource.as_raw() as usize, false));
        }
    }

    pub(crate) fn private_write(&mut self, resource: &ID3D12Resource) {
        if crate::queues::tracked_features() {
            self.private.push((resource.as_raw() as usize, true));
        }
    }
}

pub(crate) static TWIN_SWITCHES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

pub(crate) struct Host {
    pub(crate) device: ID3D12Device,
    pub(crate) dynamic_depth_bias: bool,
    queues: [ID3D12CommandQueue; 2],
    compute_twin: Option<ComputeTwin>,
    graphics_queue_lock: Mutex<()>,
    joined: joined::Joined,
    graphics_queue_locked: bool,
    fences: [ID3D12Fence; 2],
    submitted: Mutex<[u64; 2]>,
    signalled: [std::sync::atomic::AtomicU64; 2],
    waited: Mutex<[u64; 2]>,
    ordered: [std::sync::atomic::AtomicU64; 2],
    sends_made: std::sync::atomic::AtomicBool,
    sends_at: std::sync::atomic::AtomicU64,
    copy_queue: ID3D12CommandQueue,
    copy_fence: ID3D12Fence,
    copy_sent: std::sync::atomic::AtomicU64,
    copy_waited: Mutex<[u64; 2]>,
    tiles_fence: ID3D12Fence,
    tiles_sent: std::sync::atomic::AtomicU64,
    tiles_waited: std::sync::atomic::AtomicU64,
    event: HANDLE,
    rtv_size: u32,
    dsv_size: u32,
    messages: Option<ID3D12InfoQueue>,
    presenter: Mutex<Option<Presenter>>,
    pix_queue_events: [Mutex<crate::pix::QueueEventStack>; 2],
    adapter: Option<IDXGIAdapter3>,
    copy_enhanced_barrier: bool,
    uma: Option<bool>,
}

unsafe impl Send for Host {}
unsafe impl Sync for Host {}

static RETIRED: Mutex<Vec<(u64, Retired)>> = Mutex::new(Vec::new());
static RETIRED_QUEUED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static STARTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FINISHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static REGISTERING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const REG_SHIFT: u32 = 40;
const REG_ONE: u64 = 1u64 << REG_SHIFT;
const REG_TOKEN_MASK: u64 = (1u64 << REG_SHIFT) - 1;
const REG_COUNT_MAX: u64 = (1u64 << 12) - 1;
const REG_COUNT_MASK: u64 = REG_COUNT_MAX << REG_SHIFT;
const RETIRE_GATE_SHIFT: u32 = 52;
const RETIRE_GATE_ONE: u64 = 1u64 << RETIRE_GATE_SHIFT;
const RETIRE_GATE_MAX: u64 = (1u64 << 12) - 1;
const RETIRE_GATE_MASK: u64 = RETIRE_GATE_MAX << RETIRE_GATE_SHIFT;
const _: () = {
    assert!((REG_TOKEN_MASK & REG_COUNT_MASK) == 0);
    assert!((REG_TOKEN_MASK & RETIRE_GATE_MASK) == 0);
    assert!((REG_COUNT_MASK & RETIRE_GATE_MASK) == 0);
    assert!((REG_TOKEN_MASK | REG_COUNT_MASK | RETIRE_GATE_MASK) == u64::MAX);
};

#[inline]
const fn reg_count(raw: u64) -> u64 {
    (raw & REG_COUNT_MASK) >> REG_SHIFT
}

#[inline]
const fn retire_gate_count(raw: u64) -> u64 {
    (raw & RETIRE_GATE_MASK) >> RETIRE_GATE_SHIFT
}

#[cfg(test)]
#[inline]
fn registering_count() -> usize {
    reg_count(REGISTERING.load(Ordering::SeqCst)) as usize
}

#[cfg(test)]
#[inline]
fn retire_gate_depth() -> usize {
    retire_gate_count(REGISTERING.load(Ordering::SeqCst)) as usize
}

struct IdleRetireGateGuard;

impl Drop for IdleRetireGateGuard {
    fn drop(&mut self) {
        REGISTERING.fetch_sub(RETIRE_GATE_ONE, Ordering::SeqCst);
    }
}

#[inline]
fn try_enter_idle_retire_gate() -> Option<IdleRetireGateGuard> {
    if STARTED.load(Ordering::SeqCst) > FINISHED.load(Ordering::SeqCst) {
        return None;
    }
    let guard = loop {
        let cur = REGISTERING.load(Ordering::SeqCst);
        if reg_count(cur) != 0 || retire_gate_count(cur) >= RETIRE_GATE_MAX {
            return None;
        }
        #[cfg(test)]
        run_retire_after_zero_reg_hook();
        if REGISTERING
            .compare_exchange(cur, cur + RETIRE_GATE_ONE, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            break IdleRetireGateGuard;
        }
        std::hint::spin_loop();
    };
    if STARTED.load(Ordering::SeqCst) <= FINISHED.load(Ordering::SeqCst) {
        Some(guard)
    } else {
        drop(guard);
        None
    }
}

struct SubmitWindow {
    active: Vec<u64>,
    retired_contiguous: u64,
    retired_out_of_order: Vec<u64>,
    pending_retired: Vec<(u64, Retired)>,
    pending_release: Vec<ReleaseEntry>,
}

impl SubmitWindow {
    const fn new() -> Self {
        Self {
            active: Vec::new(),
            retired_contiguous: 0,
            retired_out_of_order: Vec::new(),
            pending_retired: Vec::new(),
            pending_release: Vec::new(),
        }
    }

    fn complete_token(&mut self, token: u64) {
        if let Some(pos) = self.active.iter().position(|&t| t == token) {
            self.active.swap_remove(pos);
        }
        if token == self.retired_contiguous + 1 {
            self.retired_contiguous = token;
            while let Some(pos) = self
                .retired_out_of_order
                .iter()
                .position(|&t| t == self.retired_contiguous + 1)
            {
                self.retired_out_of_order.swap_remove(pos);
                self.retired_contiguous += 1;
            }
        } else if token > self.retired_contiguous + 1 {
            self.retired_out_of_order.push(token);
        }
    }

    fn drain_ready(&mut self) -> (Vec<Retired>, Vec<ReleaseEntry>) {
        let settled = self.retired_contiguous;
        let ready_retired = if self.pending_retired.is_empty() {
            Vec::new()
        } else {
            let (ready, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending_retired)
                .into_iter()
                .partition(|(need, _)| *need <= settled);
            self.pending_retired = keep;
            ready.into_iter().map(|(_, obj)| obj).collect()
        };
        let ready_release = if self.pending_release.is_empty() {
            Vec::new()
        } else {
            let (ready, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending_release)
                .into_iter()
                .partition(|(need, ..)| *need <= settled);
            self.pending_release = keep;
            ready
        };
        (ready_retired, ready_release)
    }
}

static SUBMIT_WINDOW: Mutex<SubmitWindow> = Mutex::new(SubmitWindow::new());

fn upload_overlap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_UPLOAD_OVERLAP"))
}

fn upload_layout_can_join(layout: u32) -> bool {
    crate::barriers::holds(layout, crate::barriers::ACCESS_SHADER_RESOURCE)
}

#[cfg(test)]
#[test]
fn upload_overlap_requires_a_restorable_read_or_common_layout() {
    use crate::barriers::{LAYOUT_COMMON, LAYOUT_COPY_DEST, LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS};
    for layout in [LAYOUT_COMMON, 1, LAYOUT_SHADER_RESOURCE, 18, 19, 21] {
        assert!(upload_layout_can_join(layout));
    }
    for layout in [LAYOUT_UNDEFINED, LAYOUT_COPY_DEST, 23, LAYOUT_UNORDERED_ACCESS, 24] {
        assert!(!upload_layout_can_join(layout));
    }
}

static WDDM_BATCH_SAVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Default)]
struct PreludeBatch<T> {
    lists: Vec<T>,
}

impl<T> PreludeBatch<T> {
    fn push(&mut self, list: T, batching: bool) -> Option<T> {
        if batching {
            self.lists.push(list);
            None
        } else {
            Some(list)
        }
    }

    fn is_empty(&self) -> bool {
        self.lists.is_empty()
    }

    fn take(&mut self) -> Vec<T> {
        std::mem::take(&mut self.lists)
    }
}

fn prelude_batch_saved(lists: usize) -> u64 {
    lists.saturating_sub(1) as u64
}

struct DisarmRegisteringOnDrop;

impl Drop for DisarmRegisteringOnDrop {
    fn drop(&mut self) {
        REGISTERING.fetch_sub(REG_ONE, Ordering::SeqCst);
    }
}

struct ActiveGuard {
    token: Option<u64>,
}

impl ActiveGuard {
    fn advance_started(mut self) -> u64 {
        let token = self.token.take().expect("active submit guard already consumed");
        let _disarm = DisarmRegisteringOnDrop;
        let (number, ready_retired, ready_release) = {
            let mut win = SUBMIT_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
            let number = STARTED.fetch_add(1, Ordering::SeqCst) + 1;
            win.complete_token(token);
            let (ready_retired, ready_release) = win.drain_ready();
            (number, ready_retired, ready_release)
        };
        stamp_ready_retirements(number, ready_retired, ready_release);
        number
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let Some(token) = self.token.take() else {
            return;
        };
        let _disarm = DisarmRegisteringOnDrop;
        let (stamp, ready_retired, ready_release) = {
            let mut win = SUBMIT_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
            win.complete_token(token);
            let stamp = STARTED.load(Ordering::SeqCst);
            let (ready_retired, ready_release) = win.drain_ready();
            (stamp, ready_retired, ready_release)
        };
        if ready_retired.is_empty() && ready_release.is_empty() {
            return;
        }
        if stamp <= FINISHED.load(Ordering::SeqCst) {
            drop((ready_retired, ready_release));
        } else {
            stamp_ready_retirements(stamp, ready_retired, ready_release);
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum GuardHookStage {
    BlockedOnRetireGate,
    BeforeLock,
    AfterLock,
    AfterActivePush,
}

#[cfg(test)]
thread_local! {
    static ENTER_SUBMIT_GUARD_HOOK: std::cell::Cell<Option<(GuardHookStage, Box<dyn FnOnce()>)>> =
        const { std::cell::Cell::new(None) };
    static RETIRE_ENTRY_HOOK: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
    static RETIRE_AFTER_ZERO_REG_HOOK: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn run_enter_submit_guard_hook(stage: GuardHookStage) {
    ENTER_SUBMIT_GUARD_HOOK.with(|slot| {
        if let Some((wanted, hook)) = slot.take() {
            if wanted == stage {
                hook();
            } else {
                slot.set(Some((wanted, hook)));
            }
        }
    });
}

#[cfg(test)]
fn run_retire_entry_hook() {
    if let Some(hook) = RETIRE_ENTRY_HOOK.with(|slot| slot.take()) {
        hook();
    }
}

#[cfg(test)]
fn run_retire_after_zero_reg_hook() {
    if let Some(hook) = RETIRE_AFTER_ZERO_REG_HOOK.with(|slot| slot.take()) {
        hook();
    }
}

fn enter_submit_guard() -> ActiveGuard {
    let mut spins = 0u32;
    let token = loop {
        let cur = REGISTERING.load(Ordering::SeqCst);
        if retire_gate_count(cur) != 0 || reg_count(cur) >= REG_COUNT_MAX {
            #[cfg(test)]
            if retire_gate_count(cur) != 0 {
                run_enter_submit_guard_hook(GuardHookStage::BlockedOnRetireGate);
            }
            if spins < 64 {
                spins += 1;
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
            continue;
        }
        assert!((cur & REG_TOKEN_MASK) < REG_TOKEN_MASK, "REGISTERING token overflow");
        if REGISTERING
            .compare_exchange(cur, cur + REG_ONE + 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            break (cur & REG_TOKEN_MASK) + 1;
        }
        std::hint::spin_loop();
    };
    let guard = ActiveGuard { token: Some(token) };
    #[cfg(test)]
    run_enter_submit_guard_hook(GuardHookStage::BeforeLock);
    let mut win = SUBMIT_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(test)]
    run_enter_submit_guard_hook(GuardHookStage::AfterLock);
    win.active.push(token);
    #[cfg(test)]
    run_enter_submit_guard_hook(GuardHookStage::AfterActivePush);
    drop(win);
    guard
}

fn stamp_ready_retirements(
    stamp: u64,
    ready_retired: Vec<Retired>,
    ready_release: Vec<ReleaseEntry>,
) {
    if !ready_retired.is_empty() {
        let drop_now = {
            let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
            if stamp <= FINISHED.load(Ordering::SeqCst) {
                ready_retired
            } else {
                let count = ready_retired.len();
                retired.extend(ready_retired.into_iter().map(|obj| (stamp, obj)));
                RETIRED_QUEUED.fetch_add(count, Ordering::SeqCst);
                Vec::new()
            }
        };
        drop(drop_now);
    }
    if !ready_release.is_empty() {
        let drop_now = {
            let mut retired = RETIRED_RELEASE.lock().unwrap_or_else(|e| e.into_inner());
            if stamp <= FINISHED.load(Ordering::SeqCst) {
                ready_release
            } else {
                let count = ready_release.len();
                retired.extend(ready_release.into_iter().map(|(_, bytes, obj)| (stamp, bytes, obj)));
                RETIRED_QUEUED.fetch_add(count, Ordering::SeqCst);
                Vec::new()
            }
        };
        drop(drop_now);
    }
}

pub(crate) fn submissions() -> (u64, u64) {
    (STARTED.load(Ordering::Acquire), FINISHED.load(Ordering::Acquire))
}

type Small = (crate::allocators::Lease, ID3D12GraphicsCommandList);

type SmallList = (
    u64,
    Option<crate::allocators::Lease>,
    ID3D12GraphicsCommandList,
    Vec<std::sync::Arc<crate::shadow::Shadow>>,
);
static SMALL_LISTS: Mutex<Vec<SmallList>> = Mutex::new(Vec::new());
static SMALL_COMPUTE_LISTS: Mutex<Vec<SmallList>> = Mutex::new(Vec::new());

type CopyList = (u64, Option<crate::allocators::Lease>, ID3D12GraphicsCommandList);
static COPY_LISTS: Mutex<Vec<CopyList>> = Mutex::new(Vec::new());

fn keep_small(number: u64, small: Small, held: Vec<std::sync::Arc<crate::shadow::Shadow>>) {
    keep_small_for(false, number, small, held);
}

fn keep_small_for(compute: bool, number: u64, (lease, list): Small, held: Vec<std::sync::Arc<crate::shadow::Shadow>>) {
    lease.closed();
    let pool = if compute { &SMALL_COMPUTE_LISTS } else { &SMALL_LISTS };
    pool.lock().unwrap_or_else(|e| e.into_inner()).push((number, Some(lease), list, held));
}

fn keep_copy(number: u64, (lease, list): Small) {
    lease.closed();
    COPY_LISTS.lock().unwrap_or_else(|e| e.into_inner()).push((number, Some(lease), list));
}

type EarlyBuffers = (u64, Vec<ID3D12Resource>);
static EARLY_BUFFERS: Mutex<Vec<EarlyBuffers>> = Mutex::new(Vec::new());

static EARLY_NUMBER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn early_go_before(early: u64, number: u64) -> bool {
    early != 0 && early == number
}

#[cfg(test)]
#[test]
fn only_the_submission_early_copies_went_with_goes_behind_them() {
    assert!(!early_go_before(0, 0) && !early_go_before(0, 1));
    assert_eq!([7, 8, 9].map(|n| early_go_before(8, n)), [false, true, false]);
}

fn release_early_at(completed: u64) {
    let mut held = EARLY_BUFFERS.lock().unwrap_or_else(|e| e.into_inner());
    let ready = held.partition_point(|(at, _)| *at <= completed);
    let expired: Vec<_> = held.drain(..ready).collect();
    drop(held);
    drop(expired);
}

fn release_early(host: &Host) {
    let completed = unsafe { host.copy_fence.GetCompletedValue() };
    release_early_at(completed);
}

#[cfg(test)]
mod early_release_tests {
    use super::*;

    #[test]
    fn early_uploads_stay_until_the_copy_fence_reaches_them() {
        EARLY_BUFFERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend([(1, Vec::new()), (3, Vec::new()), (5, Vec::new())]);
        release_early_at(0);
        assert_eq!(
            EARLY_BUFFERS.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(at, _)| *at).collect::<Vec<_>>(),
            [1, 3, 5]
        );
        release_early_at(3);
        assert_eq!(
            EARLY_BUFFERS.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(at, _)| *at).collect::<Vec<_>>(),
            [5]
        );
        release_early_at(u64::MAX);
        assert!(EARLY_BUFFERS.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
    }
}

fn copy_wait_cpu() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_COPY_WAIT_CPU"))
}

const COPY_WAIT_CPU_MS: u32 = 4;

fn copies_reached_soon(fence: &ID3D12Fence, value: u64) -> bool {
    thread_local! {
        static EVENT: Option<HANDLE> = unsafe { CreateEventW(None, false, false, None) }.ok();
    }
    EVENT.with(|event| {
        let Some(event) = *event else { return false };
        unsafe {
            if fence.SetEventOnCompletion(value, event).is_err() {
                return false;
            }
            let _ = WaitForSingleObject(event, COPY_WAIT_CPU_MS);
            fence.GetCompletedValue() >= value
        }
    })
}

pub(crate) fn heap_early() {
    if let Some(host) = host_if_initialized() {
        host.try_feed_early(false, crate::heapfeed::take_for_send);
    }
}

pub(crate) fn copies_ahead() -> bool {
    if !crate::heapfeed::may_go_ahead() {
        return false;
    }
    let Some(host) = host_if_initialized() else { return false };
    let began = std::time::Instant::now();
    let Some(copies) = host.try_feed_early(true, crate::heapfeed::take_for_send) else {
        crate::feed::add(crate::feed::AHEAD_BUSY, 1);
        return false;
    };
    if copies == 0 {
        return false;
    }
    crate::feed::add(crate::feed::AHEAD, 1);
    crate::feed::add(crate::feed::AHEAD_COPIES, copies as u64);
    crate::feed::add(crate::feed::AHEAD_US, began.elapsed().as_micros() as u64);
    crate::flip::COPIES_SENT[1].fetch_add(1, Ordering::Relaxed);
    true
}

static COPIES_UNSIGNALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static COPY_WAITS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

static COPY_COUNTS: [std::sync::atomic::AtomicU64; 2 * COPY_CLASSES + 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2 * COPY_CLASSES + 2];
const COPY_LIST_COUNT: usize = 2 * COPY_CLASSES;
const COPY_SIGNAL_COUNT: usize = 2 * COPY_CLASSES + 1;

#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum CopyClass {
    Heap = 0,
    Object = 1,
    Taken = 2,
    Pieces = 3,
}

const COPY_CLASSES: usize = 4;
const _: () = assert!(COPY_CLASSES == crate::traffic::CLASSES);

pub(crate) struct CopyUp {
    pub(crate) class: CopyClass,
    pub(crate) to: ID3D12Resource,
    pub(crate) from: ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) at: u64,
    pub(crate) len: u64,
}

pub(crate) const ZEROS_LEN: u64 = 1 << 16;

pub(crate) fn zero_pieces(len: u64, tail: u64) -> impl Iterator<Item = (u64, u64)> {
    (0..tail.div_ceil(ZEROS_LEN)).map(move |i| {
        let done = i * ZEROS_LEN;
        (len + done, (tail - done).min(ZEROS_LEN))
    })
}

pub(crate) struct CopyRef<'a> {
    pub(crate) class: CopyClass,
    pub(crate) to: &'a ID3D12Resource,
    pub(crate) from: &'a ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) at: u64,
    pub(crate) len: u64,
}

#[derive(Default)]
struct Spans(std::collections::BTreeMap<u64, u64>);

impl Spans {
    fn gaps(&self, from: u64, to: u64, out: &mut Vec<(u64, u64)>) {
        let mut at = self.0.range(..=from).next_back().map_or(from, |(_, &end)| end.max(from));
        for (&a, &b) in self.0.range(from..to) {
            if a > at {
                out.push((at, a));
            }
            at = at.max(b);
        }
        if at < to {
            out.push((at, to));
        }
    }

    fn covers(&self, from: u64, to: u64) -> bool {
        self.0.range(..=from).next_back().is_some_and(|(_, &end)| end >= to)
    }

    fn meets(&self, from: u64, to: u64) -> bool {
        self.0.range(..to).next_back().is_some_and(|(_, &end)| end > from)
    }

    fn add(&mut self, mut from: u64, mut to: u64, scratch: &mut Vec<u64>) {
        if let Some((&a, &b)) = self.0.range(..=from).next_back()
            && b >= from
        {
            from = a;
            to = to.max(b);
        }
        scratch.clear();
        scratch.extend(self.0.range(from..=to).map(|(&a, _)| a));
        for &a in scratch.iter() {
            if let Some(b) = self.0.remove(&a) {
                to = to.max(b);
            }
        }
        self.0.insert(from, to);
    }
}

mod copy_stream;
pub(crate) mod objectstage;
pub(crate) mod joined;
mod scopes;
pub(crate) mod sendprep;

fn copy_runs(copies: &[CopyRef<'_>]) -> Vec<Vec<usize>> {
    copy_runs_core(copies.len(), |i| {
        let c = &copies[i];
        (c.to.as_raw() as usize, c.at, c.len)
    })
}

fn copy_last_bytes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_COPY_LAST_BYTES");
        if on {
            tracing::info!("the copy queue: bytes a later copy of the same send writes are left out (LEILA_COPY_LAST_BYTES=1)");
        }
        on
    });
    configured != crate::flip::on(crate::flip::COPY_LAST_BYTES)
}

pub(crate) static COPIES_CUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn last_bytes<'a>(copies: &[CopyRef<'a>], cut: &mut Vec<CopyRef<'a>>) -> bool {
    let Some(parts) = last_parts(copies.len(), |i| {
        let c = &copies[i];
        (c.to.as_raw() as usize, c.at, c.len)
    }) else {
        return false;
    };
    let all: u64 = copies.iter().map(|c| c.len).sum();
    let left: u64 = parts.iter().map(|p| p.2).sum();
    crate::traffic::add(crate::traffic::CUT, all - left);
    COPIES_CUT.store(true, Ordering::Relaxed);
    cut.extend(parts.into_iter().map(|(i, skip, len)| {
        let c = &copies[i];
        CopyRef { class: c.class, to: c.to, from: c.from, offset: c.offset + skip, at: c.at + skip, len }
    }));
    true
}

fn last_parts(n: usize, get: impl Fn(usize) -> (usize, u64, u64)) -> Option<Vec<(usize, u64, u64)>> {
    let mut order: Vec<(usize, u64, u64)> = (0..n).map(&get).collect();
    if order.iter().any(|&(_, at, len)| at.checked_add(len).is_none()) {
        return None;
    }
    order.sort_unstable();
    if !order.windows(2).any(|w| w[0].0 == w[1].0 && w[0].1 + w[0].2 > w[1].1) {
        return None;
    }
    let mut later: FastMap<usize, Spans> = FastMap::default();
    let (mut gaps, mut scratch) = (Vec::new(), Vec::new());
    let mut parts: Vec<(usize, u64, u64, u64)> = Vec::with_capacity(n);
    for i in (0..n).rev() {
        let (to, at, len) = get(i);
        if len == 0 {
            continue;
        }
        let spans = later.entry(to).or_default();
        gaps.clear();
        spans.gaps(at, at + len, &mut gaps);
        parts.extend(gaps.iter().map(|&(a, b)| (i, a - at, b - a, a)));
        spans.add(at, at + len, &mut scratch);
    }
    parts.sort_unstable_by_key(|&(i, _, _, at)| (get(i).0, at));
    Some(parts.into_iter().map(|(i, skip, len, _)| (i, skip, len)).collect())
}

#[derive(Default)]
struct GenSpans {
    gen_id: u32,
    spans: Spans,
}

fn ordered_copies(items: &[(usize, u64, u64, u32)]) -> bool {
    let mut ends = [(0usize, 0u64); 8];
    let mut used = 0;
    for &(id, at, end, _) in items {
        if end <= at || end == u64::MAX {
            return false;
        }
        if let Some((_, last)) = ends[..used].iter_mut().find(|(key, _)| *key == id) {
            if at < *last {
                return false;
            }
            *last = end;
        } else {
            if used == ends.len() {
                return false;
            }
            ends[used] = (id, end);
            used += 1;
        }
    }
    true
}

fn copy_runs_core(n: usize, get: impl Fn(usize) -> (usize, u64, u64)) -> Vec<Vec<usize>> {
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![vec![0]];
    }
    thread_local! {
        static COPY_RUNS_SCRATCH: std::cell::RefCell<(
            Vec<(usize, u64, u64, u32)>,
            Vec<u8>,
            Spans,
            FastMap<usize, GenSpans>,
            Vec<u64>,
            u32,
        )> = std::cell::RefCell::new((
            Vec::new(),
            Vec::new(),
            Spans::default(),
            FastMap::default(),
            Vec::new(),
            0,
        ));
    }
    COPY_RUNS_SCRATCH.with(|cell| {
        let (items, state, cluster_spans, run_map, scratch, gen_ctr) = &mut *cell.borrow_mut();
        items.clear();
        if items.capacity() < n {
            items.reserve(n - items.capacity());
        }
        let mut any_zero = false;
        for i in 0..n {
            let (to, at, len) = get(i);
            if len == 0 {
                any_zero = true;
            }
            items.push((to, at, at.saturating_add(len), i as u32));
        }
        if n >= 16 && ordered_copies(items) {
            return vec![(0..n).collect()];
        }
        items.sort_unstable_by_key(|&(to, at, _, _)| (to, at));

        state.clear();
        state.resize(n, 1);
        let mut any_clustered = false;
        let mut kept_count = n;

        let mut start = 0usize;
        while start < n {
            let to = items[start].0;
            let mut max_end = items[start].2;
            let mut end = start + 1;
            while end < n && items[end].0 == to {
                let cur_at = items[end].1;
                if cur_at < max_end || (any_zero && cur_at <= max_end) {
                    if items[end].2 > max_end {
                        max_end = items[end].2;
                    }
                    end += 1;
                } else {
                    break;
                }
            }
            let clen = end - start;
            if clen == 1 {
            } else if clen == 2 && !any_zero {
                let mut a = items[start];
                let mut b = items[start + 1];
                if a.3 > b.3 {
                    std::mem::swap(&mut a, &mut b);
                }
                if b.1 <= a.1 && b.2 >= a.2 {
                    state[a.3 as usize] = 0;
                    kept_count -= 1;
                } else {
                    state[a.3 as usize] = 2;
                    state[b.3 as usize] = 2;
                    any_clustered = true;
                }
            } else if !any_zero
                && items[start].1 == items[end - 1].1
                && max_end != u64::MAX
                && items[start..end].iter().all(|item| item.2 == max_end)
            {
                let mut last = 0;
                for &(_, _, _, idx) in &items[start..end] {
                    state[idx as usize] = 0;
                    last = last.max(idx as usize);
                }
                state[last] = 1;
                kept_count -= clen - 1;
            } else {
                let cluster = &mut items[start..end];
                cluster.sort_unstable_by(|a, b| b.3.cmp(&a.3));
                cluster_spans.0.clear();
                let mut survivors = 0usize;
                let mut last_survivor = 0usize;
                for &(_, at, end_at, idx) in cluster.iter() {
                    if !cluster_spans.covers(at, end_at) {
                        cluster_spans.add(at, end_at, scratch);
                        survivors += 1;
                        last_survivor = idx as usize;
                    } else {
                        state[idx as usize] = 0;
                        kept_count -= 1;
                    }
                }
                if survivors >= 2 {
                    for &(_, _, _, idx) in cluster.iter() {
                        if state[idx as usize] != 0 {
                            state[idx as usize] = 2;
                        }
                    }
                    any_clustered = true;
                } else if survivors == 1 {
                    state[last_survivor] = 1;
                }
            }
            start = end;
        }

        if kept_count == 0 {
            return Vec::new();
        }
        if !any_clustered {
            let mut only = Vec::with_capacity(kept_count);
            for (i, &st) in state.iter().enumerate() {
                if st != 0 {
                    only.push(i);
                }
            }
            return vec![only];
        }

        *gen_ctr = gen_ctr.wrapping_add(1);
        if *gen_ctr == 0 {
            run_map.clear();
            *gen_ctr = 1;
        }
        let mut cur_gen = *gen_ctr;
        let mut runs: Vec<Vec<usize>> = Vec::new();
        for i in 0..n {
            let st = state[i];
            if st == 0 {
                continue;
            }
            if st == 1 {
                if runs.is_empty() {
                    runs.push(Vec::new());
                }
                runs.last_mut().unwrap().push(i);
                continue;
            }
            let (to, at, len) = get(i);
            let end_at = at + len;
            let conflict = runs.is_empty()
                || run_map
                    .get(&to)
                    .is_some_and(|g| g.gen_id == cur_gen && g.spans.meets(at, end_at));
            if conflict {
                runs.push(Vec::new());
                *gen_ctr = gen_ctr.wrapping_add(1);
                if *gen_ctr == 0 {
                    run_map.clear();
                    *gen_ctr = 1;
                }
                cur_gen = *gen_ctr;
            }
            let entry = run_map.entry(to).or_default();
            if entry.gen_id != cur_gen {
                entry.spans.0.clear();
                entry.gen_id = cur_gen;
            }
            entry.spans.add(at, end_at, scratch);
            runs.last_mut().unwrap().push(i);
        }
        if run_map.capacity().saturating_mul(std::mem::size_of::<(usize, GenSpans)>()) > KEEP_BYTES {
            run_map.clear();
            run_map.shrink_to_fit();
        }
        runs
    })
}

#[cfg(test)]
mod oversized_generation_tests {
    use super::{downscaled, oversized_generation_warning};

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn an_output_larger_than_its_window_names_the_downscale() {
        let (kw, kh, surplus) = downscaled((3840, 2160), (2560, 1440)).unwrap();
        assert!(close(kw, 2.0 / 3.0) && close(kh, 2.0 / 3.0) && close(surplus, 5.0 / 9.0));
        let said = oversized_generation_warning((3840, 2160), (2560, 1440)).unwrap();
        assert!(
            said.starts_with(
                "frame generation is making 3840x2160 frames shown in a 2560x1440 window, which scales them down (to 67% of their width and 67% of their height): 56% of each generated frame's pixels"
            ),
            "{said}"
        );
        assert!(said.contains("LEILA_RESOLUTION=2560x1440"), "{said}");
        assert!(close(
            downscaled((3840, 2160), (1920, 1080)).unwrap().2,
            0.75
        ));
    }

    #[test]
    fn a_stretched_window_scales_down_only_one_axis() {
        let (kw, kh, surplus) = downscaled((3840, 2160), (5120, 1440)).unwrap();
        assert!(close(kw, 1.0) && close(kh, 2.0 / 3.0) && close(surplus, 1.0 / 3.0));
        let said = oversized_generation_warning((3840, 2160), (5120, 1440)).unwrap();
        assert!(
            said.contains("(to 100% of their width and 67% of their height): 33%"),
            "{said}"
        );
        let (kw, kh, _) = downscaled((5120, 1440), (3440, 1440)).unwrap();
        assert!(close(kw, 3440.0 / 5120.0) && close(kh, 1.0));
    }

    #[test]
    fn an_output_that_fits_its_window_or_an_unknown_size_says_nothing() {
        assert_eq!(downscaled((2560, 1440), (2560, 1440)), None);
        assert_eq!(downscaled((2560, 1440), (3840, 2160)), None);
        assert_eq!(downscaled((3840, 2160), (0, 0)), None);
        assert_eq!(
            oversized_generation_warning((1920, 1080), (2560, 1440)),
            None
        );
    }
}

fn copies_before_tiles() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_COPIES_BEFORE_TILES");
        if on {
            tracing::info!("copy queue: only pieces' copies wait for tile mappings (LEILA_COPIES_BEFORE_TILES=1)");
        }
        on
    });
    configured != crate::flip::on(crate::flip::COPIES_BEFORE_TILES)
}

fn apart(pieces: impl Iterator<Item = (usize, usize)>, mut others: impl Iterator<Item = (usize, usize)>) -> bool {
    let (mut written, mut named) = (Vec::new(), Vec::new());
    for (to, from) in pieces {
        if written.last() != Some(&to) {
            written.push(to);
        }
        if named.last() != Some(&from) {
            named.push(from);
        }
    }
    named.extend_from_slice(&written);
    for names in [&mut written, &mut named] {
        names.sort_unstable();
        names.dedup();
    }
    others.all(|(to, from)| named.binary_search(&to).is_err() && written.binary_search(&from).is_err())
}

#[cfg(test)]
mod copy_runs_tests {
    use super::*;

    #[test]
    fn copies_pass_the_pieces_only_where_they_share_no_written_buffer() {
        let pieces = [(10, 1), (10, 1), (11, 2), (10, 1)];
        let pass = |others: &[(usize, usize)]| apart(pieces.into_iter(), others.iter().copied());
        assert!(pass(&[(20, 3), (21, 1), (20, 2)]));
        assert!(pass(&[]));
        for shared in [(10, 3), (11, 3), (1, 3), (2, 3), (20, 10), (20, 11)] {
            assert!(!pass(&[(20, 3), shared]), "{shared:?}");
        }
    }

    #[test]
    fn zero_pieces_cover_the_tail_and_nothing_else() {
        assert_eq!(zero_pieces(1024, 0).count(), 0);
        assert_eq!(zero_pieces(1024, 64_512).collect::<Vec<_>>(), [(1024, 64_512)]);
        assert_eq!(zero_pieces(0, ZEROS_LEN).collect::<Vec<_>>(), [(0, ZEROS_LEN)]);
        assert_eq!(
            zero_pieces(100, 2 * ZEROS_LEN + 7).collect::<Vec<_>>(),
            [(100, ZEROS_LEN), (100 + ZEROS_LEN, ZEROS_LEN), (100 + 2 * ZEROS_LEN, 7)]
        );
    }

    #[test]
    fn repeated_copy_spans_keep_the_last_input_index() {
        let mut batch = Vec::new();
        for _ in 0..32 {
            batch.extend([(1, 12, 7), (2, 12, 7), (1, 19, 7)]);
        }
        let runs = copy_runs_core(batch.len(), |i| batch[i]);
        assert_eq!(runs, vec![vec![93, 94, 95]]);
        assert_eq!(runs, copy_runs_ref(&batch));

        for tail in [(1, 12, 5), (1, 18, 3), (1, 19, 0)] {
            batch.push(tail);
            assert_eq!(copy_runs_core(batch.len(), |i| batch[i]), copy_runs_ref(&batch));
            batch.pop();
        }
    }

    fn copy_runs_ref(copies: &[(usize, u64, u64)]) -> Vec<Vec<usize>> {
        if copies.is_empty() {
            return Vec::new();
        }
        if copies.len() == 1 {
            return vec![vec![0]];
        }
        let mut later: std::collections::HashMap<usize, Spans> = std::collections::HashMap::new();
        let mut kept = vec![false; copies.len()];
        let mut scratch = Vec::new();
        for (i, &(to, at, len)) in copies.iter().enumerate().rev() {
            let later = later.entry(to).or_default();
            if !later.covers(at, at + len) {
                kept[i] = true;
                later.add(at, at + len, &mut scratch);
            }
        }
        let mut runs: Vec<Vec<usize>> = Vec::new();
        let mut run: std::collections::HashMap<usize, Spans> = std::collections::HashMap::new();
        for (i, &(to, at, len)) in copies.iter().enumerate().filter(|(i, _)| kept[*i]) {
            if runs.is_empty() || run.get(&to).is_some_and(|s| s.meets(at, at + len)) {
                runs.push(Vec::new());
                run.clear();
            }
            run.entry(to).or_default().add(at, at + len, &mut scratch);
            if let Some(last) = runs.last_mut() {
                last.push(i);
            }
        }
        runs
    }

    #[test]
    fn ordered_copies_preserve_interleaved_destinations_and_reject_ambiguity() {
        let mut batch: Vec<_> = (0..128u64).map(|i| ((i % 8) as usize, i / 8 * 4, 4)).collect();
        let check = |batch: &[(usize, u64, u64)], ordered| {
            let items: Vec<_> = batch.iter().enumerate()
                .map(|(i, &(id, at, len))| (id, at, at.saturating_add(len), i as u32))
                .collect();
            assert_eq!(ordered_copies(&items), ordered);
            assert_eq!(copy_runs_core(batch.len(), |i| batch[i]), copy_runs_ref(batch));
        };
        check(&batch, true);
        for tail in [(0, 63, 4), (0, 0, 4), (8, 64, 4), (0, 64, 0)] {
            batch.push(tail);
            check(&batch, false);
            batch.pop();
        }
        assert!(!ordered_copies(&[(0, u64::MAX - 1, u64::MAX, 0)]));
    }

    #[test]
    fn the_last_parts_write_every_byte_once_and_as_the_copies_in_order_do() {
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = |most: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % most
        };
        let mut met = 0;
        for _ in 0..3000 {
            let copies: Vec<(usize, u64, u64)> =
                (0..next(20)).map(|_| (next(3) as usize, next(80), next(24))).collect();
            let mut want = [[None; 128]; 3];
            for (i, &(to, at, len)) in copies.iter().enumerate() {
                (at..at + len).for_each(|b| want[to][b as usize] = Some((i, b - at)));
            }
            let Some(parts) = last_parts(copies.len(), |i| copies[i]) else {
                assert!(copies.iter().enumerate().all(|(i, a)| copies[..i].iter().all(|b| {
                    a.0 != b.0 || a.2 == 0 || b.2 == 0 || a.1 + a.2 <= b.1 || b.1 + b.2 <= a.1
                })));
                continue;
            };
            met += 1;
            let mut got = [[None; 128]; 3];
            for &(i, skip, len) in &parts {
                let (to, at, whole) = copies[i];
                assert!(len > 0 && skip + len <= whole);
                for b in skip..skip + len {
                    assert_eq!(got[to][(at + b) as usize].replace((i, b)), None);
                }
            }
            assert_eq!(got, want);
            let runs = copy_runs_core(parts.len(), |k| (copies[parts[k].0].0, copies[parts[k].0].1 + parts[k].1, parts[k].2));
            assert!(runs.len() <= 1);
        }
        assert!(met > 1000);
        assert_eq!(last_parts(2, |i| (1, u64::MAX - 4, 8 * i as u64)), None);
        assert_eq!(last_parts(3, |i| [(1, 0, 8), (1, 8, 8), (2, 4, 8)][i]), None);
    }

    #[test]
    fn copy_runs_matches_reference_fuzz() {
        let mut seed: u64 = 0x1234_5678_9ABC_DEF0;
        let mut next = || -> u64 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let fixed: Vec<Vec<(usize, u64, u64)>> = vec![
            vec![],
            vec![(1, 0, 16)],
            vec![(1, 0, 20), (1, 0, 10), (1, 10, 10)],
            vec![(1, 5, 10), (1, 0, 10), (1, 10, 10)],
            vec![(1, 0, 10), (1, 10, 10), (1, 5, 10)],
            vec![(1, 5, 0), (1, 0, 5), (1, 5, 10)],
            vec![(1, 0, 5), (1, 5, 0), (1, 5, 10)],
            vec![(1, 0, 10), (2, 0, 10), (1, 0, 10), (3, 0, 10)],
        ];
        for case in &fixed {
            let expected = copy_runs_ref(case);
            let actual = copy_runs_core(case.len(), |i| case[i]);
            assert_eq!(actual, expected, "fixed case failed: {case:?}");
        }
        for _ in 0..2000 {
            let n = (next() % 40) as usize;
            let bufs = 1 + (next() % 5) as usize;
            let max_off = 1 + (next() % 64);
            let mut case = Vec::with_capacity(n);
            for _ in 0..n {
                let to = 1 + (next() as usize % bufs);
                let at = next() % max_off;
                let len = if next() % 20 == 0 { 0 } else { 1 + (next() % 16) };
                case.push((to, at, len));
            }
            let expected = copy_runs_ref(&case);
            let actual = copy_runs_core(case.len(), |i| case[i]);
            assert_eq!(actual, expected, "fuzz case failed: {case:?}");
        }
    }
}

pub(crate) fn copy_line(frames: f64) {
    let c: [u64; 2 * COPY_CLASSES + 2] = std::array::from_fn(|i| COPY_COUNTS[i].swap(0, Ordering::Relaxed));
    let waits = COPY_WAITS.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
    for i in 0..COPY_CLASSES {
        crate::traffic::add(crate::traffic::QUEUE + i, c[2 * i + 1]);
    }
    if c.iter().all(|&v| v == 0) && waits == [0, 0] {
        return;
    }
    let n = |v: u64| v as f64 / frames;
    let mb = |v: u64| v as f64 / 1e6 / frames;
    let class = |k: CopyClass| (n(c[2 * k as usize]), mb(c[2 * k as usize + 1]));
    let [h, o, t, w] = [CopyClass::Heap, CopyClass::Object, CopyClass::Taken, CopyClass::Pieces].map(class);
    macro_rules! copy_say {
        ($($t:tt)*) => {
            if crate::cardzones::times() { tracing::info!($($t)*) } else { tracing::debug!($($t)*) }
        };
    }
    copy_say!(
        "the copy queue per frame: copies sent (MB) of the fed graphics heap {:.1} ({:.2}), of buffer objects {:.1} \
         ({:.2}), of taken buffers {:.1} ({:.2}), of pieces {:.1} ({:.2}); {:.1} lists, {:.1} fence \
         signals; host submissions put behind it {:.1}, of them {:.1} it had not reached",
        h.0,
        h.1,
        o.0,
        o.1,
        t.0,
        t.1,
        w.0,
        w.1,
        n(c[COPY_LIST_COUNT]),
        n(c[COPY_SIGNAL_COUNT]),
        n(waits[0]),
        n(waits[1]),
    );
}

struct Retired(#[allow(dead_code)] Box<dyn std::any::Any>);
unsafe impl Send for Retired {}

pub(crate) fn now_ms() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

static COARSE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn tick() {
    COARSE_MS.fetch_max(now_ms(), Ordering::Relaxed);
}

pub(crate) fn moment() -> u64 {
    let ms = match COARSE_MS.load(Ordering::Relaxed) {
        0 => now_ms(),
        ms => ms,
    };
    (crate::frame::current() << 32) | ((ms / 100) & 0xffff_ffff)
}

pub(crate) fn fresh_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn note_used(used: &std::sync::atomic::AtomicU64) {
    let now = moment();
    if used.load(Ordering::Relaxed) != now {
        used.store(now, Ordering::Relaxed);
    }
}

pub(crate) fn long_ago(moment: u64, ms: u64, frames: u64) -> bool {
    let now = self::moment();
    let tenths = (now & 0xffff_ffff).saturating_sub(moment & 0xffff_ffff);
    (now >> 32).saturating_sub(moment >> 32) >= frames && tenths * 100 >= ms
}

pub(crate) fn memory_headroom() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
    ok.then_some((m.ullAvailPageFile, m.ullAvailPhys))
}

pub(crate) fn available_physical_ram() -> Option<u64> {
    memory_headroom().map(|(_, phys)| phys)
}

pub(crate) fn available_commit_headroom() -> Option<u64> {
    memory_headroom().map(|(commit, _)| commit)
}

pub(crate) fn total_physical_ram() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
    ok.then_some(m.ullTotalPhys)
}

pub(crate) fn ram_idle_ms(avail_phys: Option<u64>) -> u64 {
    const GIB: u64 = 1024 * 1024 * 1024;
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

fn host_ram_floor_mb() -> u64 {
    static FLOOR: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *FLOOR.get_or_init(|| host_ram_floor_from(std::env::var("LEILA_HOST_RAM_FLOOR_MB").ok().as_deref()))
}

fn host_ram_floor_from(value: Option<&str>) -> u64 {
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(768)
        .min(1 << 26)
}

fn host_ram_ok_for(avail: Option<u64>, floor_mb: u64) -> bool {
    floor_mb == 0 || avail.map_or(true, |a| (a >> 20) >= floor_mb)
}

pub(crate) fn host_ram_ok() -> bool {
    host_ram_ok_for(available_physical_ram(), host_ram_floor_mb())
}

#[cfg(test)]
mod host_ram_floor_tests {
    use super::*;

    #[test]
    fn the_ram_floor_is_a_megabyte_count_with_a_sane_default() {
        assert_eq!(host_ram_floor_from(None), 768);
        assert_eq!(host_ram_floor_from(Some("512")), 512);
        assert_eq!(host_ram_floor_from(Some(" 0 ")), 0);
        assert_eq!(host_ram_floor_from(Some("soon")), 768);
    }

    #[test]
    fn the_measured_death_state_is_not_room() {
        assert!(!host_ram_ok_for(Some(147 << 20), 768));
        assert!(host_ram_ok_for(Some(768 << 20), 768));
        assert!(!host_ram_ok_for(Some((768 << 20) - (1 << 20)), 768));
    }

    #[test]
    fn unknown_ram_and_a_zero_floor_count_as_room() {
        assert!(host_ram_ok_for(None, 768));
        assert!(host_ram_ok_for(Some(0), 0));
        assert!(host_ram_ok_for(None, 0));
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

#[inline]
fn should_sweep_before_submit(behind: bool, now: u64, last_swept: u64) -> bool {
    !behind || now > last_swept + SWEEP_SETTLE_MS
}

fn sweep() {
    tick();
    crate::descriptor::stage::sweep();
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
    crate::pipeline::save_lists_soon();
    crate::shadow::let_go_idle();
    let finished = finished();
    crate::shadow::trim_uploads(finished, now);
    crate::heapfeed::trim_uploads(finished, now);
    crate::cardroom::tick();
    crate::cardwindow::tick();
    crate::heaps::trim_idle();
}

pub(crate) fn finished() -> u64 {
    FINISHED.load(Ordering::Acquire)
}

pub(crate) fn copies_ran(value: u64) -> bool {
    host_if_initialized().is_some_and(|host| unsafe { host.copy_fence.GetCompletedValue() } >= value)
}

pub(crate) fn started() -> u64 {
    STARTED.load(Ordering::Acquire)
}

pub(crate) fn d3d12_debug_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_D3D12_DEBUG"))
}

pub(crate) fn d3d12_gbv_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| d3d12_debug_on() && leila_core::switch::on("LEILA_D3D12_GBV"))
}

fn notes_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_NOTE_BUFFERS").is_some_and(|v| v == "1"))
}

pub(crate) fn note_buffer(what: &'static str, buffer: &ID3D12Resource, size: u64) {
    if size < (1 << 20) || !notes_on() {
        return;
    }
    let at = unsafe { buffer.GetGPUVirtualAddress() };
    tracing::debug!(what, size, at = format_args!("{at:#x}"), "noted host objects: a buffer made");
    Gone::attach(buffer, what, format!("size={size} at={at:#x}"));
}

pub(crate) fn note_texture(what: &'static str, texture: &ID3D12Resource) {
    if !notes_on() {
        return;
    }
    let Some(host) = host() else { return };
    let (desc, size) = unsafe {
        let desc = texture.GetDesc();
        (desc, host.device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes)
    };
    if size < (1 << 20) {
        return;
    }
    let shape = format!(
        "size={size} {}x{}x{} levels={} format={} flags={:#x}",
        desc.Width, desc.Height, desc.DepthOrArraySize, desc.MipLevels, desc.Format.0, desc.Flags.0
    );
    tracing::debug!(what, "noted host objects: a texture made, {shape}");
    Gone::attach(texture, what, shape);
}

#[repr(C)]
struct Gone {
    methods: &'static GoneMethods,
    refs: AtomicU32,
    what: &'static str,
    shape: String,
    #[cfg(feature = "diagnostics")]
    object: usize,
}

#[repr(C)]
struct GoneMethods {
    query: unsafe extern "system" fn(*mut std::ffi::c_void, *const windows::core::GUID, *mut *mut std::ffi::c_void) -> windows::core::HRESULT,
    add_ref: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
    release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
}

const GONE_KEY: windows::core::GUID = windows::core::GUID::from_u128(0x5d1c_7a3e_9b42_4f0e_8c61_2a7d_e3b9_0f14);

static GONE_METHODS: GoneMethods = GoneMethods { query: Gone::query, add_ref: Gone::add_ref, release: Gone::release };

impl Gone {
    fn attach(object: &ID3D12Resource, what: &'static str, shape: String) {
        Gone::attach_as(object, &GONE_KEY, what, shape);
    }

    fn attach_as(object: &ID3D12Resource, key: &windows::core::GUID, what: &'static str, shape: String) {
        let gone = Box::into_raw(Box::new(Gone {
            methods: &GONE_METHODS,
            refs: AtomicU32::new(1),
            what,
            shape,
            #[cfg(feature = "diagnostics")]
            object: object.as_raw() as usize,
        }));
        let unknown = unsafe { windows::core::IUnknown::from_raw(gone.cast()) };
        if let Err(e) = unsafe { object.SetPrivateDataInterface(key, &unknown) } {
            tracing::warn!(error = %e, what, "noted host objects: one takes no private data; its end is not said");
        }
    }

    unsafe extern "system" fn query(
        this: *mut std::ffi::c_void,
        iid: *const windows::core::GUID,
        out: *mut *mut std::ffi::c_void,
    ) -> windows::core::HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        unsafe {
            if !iid.is_null() && *iid == windows::core::IUnknown::IID {
                Gone::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut std::ffi::c_void) -> u32 {
        unsafe { &*this.cast::<Gone>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut std::ffi::c_void) -> u32 {
        let left = unsafe { &*this.cast::<Gone>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = unsafe { Box::from_raw(this.cast::<Gone>()) };
            #[cfg(feature = "diagnostics")]
            if gone.what == crate::shows::WHAT {
                crate::shows::gone(gone.object, &gone.shape);
                return left;
            }
            tracing::debug!(what = gone.what, "noted host objects: one gone, {}", gone.shape);
            #[cfg(feature = "diagnostics")]
            if gone.what == LET_GO_WHAT {
                let mut let_go = LET_GO.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(map) = let_go.as_mut() {
                    map.remove(&gone.object);
                    LET_GO_N.store(map.len(), Ordering::Relaxed);
                }
            }
        }
        left
    }
}

#[cfg(feature = "diagnostics")]
const SHOWN_KEY: windows::core::GUID = windows::core::GUID::from_u128(0x5d1c_7a3e_9b42_4f0e_8c61_2a7d_e3b9_0f16);

#[cfg(feature = "diagnostics")]
pub(crate) fn watch_shown(object: &ID3D12Resource, shape: String) {
    Gone::attach_as(object, &SHOWN_KEY, crate::shows::WHAT, shape);
}

#[cfg(feature = "diagnostics")]
static LET_GO: Mutex<Option<FastMap<usize, String>>> = Mutex::new(None);
#[cfg(feature = "diagnostics")]
static LET_GO_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
const LET_GO_WHAT: &str = "a texture let go at a held slot's null";
#[cfg(feature = "diagnostics")]
const LET_GO_KEY: windows::core::GUID = windows::core::GUID::from_u128(0x5d1c_7a3e_9b42_4f0e_8c61_2a7d_e3b9_0f15);

#[cfg(feature = "diagnostics")]
pub(crate) fn let_go_at_null(texture: &ID3D12Resource, slot: u32, handle: u64, showed: &str, others: impl FnOnce() -> (usize, Vec<u32>)) {
    const LET_GO_LOOKS: u64 = 8;
    const LET_GO_SAID: u64 = 4000;
    static LOOKS: Mutex<(u64, u64)> = Mutex::new((u64::MAX, 0));
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let raw = texture.as_raw() as usize;
    let frame = crate::frame::current();
    let beside = references(texture).saturating_sub(2);
    let d = unsafe { texture.GetDesc() };
    let shape = format!(
        "{}x{}x{} levels={} format={} flags={:#x}",
        d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Format.0, d.Flags.0
    );
    let slots = if beside == 0 {
        "none looked for".to_string()
    } else {
        let look = {
            let mut looks = LOOKS.lock().unwrap_or_else(|e| e.into_inner());
            if looks.0 != frame {
                *looks = (frame, 0);
            }
            looks.1 += 1;
            looks.1 <= LET_GO_LOOKS
        };
        if look {
            let (n, first) = others();
            format!("{n} {first:?}")
        } else {
            "not looked for (the frame's walks are spent)".to_string()
        }
    };
    let said = format!(
        "slot {slot} at {handle:#x}, frame {frame}, {shape}, object {raw:#x}; it showed {showed}; references beside the slot's {beside} (other slots of the heap, lists, staged views, the texture's owner); other slots that keep it: {slots}"
    );
    let first = {
        let mut let_go = LET_GO.lock().unwrap_or_else(|e| e.into_inner());
        let map = let_go.get_or_insert_with(Default::default);
        let first = map.insert(raw, said.clone()).is_none();
        LET_GO_N.store(map.len(), Ordering::Relaxed);
        first
    };
    if SAID.fetch_add(1, Ordering::Relaxed) < LET_GO_SAID {
        tracing::trace!("freed view slots: a held slot's null lets go of a host texture{}: {said}", if first { "" } else { " (let go by another such null before)" });
    }
    if first {
        name(texture, || format!("let go at null: slot {slot} frame {frame} {shape}"));
        Gone::attach_as(texture, &LET_GO_KEY, LET_GO_WHAT, said);
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn shown_after_let_go(texture: &ID3D12Resource, slot: u32, by: &str) {
    if LET_GO_N.load(Ordering::Relaxed) == 0 {
        return;
    }
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let let_go = LET_GO.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(said) = let_go.as_ref().and_then(|map| map.get(&(texture.as_raw() as usize)))
        && SAID.fetch_add(1, Ordering::Relaxed) < 400
    {
        tracing::debug!(
            "freed view slots: slot {slot} is made ({by}) of a host texture a held slot's null let go of (frame {}): {said}",
            crate::frame::current()
        );
    }
}

pub(crate) fn retire<T: 'static>(object: T) {
    #[cfg(test)]
    run_retire_entry_hook();
    if let Some(_gate) = try_enter_idle_retire_gate() {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    let started = {
        let mut win = SUBMIT_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        let last_token = REGISTERING.load(Ordering::SeqCst) & REG_TOKEN_MASK;
        if last_token > win.retired_contiguous {
            RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
            win.pending_retired.push((last_token, Retired(Box::new(object))));
            return;
        }
        STARTED.load(Ordering::SeqCst)
    };
    if started <= FINISHED.load(Ordering::SeqCst) {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    let drop_now = {
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        if started <= FINISHED.load(Ordering::SeqCst) {
            Some(object)
        } else {
            RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
            retired.push((started, Retired(Box::new(object))));
            RETIRED_QUEUED.fetch_add(1, Ordering::SeqCst);
            None
        }
    };
    if let Some(object) = drop_now {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
    }
}

type ReleaseEntry = (u64, usize, Box<dyn std::any::Any + Send>);
static RETIRED_RELEASE: Mutex<Vec<ReleaseEntry>> = Mutex::new(Vec::new());
static REAPER_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const REAPER_BYTE_BUDGET: usize = 64 * 1024 * 1024;

pub(crate) fn retire_release<T: Send + 'static>(bytes: usize, object: T) {
    #[cfg(test)]
    run_retire_entry_hook();
    if let Some(_gate) = try_enter_idle_retire_gate() {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    let started = {
        let mut win = SUBMIT_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        let last_token = REGISTERING.load(Ordering::SeqCst) & REG_TOKEN_MASK;
        if last_token > win.retired_contiguous {
            RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
            win.pending_release.push((last_token, bytes, Box::new(object)));
            return;
        }
        STARTED.load(Ordering::SeqCst)
    };
    if started <= FINISHED.load(Ordering::SeqCst) {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    let drop_now = {
        let mut retired = RETIRED_RELEASE.lock().unwrap_or_else(|e| e.into_inner());
        if started <= FINISHED.load(Ordering::SeqCst) {
            Some(object)
        } else {
            RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
            retired.push((started, bytes, Box::new(object)));
            RETIRED_QUEUED.fetch_add(1, Ordering::SeqCst);
            None
        }
    };
    if let Some(object) = drop_now {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
    }
}

fn reaper_tx() -> Option<&'static std::sync::mpsc::SyncSender<(usize, Vec<ReleaseEntry>)>> {
    static TX: OnceLock<Option<std::sync::mpsc::SyncSender<(usize, Vec<ReleaseEntry>)>>> =
        OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(usize, Vec<ReleaseEntry>)>(64);
        std::thread::Builder::new()
            .name("leila-reaper".into())
            .spawn(move || {
                #[cfg(windows)]
                unsafe {
                    use windows::Win32::System::Threading::{
                        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                    };
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                while let Ok((bytes, batch)) = rx.recv() {
                    drop(batch);
                    if bytes != 0 {
                        REAPER_BYTES.fetch_sub(bytes, Ordering::Relaxed);
                    }
                }
            })
            .ok()
            .map(|_| tx)
    })
    .as_ref()
}

fn bury(finished: u64) {
    let done: Vec<(u64, Retired)> = {
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        if retired.is_empty() {
            Vec::new()
        } else {
            let (done, keep) = std::mem::take(&mut *retired)
                .into_iter()
                .partition(|(at, _)| *at <= finished);
            *retired = keep;
            if !done.is_empty() {
                RETIRED_QUEUED.fetch_sub(done.len(), Ordering::SeqCst);
            }
            done
        }
    };
    drop(done);
    let release_done: Vec<ReleaseEntry> = {
        let mut retired = RETIRED_RELEASE.lock().unwrap_or_else(|e| e.into_inner());
        if retired.is_empty() {
            return;
        }
        let (done, keep) = std::mem::take(&mut *retired)
            .into_iter()
            .partition(|(at, ..)| *at <= finished);
        *retired = keep;
        if !done.is_empty() {
            RETIRED_QUEUED.fetch_sub(done.len(), Ordering::SeqCst);
        }
        done
    };
    if release_done.is_empty() {
        return;
    }
    let batch_bytes = release_done
        .iter()
        .fold(0usize, |acc, (_, b, _)| acc.saturating_add(*b));
    if crate::perf_flags::opt_release_held()
        && batch_bytes <= REAPER_BYTE_BUDGET
        && let Some(tx) = reaper_tx()
    {
        let prev = REAPER_BYTES.fetch_add(batch_bytes, Ordering::Relaxed);
        if prev.saturating_add(batch_bytes) <= REAPER_BYTE_BUDGET {
            if let Err(
                std::sync::mpsc::TrySendError::Full((bytes, batch))
                | std::sync::mpsc::TrySendError::Disconnected((bytes, batch)),
            ) = tx.try_send((batch_bytes, release_done))
            {
                if bytes != 0 {
                    REAPER_BYTES.fetch_sub(bytes, Ordering::Relaxed);
                }
                drop(batch);
            }
            return;
        }
        REAPER_BYTES.fetch_sub(batch_bytes, Ordering::Relaxed);
    }
    drop(release_done);
}

pub(crate) fn reap_now<T: Send + 'static>(bytes: usize, object: T) {
    if crate::perf_flags::opt_release_held()
        && bytes <= REAPER_BYTE_BUDGET
        && let Some(tx) = reaper_tx()
    {
        let prev = REAPER_BYTES.fetch_add(bytes, Ordering::Relaxed);
        if prev.saturating_add(bytes) <= REAPER_BYTE_BUDGET {
            let entry: ReleaseEntry = (0, bytes, Box::new(object));
            if let Err(
                std::sync::mpsc::TrySendError::Full((b, batch))
                | std::sync::mpsc::TrySendError::Disconnected((b, batch)),
            ) = tx.try_send((bytes, vec![entry]))
            {
                if b != 0 {
                    REAPER_BYTES.fetch_sub(b, Ordering::Relaxed);
                }
                drop(batch);
            }
            return;
        }
        REAPER_BYTES.fetch_sub(bytes, Ordering::Relaxed);
    }
    drop(object);
}

static RETIREMENTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

pub(crate) fn retired_waiting() -> usize {
    const ACTIVE_OR_TOKEN_MASK: u64 = REG_COUNT_MASK | REG_TOKEN_MASK;
    let reg = REGISTERING.load(Ordering::SeqCst) & ACTIVE_OR_TOKEN_MASK;
    if reg_count(reg) == 0
        && RETIRED_QUEUED.load(Ordering::SeqCst) == 0
        && (REGISTERING.load(Ordering::SeqCst) & ACTIVE_OR_TOKEN_MASK) == reg
    {
        return 0;
    }
    let pending = if reg_count(reg) == 0
        && (REGISTERING.load(Ordering::SeqCst) & ACTIVE_OR_TOKEN_MASK) == reg
    {
        0
    } else {
        let win = SUBMIT_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        win.pending_retired.len() + win.pending_release.len()
    };
    let retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner()).len();
    let release = RETIRED_RELEASE.lock().unwrap_or_else(|e| e.into_inner()).len();
    retired + release + pending
}

static TRAIL: Mutex<std::collections::VecDeque<(u64, u32, String)>> = Mutex::new(std::collections::VecDeque::new());
const TRAIL_MOST: usize = 96;

pub(crate) fn now_us() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

pub(crate) fn thread_id() -> u32 {
    unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }
}

pub(crate) fn trail(what: impl FnOnce() -> String) {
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

pub(crate) fn submitting_now() -> String {
    let phase = match SUBMITTING[0].load(Ordering::Relaxed) {
        0 => "between submissions",
        1 => "preparing a submission",
        2 => "waiting for the card to run a submission",
        _ => "copying back what a submission wrote",
    };
    format!(
        "the submitting thread is {phase} (of {} lists) for {:.1} ms",
        SUBMITTING[1].load(Ordering::Relaxed),
        now_us().saturating_sub(SUBMITTING[2].load(Ordering::Relaxed)) as f64 / 1000.0
    )
}

pub(crate) fn removal_context() -> String {
    use std::fmt::Write;
    let now = now_us();
    let ms = |at: u64| now.saturating_sub(at) as f64 / 1000.0;
    let phase = SUBMITTING[0].load(Ordering::Relaxed);
    let open = STARTED.load(Ordering::Relaxed).saturating_sub(FINISHED.load(Ordering::Relaxed));
    let card = match (phase, open) {
        (2, _) => String::new(),
        (_, 0) => " (nothing of ours was running on the card)".to_owned(),
        (_, n) => format!(" ({n} submissions started and not finished)"),
    };
    let phase = match phase {
        0 => "between submissions",
        1 => "preparing a submission",
        2 => "waiting for the card to run a submission",
        _ => "copying back what a submission wrote",
    };
    let mut text = format!(
        "the submitting thread was {phase}{card}, of {} lists, for {:.1} ms; {}; objects let go at once {} and after a running submission {}; submissions started {} finished {}",
        SUBMITTING[1].load(Ordering::Relaxed),
        ms(SUBMITTING[2].load(Ordering::Relaxed)),
        crate::pipeline::removal_note(),
        RETIREMENTS[0].load(Ordering::Relaxed),
        RETIREMENTS[1].load(Ordering::Relaxed),
        STARTED.load(Ordering::Relaxed),
        FINISHED.load(Ordering::Relaxed),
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
    tracing::error!("device removal: {}", removal_context());
    let line = match LINE.try_lock() {
        Ok(line) => line,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            tracing::error!("device removal: the line of flights sent ahead was held by another thread; its flights are not said");
            return;
        }
    };
    let flights = flights_of(&line);
    if !flights.is_empty() {
        say_flights(&flights, "in the line at the removal", 0, true);
    }
}

static SUBMISSION_US: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

static COPY_BACK: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

static CARD_CLOCK_US: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

static WORKING: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn working(on: bool) -> bool {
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
    CARD_CLOCK_US[2].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
}

static COPY_CLOCK_US: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeldAt {
    Other,
    Copies,
}

#[derive(Default)]
struct ClockCopies {
    target: u64,
    open: bool,
    since: Option<std::time::Instant>,
    beside: Option<std::time::Instant>,
}

struct CardClock {
    copy_fence: ID3D12Fence,
    copies: std::sync::Condvar,
    fences: [ID3D12Fence; 2],
    host: [ID3D12Fence; 2],
    state: Mutex<ClockState>,
    sent: [std::sync::Condvar; 2],
    waits: [std::sync::Condvar; 2],
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct ClockPoint {
    private: u64,
    host: u64,
}

impl ClockPoint {
    fn advance(&mut self, reuse: Option<u64>) -> Option<u64> {
        if let Some(value) = reuse {
            self.host = self.host.max(value);
            None
        } else {
            self.private += 1;
            Some(self.private)
        }
    }
}

#[cfg(test)]
#[test]
fn tight_clock_preserves_independent_sends_and_host_waits() {
    let mut point = ClockPoint::default();
    assert_eq!(point.advance(None), Some(1));
    assert_eq!(point.advance(Some(40)), None);
    let before_wait = point;
    assert_eq!(point.advance(None), Some(2));
    assert_eq!(point.advance(Some(41)), None);
    assert_eq!(point.advance(Some(39)), None);
    assert_eq!(before_wait, ClockPoint { private: 1, host: 40 });
    assert_eq!(point, ClockPoint { private: 2, host: 41 });
}

fn submit_tight() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_SUBMIT_TIGHT"))
}

struct ClockState {
    sent: [ClockPoint; 2],
    idle: [Option<std::time::Instant>; 2],
    none: Option<(std::time::Instant, u64, u64)>,
    waits: [std::collections::VecDeque<(ClockPoint, HeldAt, u64)>; 2],
    held: [Option<std::time::Instant>; 2],
    both: Option<std::time::Instant>,
    copies: ClockCopies,
}

fn clock_both(state: &mut ClockState) {
    let graphics = crate::queues::GRAPHICS;
    if state.copies.since.is_some() && state.idle[graphics].is_none() && state.held[graphics].is_none() {
        state.copies.beside.get_or_insert_with(std::time::Instant::now);
    } else if let Some(since) = state.copies.beside.take() {
        COPY_CLOCK_US[1].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
    let on = (0..2).all(|q| state.idle[q].is_none() && state.held[q].is_none());
    if on {
        state.both.get_or_insert_with(std::time::Instant::now);
    } else if let Some(since) = state.both.take() {
        CARD_CLOCK_US[3].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

fn card_clock_copies(clock: &'static CardClock) {
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        return;
    };
    let mut seen = 0;
    loop {
        let target = {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
            while state.copies.target == seen {
                state = clock.copies.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            state.copies.target
        };
        unsafe {
            if clock.copy_fence.SetEventOnCompletion(target, event).is_ok() {
                WaitForSingleObject(event, INFINITE);
            }
        }
        seen = target;
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.copies.target == target && !state.copies.open {
            if let Some(since) = state.copies.since.take() {
                COPY_CLOCK_US[0].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
                COPY_CLOCK_US[3].fetch_add(1, Ordering::Relaxed);
            }
            clock_both(&mut state);
        }
    }
}

fn card_clock_held(clock: &'static CardClock, queue: usize) {
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        return;
    };
    let reached = |fence: &ID3D12Fence, value: u64| {
        unsafe {
            if fence.GetCompletedValue() < value && fence.SetEventOnCompletion(value, event).is_ok() {
                WaitForSingleObject(event, INFINITE);
            }
        }
    };
    let other = crate::queues::other(queue);
    loop {
        let (before, at, value) = {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
            loop {
                if let Some(wait) = state.waits[queue].pop_front() {
                    break wait;
                }
                state = clock.waits[queue].wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        reached(&clock.fences[queue], before.private);
        if before.host != 0 {
            reached(&clock.host[queue], before.host);
        }
        let (fence, held) = match at {
            HeldAt::Other => (&clock.host[other], &CARD_CLOCK_US[4 + queue]),
            HeldAt::Copies => (&clock.copy_fence, &COPY_CLOCK_US[2]),
        };
        if unsafe { fence.GetCompletedValue() } >= value {
            continue;
        }
        {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            state.held[queue] = Some(std::time::Instant::now());
            clock_both(&mut state);
        }
        reached(fence, value);
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(since) = state.held[queue].take() {
            held.fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        clock_both(&mut state);
    }
}

unsafe impl Send for CardClock {}
unsafe impl Sync for CardClock {}

fn card_clock_watch(clock: &'static CardClock, queue: usize) {
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        tracing::warn!("card's clock: no event to wait on; its idle times stay 0");
        return;
    };
    CARD_CLOCK_WATCHED[queue].store(true, Ordering::Relaxed);
    let other = crate::queues::other(queue);
    let mut seen = ClockPoint::default();
    loop {
        let target = {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
            while state.sent[queue] == seen {
                state = clock.sent[queue].wait(state).unwrap_or_else(|e| e.into_inner());
            }
            state.sent[queue]
        };
        for (fence, old, new) in [
            (&clock.fences[queue], seen.private, target.private),
            (&clock.host[queue], seen.host, target.host),
        ] {
            unsafe {
                if new > old && fence.SetEventOnCompletion(new, event).is_ok() {
                    WaitForSingleObject(event, INFINITE);
                }
            }
        }
        seen = target;
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.sent[queue] == target && state.idle[queue].is_none() {
            let now = std::time::Instant::now();
            state.idle[queue] = Some(now);
            clock_both(&mut state);
            if state.idle[other].is_some() {
                state.none = Some((now, worked(), crate::feed::waited()));
            }
        }
    }
}

#[derive(Default)]
struct PresentsAhead {
    flying: std::collections::VecDeque<(u64, std::time::Instant)>,
    presents: u64,
    air: (u64, u64),
    call: (u64, u64),
    land: (u64, u64, u64),
}

static PRESENTS_AHEAD: Mutex<Option<PresentsAhead>> = Mutex::new(None);

fn presents_ahead() -> std::sync::MutexGuard<'static, Option<PresentsAhead>> {
    PRESENTS_AHEAD.lock().unwrap_or_else(|e| e.into_inner())
}

fn present_ahead(flown: u64, air: u64, call: std::time::Duration) {
    let mut p = presents_ahead();
    let p = p.get_or_insert_with(PresentsAhead::default);
    let us = call.as_micros() as u64;
    p.presents += 1;
    p.air = (p.air.0 + air, p.air.1.max(air));
    p.call = (p.call.0 + us, p.call.1.max(us));
    p.flying.push_back((flown, std::time::Instant::now()));
}

fn presents_landed(last: u64) {
    let mut p = presents_ahead();
    let Some(p) = p.as_mut() else { return };
    while let Some(&(flown, since)) = p.flying.front() {
        if flown > last {
            break;
        }
        p.flying.pop_front();
        let us = since.elapsed().as_micros() as u64;
        p.land = (p.land.0 + 1, p.land.1 + us, p.land.2.max(us));
    }
}

fn presents_ahead_line() {
    let mut p = presents_ahead();
    let Some(p) = p.as_mut() else { return };
    if p.presents == 0 {
        return;
    }
    let n = p.presents as f64;
    tracing::debug!(
        "presents sent ahead: {} since the last line; earlier presents the card had not finished at each: {:.2} on \
         average, {} at most; the swap chain's Present call {:.2} ms on average, {:.1} ms the longest; from that call \
         to the present's flight landing {:.1} ms on average, {:.1} ms the longest ({} landed)",
        p.presents,
        p.air.0 as f64 / n,
        p.air.1,
        p.call.0 as f64 / n / 1000.0,
        p.call.1 as f64 / 1000.0,
        if p.land.0 == 0 { 0.0 } else { p.land.1 as f64 / p.land.0 as f64 / 1000.0 },
        p.land.2 as f64 / 1000.0,
        p.land.0,
    );
    (p.presents, p.air, p.call, p.land) = (0, (0, 0), (0, 0), (0, 0, 0));
}

static CARD_CLOCK_WATCHED: [std::sync::atomic::AtomicBool; 2] =
    [const { std::sync::atomic::AtomicBool::new(false) }; 2];

fn card_clock_line(frames: f64, ms: f64) -> Option<f64> {
    let since = CARD_CLOCK_US.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
    if crate::feed::clock_log() {
        for (sum, us) in CARD_CLOCK_LOGGED.iter().zip(since) {
            sum.fetch_add(us, Ordering::Relaxed);
        }
    }
    let [idle, behind, stood, both, graphics, compute] = since.map(|us| us as f64 / 1000.0 / frames);
    if !CARD_CLOCK_WATCHED.iter().all(|w| w.load(Ordering::Relaxed)) {
        return None;
    }
    let busy = if ms > 0.0 { (100.0 * (1.0 - idle / ms)).clamp(0.0, 100.0) } else { 0.0 };
    tracing::debug!(
        "the card's clock per frame: nothing of ours queued {idle:.1} ms (the card about {:.0}% busy by this count), \
         {behind:.1} ms of that while the submitting thread was working (the card idle behind us), the rest while the title \
         had not submitted; the submitting thread stood waiting for the card {stood:.1} ms; both host queues had \
         something of ours to run, neither standing at a wait for the other, {both:.1} ms; standing at a wait for \
         the other queue: the graphics queue {graphics:.1} ms, the compute queue {compute:.1} ms",
        busy
    );
    Some(busy)
}

static CARD_CLOCK_LOGGED: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

fn card_clock_logged(frames: f64) {
    if !crate::feed::clock_log() {
        return;
    }
    let [idle, behind, stood, both, graphics, compute] =
        CARD_CLOCK_LOGGED.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames.max(1.0));
    if !CARD_CLOCK_WATCHED.iter().all(|w| w.load(Ordering::Relaxed)) {
        tracing::info!("the card's clock (LEILA_CARD_CLOCK_LOG): not watched");
        return;
    }
    tracing::info!(
        "the card's clock per frame (LEILA_CARD_CLOCK_LOG): idle {idle:.2} ms, {behind:.2} ms of it while a submission was \
         prepared, {:.2} ms with none; the submitting thread waited for the card {stood:.2} ms; both queues running \
         {both:.2} ms; the graphics queue waited for the compute queue {graphics:.2} ms, the compute queue for the \
         graphics queue {compute:.2} ms",
        (idle - behind).max(0.0),
    );
    let [copying, beside, held, batches] = COPY_CLOCK_US.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64);
    let n = frames.max(1.0);
    tracing::info!(
        "the card's copies per frame (LEILA_CARD_CLOCK_LOG): {:.1} batches on the copy queue, {:.2} ms under way ({:.2} ms \
         each), {:.2} ms of it beside graphics work; the graphics queue stood with nothing to run but a wait for them \
         {:.2} ms",
        batches / n,
        copying / 1000.0 / n,
        copying / 1000.0 / batches.max(1.0),
        beside / 1000.0 / n,
        held / 1000.0 / n,
    );
    crate::ablate::card(idle, held / 1000.0 / n);
}

fn card_memory_line([own, shared]: [[u64; 4]; 2]) -> String {
    format!(
        "  card memory, the system's count: the card's own in use {} MB of a budget of {} MB, the PC's shared with the \
         card in use {} MB of {} MB",
        own[1] >> 20,
        own[0] >> 20,
        shared[1] >> 20,
        shared[0] >> 20,
    )
}

fn busy_text(busy: Option<f64>) -> String {
    match busy {
        Some(busy) => format!("the card about {busy:.0}% busy"),
        None => "the card's busy share unknown (no card clock)".to_owned(),
    }
}

pub(crate) static PREPARING: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

pub(crate) static MADE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

pub(crate) static ALIVE: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

pub(crate) static LISTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

pub(crate) fn private_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.PagefileUsage as u64
}

pub(crate) fn private_resident() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        _page_faults: u32,
        _before: [usize; 6],
        pagefile: usize,
        _between: [usize; 2],
        private_working_set: usize,
        _shared_commit: u64,
    }
    let mut c = Counters { cb: size_of::<Counters>() as u32, ..Default::default() };
    let filled = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) } != 0;
    if filled && c.private_working_set != 0 {
        return c.private_working_set as u64;
    }
    c = Counters { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) };
    c.pagefile as u64
}

static ON_FAILURE: OnceLock<fn(&str) -> !> = OnceLock::new();

pub fn on_failure(report: fn(&str) -> !) {
    let _ = ON_FAILURE.set(report);
}

static ON_REPORT: Mutex<Vec<fn()>> = Mutex::new(Vec::new());

pub fn on_report(report: fn()) {
    ON_REPORT.lock().unwrap_or_else(|e| e.into_inner()).push(report);
}

static ON_EVERY_REPORT: OnceLock<fn()> = OnceLock::new();

pub fn on_every_report(report: fn()) {
    let _ = ON_EVERY_REPORT.set(report);
}

static ON_PLACEMENT_LINE: OnceLock<fn()> = OnceLock::new();

pub fn on_placement_line(line: fn()) {
    let _ = ON_PLACEMENT_LINE.set(line);
}

static ON_FRAME_THREAD: OnceLock<fn()> = OnceLock::new();

pub fn on_frame_thread(start: fn()) {
    let _ = ON_FRAME_THREAD.set(start);
}

pub(crate) fn frame_thread() {
    if let Some(start) = ON_FRAME_THREAD.get() {
        start();
    }
}

static ON_RECORDING_THREAD: OnceLock<fn()> = OnceLock::new();

pub fn on_recording_thread(start: fn()) {
    let _ = ON_RECORDING_THREAD.set(start);
}

pub(crate) fn recording_thread() {
    thread_local! {
        static TOLD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if !TOLD.with(|t| t.replace(true))
        && let Some(start) = ON_RECORDING_THREAD.get()
    {
        start();
    }
}

pub(crate) fn fail(what: std::fmt::Arguments) -> ! {
    let mut text = what.to_string();
    let mut removed = false;
    if let Some(host) = host() {
        if let Err(e) = unsafe { host.device.GetDeviceRemovedReason() } {
            removed = true;
            text.push_str(&format!("; device removed: {e}"));
            if dred_on() && !has_dred_report(&text) {
                text.push_str(&host.removal_data(&[]));
            }
            log_removal_context();
            let stopped = std::mem::take(&mut *STOPPED_PIXEL_PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()));
            crate::shader_cache::learn_from_removal(&stopped);
            if let Some(mark) = crumbs_mark() {
                let _ = std::fs::write(mark, b"1");
            }
        }
        match host.log_messages() {
            Some(first) => text.push_str(&format!("; debug layer: {first}")),
            None if host.messages.is_none() => text.push_str(
                "; no debug layer messages (LEILA_D3D12_DEBUG=1, where the D3D12 has the layer; \
                 vkd3d-proton has none, and reports a fault in its own log with VKD3D_CONFIG=fault and \
                 VKD3D_DEBUG=err)",
            ),
            None => {}
        }
    }
    tracing::error!("{text}");
    #[cfg(feature = "aftermath")]
    if removed {
        crate::aftermath::wait_dump();
    }
    if removed && let Some(config) = vkd3d_reports_faults() {
        tracing::error!("device removal: the process ends in 6 s, after vkd3d-proton's fault report (VKD3D_CONFIG={config})");
        std::thread::sleep(std::time::Duration::from_secs(6));
    }
    match ON_FAILURE.get() {
        Some(report) => report(&text),
        None => std::process::abort(),
    }
}

fn has_dred_report(text: &str) -> bool {
    [
        "; page fault",
        "; breadcrumbs",
        "; no device-removed data",
        "; no breadcrumbs",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

#[cfg(test)]
#[test]
fn failure_text_detects_existing_dred_report() {
    for report in [
        "; page fault at 0x1234",
        "; breadcrumbs (done/count, list) []",
        "; no device-removed data from this D3D12",
        "; no breadcrumbs (0x887A0004)",
    ] {
        assert!(has_dred_report(report), "{report}");
    }
    assert!(!has_dred_report("host GPU device removed after a submission"));
}

fn vkd3d_reports_faults() -> Option<String> {
    let config = std::env::var("VKD3D_CONFIG").ok()?;
    config
        .split([',', ';'])
        .any(|o| o == "fault" || o == "breadcrumbs" || o == "breadcrumbs_sync" || o == "breadcrumbs_trace")
        .then_some(config)
}

static HOST: OnceLock<Option<Host>> = OnceLock::new();

pub(crate) fn initialized<T>(cell: &OnceLock<Option<T>>) -> Option<&T> {
    cell.get().and_then(Option::as_ref)
}

pub(crate) fn host_if_initialized() -> Option<&'static Host> {
    initialized(&HOST)
}

pub(crate) fn host_cell() -> &'static OnceLock<Option<Host>> {
    &HOST
}

pub(crate) fn host() -> Option<&'static Host> {
    HOST.get_or_init(|| match create() {
        Ok(host) => {
            if caps_report() {
                let caps = crate::caps::DeviceCaps::probe(&host.device);
                log_caps(&caps);
            }
            crate::perf_flags::direct_miss_stats();
            crate::perf_flags::cbv_remember();
            crate::perf_flags::cbv_cache_ways();
            require_shader_caps(&host.device);
            require_ray_queries(&host.device);
            note_native_16bit(&host.device);
            Some(host)
        }
        Err(e) if e.unsupported => {
            write_fatal(&unsupported_device_text(&e.error.message().to_string(), on_wine()));
            if cfg!(test) {
                None
            } else {
                std::process::exit(EXIT_UNSUPPORTED_GPU);
            }
        }
        Err(e) => {
            tracing::error!(error = %e.error, "host device: no D3D12 device; command lists will not run");
            let missing = barrier_capability();
            let text = if missing != BARRIER_OK {
                barriers_refusal(missing, on_wine())
            } else {
                match setup_failed() {
                    Some(step) => setup_refusal(step, &e.error.to_string(), e.error.code().0),
                    None => no_device_refusal(&e.error.to_string(), on_wine()),
                }
            };
            write_fatal(&text);
            if cfg!(test) {
                None
            } else {
                std::process::exit(EXIT_UNSUPPORTED_GPU);
            }
        }
    })
    .as_ref()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FatalSink {
    Log,
    Stderr,
}

fn fatal_sink() -> FatalSink {
    if tracing::enabled!(tracing::Level::ERROR) {
        FatalSink::Log
    } else {
        FatalSink::Stderr
    }
}

fn write_fatal(text: &str) {
    match fatal_sink() {
        FatalSink::Log => tracing::error!("{text}"),
        FatalSink::Stderr => eprintln!("{text}"),
    }
}

fn caps_report() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_DEVICE_CAPS_REPORT"))
}

fn log_caps(caps: &crate::caps::DeviceCaps) {
    tracing::info!("host device: capabilities: {}", caps.summary());
    let optional: Vec<&str> = caps.missing_shader_features();
    if !optional.is_empty() {
        tracing::warn!(
            "host device: optional shader capabilities this GPU lacks (a translated program that declares one is \
             refused at pipeline creation): {}",
            optional.join(", ")
        );
    }
}

struct HostDeviceError {
    error: windows::core::Error,
    unsupported: bool,
}

impl HostDeviceError {
    fn unsupported(error: windows::core::Error) -> Self {
        Self { error, unsupported: true }
    }
}

impl From<windows::core::Error> for HostDeviceError {
    fn from(error: windows::core::Error) -> Self {
        Self { error, unsupported: false }
    }
}

fn unsupported_device_text(detail: &str, wine: bool) -> String {
    format!(
        "host device: unsupported GPU: the host D3D12 device could not be made: {detail}. The layer needs a Direct3D \
         12 feature level 12.0 GPU with D3D12 enhanced barriers (D3D12_OPTIONS12.EnhancedBarriersSupported), \
         ID3D12Device10 and command lists as ID3D12GraphicsCommandList7. This is a missing GPU or runtime capability, \
         not a lost device. See {SUPPORTED_GPUS}.{}",
        if wine { WINE_SHADER_CAPS } else { "" }
    )
}

fn no_device_refusal(error: &str, wine: bool) -> String {
    format!(
        "host device: no usable D3D12 device ({error}), so leila stops here instead of starting the title with \
         nothing to draw with. The layer needs a Direct3D 12 feature level 12_0 GPU with enhanced barriers \
         (D3D12_OPTIONS12; the bundle's Agility SDK runtime is bin\\D3D12\\D3D12Core.dll). Update the GPU driver, \
         on a laptop or dual-GPU PC select the high-performance GPU for leila.exe (the discrete GPU), and keep \
         Leila\\bin\\D3D12\\D3D12Core.dll. Supported GPUs: {SUPPORTED_GPUS}.{}",
        if wine {
            " Under Wine/Proton the device comes from vkd3d-proton: check that VKD3D_CONFIG has no `nodxr`, and \
             that vkd3d-proton and the Vulkan driver are current."
        } else {
            ""
        }
    )
}

static SETUP_FAILED: Mutex<Option<&'static str>> = Mutex::new(None);

fn setup_failed() -> Option<&'static str> {
    *SETUP_FAILED.lock().unwrap_or_else(|e| e.into_inner())
}

fn step<T>(what: &'static str, result: windows::core::Result<T>) -> windows::core::Result<T> {
    if result.is_err() {
        *SETUP_FAILED.lock().unwrap_or_else(|e| e.into_inner()) = Some(what);
    }
    result
}

fn setup_refusal(what: &str, error: &str, code: i32) -> String {
    format!(
        "host device: the D3D12 device was made, but {what} failed ({error}, HRESULT {code:#010x}), so leila \
         stops here. This is no missing GPU feature: update the GPU driver and close other programs using the \
         GPU heavily; if it keeps happening, attach play.log to an issue."
    )
}

#[cfg(test)]
#[test]
fn a_setup_failure_names_its_step_and_code_and_is_no_missing_feature() {
    let text = setup_refusal("creating the copy fence", "Not enough memory resources", 0x8007000E_u32 as i32);
    assert!(text.starts_with("host device: the D3D12 device was made, but creating the copy fence failed"));
    assert!(text.contains("HRESULT 0x8007000e"), "{text}");
    assert!(text.contains("no missing GPU feature"));
    assert!(!text.contains("D3D12Core.dll"));
    assert_eq!(step("x", Ok::<u8, windows::core::Error>(1)).ok(), Some(1));
}

#[cfg(test)]
#[test]
fn a_run_without_a_device_says_why_and_what_to_check() {
    let text = no_device_refusal("the host device has no D3D12 enhanced barriers", false);
    assert!(text.starts_with("host device: no usable D3D12 device (the host device has no D3D12 enhanced barriers)"));
    for needle in ["driver", "discrete GPU", "D3D12Core.dll", SUPPORTED_GPUS] {
        assert!(text.contains(needle), "{needle:?} missing from {text:?}");
    }
    assert!(!text.contains("vkd3d"));
    assert!(no_device_refusal("x", true).contains("vkd3d-proton"));
}

pub(crate) fn barycentrics_supported(device: &ID3D12Device) -> Option<bool> {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
    let asked = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS3,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    };
    asked.is_ok().then_some(options.BarycentricsSupported.as_bool())
}

pub(crate) fn shader_model_6_6_supported(device: &ID3D12Device) -> Option<bool> {
    let mut model = D3D12_FEATURE_DATA_SHADER_MODEL {
        HighestShaderModel: D3D_SHADER_MODEL_6_6,
    };
    let asked = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_SHADER_MODEL,
            (&raw mut model).cast(),
            size_of_val(&model) as u32,
        )
    };
    asked.is_ok().then_some(model.HighestShaderModel.0 >= D3D_SHADER_MODEL_6_6.0)
}

fn host_wave_lanes(queried: Option<u32>, vendor_id: u32) -> (u32, bool) {
    match queried {
        Some(lanes) if lanes > 0 => (lanes, true),
        _ => (fallback_max_wave(vendor_id), false),
    }
}

pub(crate) fn mesh_shader_tier_supported(device: &ID3D12Device) -> Option<bool> {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
    let asked = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS7,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    };
    asked.is_ok().then_some(options.MeshShaderTier != D3D12_MESH_SHADER_TIER_NOT_SUPPORTED)
}

pub(crate) fn mesh_shaders_supported(device: &ID3D12Device) -> Option<bool> {
    if !mesh_shader_tier_supported(device)? {
        return Some(false);
    }
    shader_model_6_6_supported(device)
}

pub(crate) fn native_16bit_supported(device: &ID3D12Device) -> Option<bool> {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS4::default();
    let asked = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS4,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    };
    asked.is_ok().then_some(options.Native16BitShaderOpsSupported.as_bool())
}

static NATIVE_16BIT: OnceLock<Option<bool>> = OnceLock::new();

pub(crate) fn native_16bit_ops() -> Option<bool> {
    NATIVE_16BIT.get().copied().flatten()
}

fn note_native_16bit(device: &ID3D12Device) {
    let supported = native_16bit_supported(device);
    let _ = NATIVE_16BIT.set(supported);
    if supported == Some(false) {
        tracing::warn!("{}", native_16bit_missing(on_wine()));
    }
}

fn native_16bit_missing(wine: bool) -> String {
    format!(
        "host device: no native 16-bit shader operations (D3D12_OPTIONS4.Native16BitShaderOpsSupported): \
         the shader replacements that use 16-bit floats are not used, and their programs run as translated, \
         which can be slower.{}",
        if wine { WINE_SHADER_CAPS } else { "" }
    )
}

#[derive(Debug, PartialEq, Eq)]
enum RequiredShaderCaps {
    Supported,
    AllowedWithoutMesh,
    Unknown {
        barycentrics_unknown: bool,
        shader_model_unknown: bool,
        mesh_shader_tier_unknown: bool,
    },
    Refused {
        missing_barycentrics: bool,
        missing_shader_model_6_6: bool,
        missing_mesh_shaders: bool,
    },
}

#[cfg(test)]
fn required_shader_caps(
    barycentrics: Option<bool>,
    shader_model_6_6: Option<bool>,
    mesh_shader_tier: Option<bool>,
    allow_without_mesh: bool,
) -> RequiredShaderCaps {
    required_shader_caps_with_stand_in(barycentrics, shader_model_6_6, mesh_shader_tier, allow_without_mesh, false)
}

fn required_shader_caps_with_stand_in(
    barycentrics: Option<bool>,
    shader_model_6_6: Option<bool>,
    mesh_shader_tier: Option<bool>,
    allow_without_mesh: bool,
    stand_in: bool,
) -> RequiredShaderCaps {
    let missing_barycentrics = barycentrics == Some(false) && !stand_in;
    let missing_shader_model_6_6 = shader_model_6_6 == Some(false);
    let missing_mesh_shaders = mesh_shader_tier == Some(false);
    if missing_barycentrics || missing_shader_model_6_6 || (missing_mesh_shaders && !allow_without_mesh) {
        return RequiredShaderCaps::Refused {
            missing_barycentrics,
            missing_shader_model_6_6,
            missing_mesh_shaders,
        };
    }
    if missing_mesh_shaders {
        return RequiredShaderCaps::AllowedWithoutMesh;
    }
    let barycentrics_unknown = barycentrics.is_none();
    let shader_model_unknown = shader_model_6_6.is_none();
    let mesh_shader_tier_unknown = mesh_shader_tier.is_none();
    if barycentrics_unknown || shader_model_unknown || mesh_shader_tier_unknown {
        return RequiredShaderCaps::Unknown {
            barycentrics_unknown,
            shader_model_unknown,
            mesh_shader_tier_unknown,
        };
    }
    RequiredShaderCaps::Supported
}

fn shader_cap_names(
    barycentrics: bool,
    shader_model_6_6: bool,
    mesh_shaders: bool,
) -> &'static str {
    match (barycentrics, shader_model_6_6, mesh_shaders) {
        (true, true, true) => "SV_Barycentrics, shader model 6.6 and mesh shaders",
        (true, true, false) => "SV_Barycentrics and shader model 6.6",
        (true, false, true) => "SV_Barycentrics and mesh shaders",
        (true, false, false) => "SV_Barycentrics",
        (false, true, true) => "shader model 6.6 and mesh shaders",
        (false, true, false) => "shader model 6.6",
        (false, false, true) => "mesh shaders",
        (false, false, false) => "required D3D12 shader capabilities",
    }
}

const WINE_SHADER_CAPS: &str = " Under Wine/Proton these capabilities come from vkd3d-proton: check that \
                                vkd3d-proton and the Vulkan driver are current.";

fn shader_caps_refusal(
    missing_barycentrics: bool,
    missing_shader_model_6_6: bool,
    missing_mesh_shaders: bool,
    wine: bool,
) -> String {
    let missing = shader_cap_names(missing_barycentrics, missing_shader_model_6_6, missing_mesh_shaders);
    let mesh_only = missing_mesh_shaders && !missing_barycentrics && !missing_shader_model_6_6;
    format!(
        "host device: unsupported GPU: it does not support {missing}, which translated pipelines require \
         (D3D12 would refuse them with E_INVALIDARG and the world would not draw). This is a missing GPU \
         capability, not a lost device. GPUs lacking required D3D12 shader capabilities (GTX 10-series, \
         RX 5000 / RDNA 1, Vega, many integrated GPUs) are not supported: {SUPPORTED_GPUS}.{}{}",
        if mesh_only {
            " LEILA_ALLOW_NO_MESH=1 starts the title anyway, with its mesh-shader pipelines refused (their draws dropped) \
             and geometry drawn by them missing."
        } else {
            ""
        },
        if wine { WINE_SHADER_CAPS } else { "" }
    )
}

const BARYCENTRICS_STAND_IN: &str = "host device: no SV_Barycentrics (Intel Arc A-series): shaders that weigh a \
    constant input's vertices or read raw barycentrics take stand-ins (interpolated values, the triangle's middle) \
    so the driver does not refuse them; some shading may differ (LEILA_HOST_BARYCENTRICS=1: as a card that has it)";

fn require_shader_caps(device: &ID3D12Device) {
    let barycentrics = barycentrics_supported(device);
    leila_shader::emit::set_host_barycentrics(barycentrics.unwrap_or(true));
    let stand_in = barycentrics == Some(false) && !leila_shader::emit::host_barycentrics();
    if stand_in {
        tracing::warn!("{BARYCENTRICS_STAND_IN}");
    }
    let shader_model_6_6 = shader_model_6_6_supported(device);
    let mesh_shader_tier = mesh_shader_tier_supported(device);
    let allow_without_mesh = leila_core::switch::on("LEILA_ALLOW_NO_MESH");
    match required_shader_caps_with_stand_in(
        barycentrics,
        shader_model_6_6,
        mesh_shader_tier,
        allow_without_mesh,
        stand_in,
    ) {
        RequiredShaderCaps::Supported => {}
        RequiredShaderCaps::AllowedWithoutMesh => {
            tracing::warn!(
                "host device: no mesh shader tier (D3D12_OPTIONS7.MeshShaderTier), run anyway (LEILA_ALLOW_NO_MESH): \
                 every translated mesh-shader pipeline is refused and its draws are dropped, so geometry drawn by \
                 them is missing"
            );
        }
        RequiredShaderCaps::Unknown {
            barycentrics_unknown,
            shader_model_unknown,
            mesh_shader_tier_unknown,
        } => {
            tracing::warn!(
                "host device: {} support could not be read; continuing without startup refusal",
                shader_cap_names(barycentrics_unknown, shader_model_unknown, mesh_shader_tier_unknown),
            );
        }
        RequiredShaderCaps::Refused {
            missing_barycentrics,
            missing_shader_model_6_6,
            missing_mesh_shaders,
        } => {
            write_fatal(&shader_caps_refusal(
                missing_barycentrics,
                missing_shader_model_6_6,
                missing_mesh_shaders,
                on_wine(),
            ));
            if cfg!(test) {
                panic!("host device missing required shader capabilities");
            }
            std::process::exit(EXIT_UNSUPPORTED_GPU);
        }
    }
}

#[cfg(test)]
#[test]
fn a_failed_wave_probe_falls_back_by_vendor() {
    assert_eq!(host_wave_lanes(Some(32), NVIDIA_VENDOR_ID), (32, true));
    assert_eq!(host_wave_lanes(Some(64), AMD_VENDOR_ID), (64, true));
    assert_eq!(host_wave_lanes(None, NVIDIA_VENDOR_ID), (32, false));
    assert_eq!(host_wave_lanes(Some(0), NVIDIA_VENDOR_ID), (32, false));
    assert_eq!(host_wave_lanes(None, AMD_VENDOR_ID), (64, false));
    assert_eq!(host_wave_lanes(None, 0x8086), (32, false));
    assert_eq!(host_wave_lanes(None, 0), (64, false));
}

#[cfg(test)]
#[test]
fn the_missing_native_16bit_warning_says_what_runs_instead() {
    let native = native_16bit_missing(false);
    for part in ["Native16BitShaderOpsSupported", "shader replacements", "run as translated"] {
        assert!(native.contains(part), "{part:?} in {native}");
    }
    assert!(!native.contains("vkd3d"), "{native}");
    assert!(native_16bit_missing(true).contains("vkd3d-proton"));
}

#[cfg(test)]
#[test]
fn required_shader_caps_covers_all_probe_combinations() {
    for allow in [false, true] {
        assert_eq!(
            required_shader_caps(Some(true), Some(true), Some(true), allow),
            RequiredShaderCaps::Supported
        );
        assert_eq!(
            required_shader_caps(Some(true), Some(true), Some(false), allow),
            if allow {
                RequiredShaderCaps::AllowedWithoutMesh
            } else {
                RequiredShaderCaps::Refused {
                    missing_barycentrics: false,
                    missing_shader_model_6_6: false,
                    missing_mesh_shaders: true,
                }
            }
        );
        assert_eq!(
            required_shader_caps(Some(false), Some(true), Some(true), allow),
            RequiredShaderCaps::Refused {
                missing_barycentrics: true,
                missing_shader_model_6_6: false,
                missing_mesh_shaders: false,
            }
        );
        assert_eq!(
            required_shader_caps(Some(true), Some(false), Some(true), allow),
            RequiredShaderCaps::Refused {
                missing_barycentrics: false,
                missing_shader_model_6_6: true,
                missing_mesh_shaders: false,
            }
        );
        assert_eq!(
            required_shader_caps(Some(false), Some(false), Some(false), allow),
            RequiredShaderCaps::Refused {
                missing_barycentrics: true,
                missing_shader_model_6_6: true,
                missing_mesh_shaders: true,
            }
        );
        assert_eq!(
            required_shader_caps(Some(false), None, Some(false), allow),
            RequiredShaderCaps::Refused {
                missing_barycentrics: true,
                missing_shader_model_6_6: false,
                missing_mesh_shaders: true,
            }
        );
        assert_eq!(
            required_shader_caps(None, Some(false), Some(false), allow),
            RequiredShaderCaps::Refused {
                missing_barycentrics: false,
                missing_shader_model_6_6: true,
                missing_mesh_shaders: true,
            }
        );
    }
    assert_eq!(
        required_shader_caps(None, Some(true), Some(true), false),
        RequiredShaderCaps::Unknown {
            barycentrics_unknown: true,
            shader_model_unknown: false,
            mesh_shader_tier_unknown: false,
        }
    );
    assert_eq!(
        required_shader_caps(Some(true), None, Some(true), false),
        RequiredShaderCaps::Unknown {
            barycentrics_unknown: false,
            shader_model_unknown: true,
            mesh_shader_tier_unknown: false,
        }
    );
    assert_eq!(
        required_shader_caps(Some(true), Some(true), None, false),
        RequiredShaderCaps::Unknown {
            barycentrics_unknown: false,
            shader_model_unknown: false,
            mesh_shader_tier_unknown: true,
        }
    );
    assert_eq!(
        required_shader_caps(None, None, None, false),
        RequiredShaderCaps::Unknown {
            barycentrics_unknown: true,
            shader_model_unknown: true,
            mesh_shader_tier_unknown: true,
        }
    );
    assert_eq!(
        required_shader_caps(None, None, Some(false), true),
        RequiredShaderCaps::AllowedWithoutMesh
    );
}

#[cfg(test)]
#[test]
fn barycentric_stand_ins_let_a_card_without_sv_barycentrics_run() {
    assert_eq!(
        required_shader_caps_with_stand_in(Some(false), Some(true), Some(true), false, true),
        RequiredShaderCaps::Supported
    );
    assert_eq!(
        required_shader_caps_with_stand_in(Some(false), Some(true), None, false, true),
        RequiredShaderCaps::Unknown {
            barycentrics_unknown: false,
            shader_model_unknown: false,
            mesh_shader_tier_unknown: true,
        }
    );
    assert_eq!(
        required_shader_caps_with_stand_in(Some(false), Some(true), Some(false), false, true),
        RequiredShaderCaps::Refused {
            missing_barycentrics: false,
            missing_shader_model_6_6: false,
            missing_mesh_shaders: true,
        }
    );
    for part in ["SV_Barycentrics", "Intel Arc A-series", "stand-ins", "LEILA_HOST_BARYCENTRICS=1"] {
        assert!(BARYCENTRICS_STAND_IN.contains(part), "{part:?} in {BARYCENTRICS_STAND_IN}");
    }
}

#[cfg(test)]
#[test]
fn shader_caps_refusal_names_missing_caps_and_cards() {
    for wine in [false, true] {
        let bary_only = shader_caps_refusal(true, false, false, wine);
        assert!(bary_only.contains("SV_Barycentrics"), "{bary_only}");
        assert!(!bary_only.contains("mesh shaders"), "{bary_only}");
        assert!(!bary_only.contains("shader model 6.6"), "{bary_only}");

        let sm_only = shader_caps_refusal(false, true, false, wine);
        assert!(sm_only.contains("shader model 6.6"), "{sm_only}");
        assert!(!sm_only.contains("SV_Barycentrics"), "{sm_only}");
        assert!(!sm_only.contains("mesh shaders"), "{sm_only}");

        let mesh_only = shader_caps_refusal(false, false, true, wine);
        assert!(mesh_only.contains("mesh shaders"), "{mesh_only}");
        assert!(!mesh_only.contains("SV_Barycentrics"), "{mesh_only}");
        assert!(!mesh_only.contains("shader model 6.6"), "{mesh_only}");
        assert!(mesh_only.contains("LEILA_ALLOW_NO_MESH=1"), "{mesh_only}");

        let all = shader_caps_refusal(true, true, true, wine);
        assert!(all.contains("SV_Barycentrics"), "{all}");
        assert!(all.contains("shader model 6.6"), "{all}");
        assert!(all.contains("mesh shaders"), "{all}");
        assert!(!all.contains("LEILA_ALLOW_NO_MESH"), "{all}");

        for msg in [&bary_only, &sm_only, &mesh_only, &all] {
            for part in [
                "E_INVALIDARG",
                "This is a missing GPU capability, not a lost device.",
                "not a lost device",
                SUPPORTED_GPUS,
                "GTX 10-series",
                "RX 5000",
                "RDNA 1",
                "Vega",
                "integrated GPUs",
            ] {
                assert!(msg.contains(part), "{part:?} in {msg}");
            }
            assert!(!msg.contains("LEILA_ALLOW_NO_RT"), "{msg}");
            assert!(!msg.contains("nodxr"), "{msg}");
            assert!(!msg.to_ascii_lowercase().contains("dxr"), "{msg}");
            if wine {
                assert!(msg.contains("vkd3d"), "{msg}");
                assert!(msg.contains("Vulkan"), "{msg}");
            } else {
                assert!(!msg.contains("vkd3d"), "{msg}");
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ConsoleFeatureCaps {
    typed_uav_load_additional_formats: bool,
    rasterizer_ordered_views: bool,
    output_merger_logic_op: bool,
    conservative_rasterization_tier: i32,
    tiled_resources_tier: i32,
    resource_binding_tier: i32,
    wave_ops: bool,
}

impl ConsoleFeatureCaps {
    #[cfg(test)]
    const FULL: Self = Self {
        typed_uav_load_additional_formats: true,
        rasterizer_ordered_views: true,
        output_merger_logic_op: true,
        conservative_rasterization_tier: 3,
        tiled_resources_tier: 3,
        resource_binding_tier: 3,
        wave_ops: true,
    };
}

fn missing_console_features(host: ConsoleFeatureCaps) -> Vec<&'static str> {
    let mut missing = Vec::new();
    if !host.typed_uav_load_additional_formats {
        missing.push("typed UAV loads of additional formats");
    }
    if !host.rasterizer_ordered_views {
        missing.push("rasterizer-ordered views");
    }
    if !host.output_merger_logic_op {
        missing.push("output-merger logic operations");
    }
    if host.conservative_rasterization_tier < 3 {
        missing.push("conservative rasterization tier 3");
    }
    if host.tiled_resources_tier < 3 {
        missing.push("tiled resources tier 3");
    }
    if host.resource_binding_tier < 3 {
        missing.push("resource binding tier 3");
    }
    if !host.wave_ops {
        missing.push("wave operations");
    }
    missing
}

fn warn_missing_console_features(device: &ID3D12Device, wave_ops: Option<bool>) {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    let asked = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    };
    if asked.is_err() {
        return;
    }
    let caps = ConsoleFeatureCaps {
        typed_uav_load_additional_formats: options.TypedUAVLoadAdditionalFormats.as_bool(),
        rasterizer_ordered_views: options.ROVsSupported.as_bool(),
        output_merger_logic_op: options.OutputMergerLogicOp.as_bool(),
        conservative_rasterization_tier: options.ConservativeRasterizationTier.0,
        tiled_resources_tier: options.TiledResourcesTier.0,
        resource_binding_tier: options.ResourceBindingTier.0,
        wave_ops: wave_ops.unwrap_or(true),
    };
    let missing = missing_console_features(caps);
    if !missing.is_empty() {
        tracing::warn!(
            missing = ?missing,
            "host device: features the console device reports are not supported by this GPU; pipelines or views \
             that need them will be refused by the driver"
        );
    }
}

#[cfg(test)]
#[test]
fn host_console_feature_gaps_are_named() {
    assert!(missing_console_features(ConsoleFeatureCaps::FULL).is_empty());
    let cases: [(&str, ConsoleFeatureCaps); 7] = [
        ("typed UAV loads of additional formats", ConsoleFeatureCaps { typed_uav_load_additional_formats: false, ..ConsoleFeatureCaps::FULL }),
        ("rasterizer-ordered views", ConsoleFeatureCaps { rasterizer_ordered_views: false, ..ConsoleFeatureCaps::FULL }),
        ("output-merger logic operations", ConsoleFeatureCaps { output_merger_logic_op: false, ..ConsoleFeatureCaps::FULL }),
        ("conservative rasterization tier 3", ConsoleFeatureCaps { conservative_rasterization_tier: 2, ..ConsoleFeatureCaps::FULL }),
        ("tiled resources tier 3", ConsoleFeatureCaps { tiled_resources_tier: 2, ..ConsoleFeatureCaps::FULL }),
        ("resource binding tier 3", ConsoleFeatureCaps { resource_binding_tier: 2, ..ConsoleFeatureCaps::FULL }),
        ("wave operations", ConsoleFeatureCaps { wave_ops: false, ..ConsoleFeatureCaps::FULL }),
    ];
    for (name, caps) in cases {
        let missing = missing_console_features(caps);
        assert_eq!(missing, vec![name], "{name}");
    }
    let all = ConsoleFeatureCaps {
        typed_uav_load_additional_formats: false,
        rasterizer_ordered_views: false,
        output_merger_logic_op: false,
        conservative_rasterization_tier: 0,
        tiled_resources_tier: 0,
        resource_binding_tier: 0,
        wave_ops: false,
    };
    assert_eq!(missing_console_features(all).len(), 7);
}

#[derive(Debug, PartialEq, Eq)]
enum RayQueries {
    Supported,
    Partial,
    Unknown,
    AllowedWithout,
    Refused,
}

fn ray_queries(tier: Option<i32>, allow_without: bool) -> RayQueries {
    match tier {
        None => RayQueries::Unknown,
        Some(t) if t >= D3D12_RAYTRACING_TIER_1_1.0 => RayQueries::Supported,
        Some(t) if t >= D3D12_RAYTRACING_TIER_1_0.0 => RayQueries::Partial,
        Some(_) if allow_without => RayQueries::AllowedWithout,
        Some(_) => RayQueries::Refused,
    }
}

fn host_ray_queries(tier: Option<i32>) -> bool {
    tier.is_some_and(|t| t >= D3D12_RAYTRACING_TIER_1_1.0)
}

pub(crate) fn raytracing_tier(device: &ID3D12Device) -> Option<i32> {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut options).cast(), size_of_val(&options) as u32)
    };
    asked.is_ok().then_some(options.RaytracingTier.0)
}

pub(crate) fn tier_text(tier: i32) -> String {
    format!("{}.{}", tier / 10, tier % 10)
}

const SUPPORTED_GPUS: &str = "https://github.com/tshadofr/Leila";

const WINE_TIER: &str = " Under Wine/Proton the tier comes from vkd3d-proton: check that VKD3D_CONFIG has no \
                         `nodxr` and that the driver is current.";

fn ray_queries_refusal(tier: i32, wine: bool) -> String {
    format!(
        "host device: unsupported GPU: it reports no DirectX ray tracing (DXR tier {}), and leila needs DXR \
         (tier 1.1 for full lighting); without it the title stalls or crashes once it reaches its first 3D scene. \
         This is a missing GPU capability, not a lost device. GPUs below DXR 1.1 (GTX 10- and 16-series, \
         RX 5000 / RDNA 1, many integrated GPUs) are not supported: {SUPPORTED_GPUS}. LEILA_ALLOW_NO_RT=1 or \
         LEILA_RT=0 starts the title anyway, with host ray tracing off and every ray missing.{}",
        tier_text(tier),
        if wine { WINE_TIER } else { "" }
    )
}

fn ray_queries_partial(wine: bool) -> String {
    format!(
        "host device: DXR tier 1.0: the title runs, but host ray tracing needs tier 1.1 and stays off, so \
         indirectly lit places are dark. Translated ray-tracing programs keep their walks and every ray misses: \
         the ray-query programs are translated as misses (no hits) so their pipelines run instead of being refused \
         or dropped (LEILA_RT_NO_HIT=0 restores the earlier behaviour). \
         GPUs below DXR 1.1 are not supported: {SUPPORTED_GPUS}.{}",
        if wine { WINE_TIER } else { "" }
    )
}

fn require_ray_queries(device: &ID3D12Device) {
    let tier = raytracing_tier(device);
    leila_shader::emit::set_host_ray_queries(tier.is_some_and(|t| t >= D3D12_RAYTRACING_TIER_1_1.0));
    let wine = on_wine();
    let software = leila_core::switch::on("LEILA_SOFTWARE_RT");
    leila_shader::emit::sites::set_host_ray_queries(!software);
    if software {
        tracing::info!(
            tier = %tier_text(tier.unwrap_or(0)),
            "ray tracing in software (LEILA_SOFTWARE_RT): the title's own structure walks are kept in its shaders \
             instead of host ray queries; slow, but its ray-traced effects run"
        );
        return;
    }
    match ray_queries(tier, crate::rt::allow_no_ray_tracing()) {
        RayQueries::Supported => {}
        RayQueries::Partial => tracing::warn!("{}", ray_queries_partial(wine)),
        RayQueries::Unknown => {
            tracing::warn!("host device: the ray-tracing tier could not be read; host ray tracing stays off")
        }
        RayQueries::AllowedWithout => tracing::warn!(
            tier = %tier_text(tier.unwrap_or(0)),
            "host device: no DXR, run anyway (LEILA_ALLOW_NO_RT or LEILA_RT=0): host ray tracing is off; translated \
             programs keep their walks and every ray misses, and ray-query programs are translated as misses (no \
             hits, LEILA_RT_NO_HIT); expect darkness where ray-traced lighting was, with no ray-traced shadows or \
             reflections, and check for stalls in 3D scenes"
        ),
        RayQueries::Refused => {
            write_fatal(&ray_queries_refusal(tier.unwrap_or(0), wine));
            if cfg!(test) {
                panic!("host device below DXR tier 1.0");
            }
            std::process::exit(EXIT_UNSUPPORTED_GPU);
        }
    }
}

const EXIT_UNSUPPORTED_GPU: i32 = 78;

#[cfg(test)]
#[test]
fn only_a_device_without_ray_tracing_is_refused() {
    let none = Some(D3D12_RAYTRACING_TIER_NOT_SUPPORTED.0);
    assert_eq!(ray_queries(none, false), RayQueries::Refused);
    assert_eq!(ray_queries(none, true), RayQueries::AllowedWithout);
    for allow in [false, true] {
        assert_eq!(ray_queries(Some(D3D12_RAYTRACING_TIER_1_0.0), allow), RayQueries::Partial);
        assert_eq!(ray_queries(Some(D3D12_RAYTRACING_TIER_1_1.0), allow), RayQueries::Supported);
        assert_eq!(ray_queries(Some(D3D12_RAYTRACING_TIER_1_1.0 + 1), allow), RayQueries::Supported);
        assert_eq!(ray_queries(None, allow), RayQueries::Unknown);
        assert!(!host_ray_queries(none));
        assert!(!host_ray_queries(Some(D3D12_RAYTRACING_TIER_1_0.0)));
        assert!(host_ray_queries(Some(D3D12_RAYTRACING_TIER_1_1.0)));
        assert!(host_ray_queries(Some(D3D12_RAYTRACING_TIER_1_1.0 + 1)));
        assert!(!host_ray_queries(None));
    }
}

#[cfg(test)]
#[test]
fn the_unsupported_device_text_names_the_capability_and_cards() {
    for wine in [false, true] {
        let text = unsupported_device_text("no feature level 12.0", wine);
        for part in [
            "host device: unsupported GPU",
            "no feature level 12.0",
            "feature level 12.0",
            "EnhancedBarriersSupported",
            "ID3D12Device10",
            "ID3D12GraphicsCommandList7",
            "not a lost device",
            SUPPORTED_GPUS,
        ] {
            assert!(text.contains(part), "{part:?} in {text}");
        }
        if wine {
            assert!(text.contains("vkd3d"), "{text}");
            assert!(text.contains("Vulkan"), "{text}");
        } else {
            assert!(!text.contains("vkd3d"), "{text}");
        }
    }
}

#[cfg(test)]
#[test]
fn the_refusal_names_the_tier_the_cards_and_the_way_round() {
    let native = ray_queries_refusal(D3D12_RAYTRACING_TIER_NOT_SUPPORTED.0, false);
    for part in ["DXR tier 0.0", "tier 1.1", "RX 5000", "LEILA_ALLOW_NO_RT=1", "not a lost device", SUPPORTED_GPUS] {
        assert!(native.contains(part), "{part:?} in {native}");
    }
    assert!(!native.contains("vkd3d"), "{native}");
    assert!(ray_queries_refusal(0, true).contains("nodxr"));
    assert!(ray_queries_partial(true).contains("nodxr") && !ray_queries_partial(false).contains("nodxr"));
    let partial = ray_queries_partial(false);
    assert!(
        partial.contains("keep their walks") && partial.contains("every ray misses"),
        "the tier 1.0 warning names the no-hit walk path: {partial}"
    );
}

#[cfg(test)]
#[test]
fn tiers_are_written_as_their_version() {
    assert_eq!(tier_text(D3D12_RAYTRACING_TIER_1_1.0), "1.1");
    assert_eq!(tier_text(D3D12_RAYTRACING_TIER_1_0.0), "1.0");
    assert_eq!(tier_text(0), "0.0");
}

#[cfg(test)]
#[test]
fn the_no_device_refusal_names_the_cause_and_checks() {
    for wine in [false, true] {
        let text = no_device_refusal("no adapter", wine);
        for part in ["no usable D3D12 device", "enhanced barriers", "12_0", "D3D12Core.dll", "high-performance GPU", SUPPORTED_GPUS] {
            assert!(text.contains(part), "{part:?} in {text}");
        }
        if wine {
            assert!(text.contains("vkd3d-proton") && text.contains("Vulkan"), "{text}");
        } else {
            assert!(!text.contains("vkd3d"), "{text}");
        }
    }
}

#[cfg(test)]
mod fatal_refusal_tests {
    use super::{FatalSink, fatal_sink};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata};

    struct Everything;

    impl tracing::Subscriber for Everything {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn event(&self, _: &Event<'_>) {}
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }

    #[test]
    fn a_stop_line_goes_to_stderr_when_the_log_filters_it_out() {
        tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
            assert_eq!(fatal_sink(), FatalSink::Stderr);
        });
        tracing::subscriber::with_default(Everything, || {
            assert_eq!(fatal_sink(), FatalSink::Log);
        });
    }
}

fn fallback_max_wave(vendor_id: u32) -> u32 {
    match vendor_id {
        0x10de | 0x8086 => 32,
        _ => 64,
    }
}

#[cfg(test)]
#[test]
fn a_missing_wave_probe_falls_back_to_the_vendors_waves() {
    assert_eq!(fallback_max_wave(0x10de), 32);
    assert_eq!(fallback_max_wave(0x8086), 32);
    assert_eq!(fallback_max_wave(0x1002), 64);
    assert_eq!(fallback_max_wave(0), 64);
}

#[cfg(test)]
#[test]
fn barrier_refusal_names_the_missing_piece_the_driver_and_the_bundled_runtime() {
    for missing in [BARRIER_NO_ENHANCED, BARRIER_NO_DEVICE10, BARRIER_NO_LIST7] {
        let native = barriers_refusal(missing, false);
        for part in [
            "has no D3D12 enhanced barriers",
            "not a lost device",
            "Windows 10",
            "D3D12Core.dll",
            "LEILA_AGILITY",
            SUPPORTED_GPUS,
        ] {
            assert!(native.contains(part), "{part:?} in {native}");
        }
        assert!(!native.contains("vkd3d"), "{native}");
        let wine = barriers_refusal(missing, true);
        assert!(wine.contains("vkd3d") && wine.contains("Vulkan"), "{wine}");
    }
    assert!(barriers_refusal(BARRIER_NO_ENHANCED, false).contains("EnhancedBarriersSupported"));
    assert!(barriers_refusal(BARRIER_NO_DEVICE10, false).contains("ID3D12Device10"));
    assert!(barriers_refusal(BARRIER_NO_LIST7, false).contains("ID3D12GraphicsCommandList7"));
}

pub(crate) fn windows_pipeline_identity(adapter: &IDXGIAdapter3, pix: bool) -> Option<WindowsIdentity> {
    let desc = unsafe { adapter.GetDesc1() }.ok()?;
    let mut name = DISPLAYCONFIG_ADAPTER_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
            size: size_of::<DISPLAYCONFIG_ADAPTER_NAME>() as u32,
            adapterId: desc.AdapterLuid,
            id: 0,
        },
        ..Default::default()
    };
    let status = unsafe { DisplayConfigGetDeviceInfo((&raw mut name).cast()) };
    let display_path = (status == 0).then_some(name.adapterDevicePath.as_slice());
    let (identity_name, used_description) = adapter_identity_name(&desc, display_path);
    if used_description {
        tracing::debug!(
            status,
            "host adapter: using DXGI description for native pipeline identity"
        );
    }
    let driver = unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) }
        .inspect_err(|error| tracing::debug!(%error, "host adapter: no driver package version"))
        .ok()? as u64;
    adapter_identity(&desc, &identity_name, driver, pix)
}

fn adapter_identity_name(
    desc: &DXGI_ADAPTER_DESC1,
    display_path: Option<&[u16]>,
) -> (Vec<u16>, bool) {
    if let Some(path) = display_path
        && let Some(end) = path.iter().position(|&unit| unit == 0).filter(|&end| end != 0)
    {
        return (path[..=end].to_vec(), false);
    }
    let mut name: Vec<u16> = "desc:".encode_utf16().collect();
    name.extend(
        desc.Description
            .iter()
            .copied()
            .take_while(|&unit| unit != 0),
    );
    name.push(0);
    (name, true)
}

fn adapter_identity(desc: &DXGI_ADAPTER_DESC1, name: &[u16], driver: u64, pix: bool) -> Option<WindowsIdentity> {
    if desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 | DXGI_ADAPTER_FLAG_REMOTE.0) as u32 != 0
        || desc.VendorId == 0
        || desc.DeviceId == 0
        || driver == 0
    {
        return None;
    }
    let end = name.iter().position(|&unit| unit == 0).filter(|&end| end != 0)?;
    let mut hash = blake3::Hasher::new();
    for id in [desc.VendorId, desc.DeviceId, desc.SubSysId, desc.Revision] {
        hash.update(&id.to_le_bytes());
    }
    for &unit in &name[..end] {
        let unit = u8::try_from(unit).map_or(unit, |ascii| u16::from(ascii.to_ascii_lowercase()));
        hash.update(&unit.to_le_bytes());
    }
    Some(WindowsIdentity { adapter: *hash.finalize().as_bytes(), driver, pix })
}

#[cfg(test)]
#[test]
fn windows_pipeline_identity_uses_device_instance_across_luid_changes() {
    let mut desc = DXGI_ADAPTER_DESC1 { VendorId: 1, DeviceId: 2, ..Default::default() };
    let a = adapter_identity(&desc, &[65, 0], 1, false).unwrap();
    desc.AdapterLuid.LowPart = 3;
    desc.AdapterLuid.HighPart = 4;
    let restarted = adapter_identity(&desc, &[65, 0], 1, false).unwrap();
    let recased = adapter_identity(&desc, &[97, 0], 1, false).unwrap();
    let other_adapter = adapter_identity(&desc, &[66, 0], 1, false).unwrap();
    assert_eq!(a.adapter, restarted.adapter);
    assert_eq!(a.adapter, recased.adapter);
    assert_ne!(a.adapter, other_adapter.adapter);
    assert!(adapter_identity(&desc, &[0], 1, false).is_none());
    assert!(adapter_identity(&desc, &[65], 1, false).is_none());
    assert!(adapter_identity(&desc, &[65, 0], 0, false).is_none());
}

#[cfg(test)]
#[test]
fn headless_adapters_are_named_by_their_description() {
    let mut desc = DXGI_ADAPTER_DESC1 {
        VendorId: 0x10de,
        DeviceId: 0x1f0b,
        ..Default::default()
    };
    desc.Description[..4].copy_from_slice(&[78, 86, 73, 0]);

    let (fallback, used_description) = adapter_identity_name(&desc, None);
    let expected: Vec<u16> = "desc:NVI".encode_utf16().chain([0]).collect();
    assert!(used_description);
    assert_eq!(fallback, expected);
    let (empty_path, used_description) = adapter_identity_name(&desc, Some(&[0, 0]));
    assert!(used_description);
    assert_eq!(empty_path, fallback);
    let (unterminated_path, used_description) = adapter_identity_name(&desc, Some(&[65]));
    assert!(used_description);
    assert_eq!(unterminated_path, fallback);
    let path = [65, 0];
    let (display_name, used_description) = adapter_identity_name(&desc, Some(&path));
    assert!(!used_description);
    assert_eq!(display_name, path);

    let identity = adapter_identity(&desc, &fallback, 1, false).unwrap();
    desc.AdapterLuid.LowPart = 3;
    desc.AdapterLuid.HighPart = 4;
    let (restarted_name, _) = adapter_identity_name(&desc, None);
    let restarted = adapter_identity(&desc, &restarted_name, 1, false).unwrap();
    assert_eq!(identity.adapter, restarted.adapter);

    desc.Description[0] = 110;
    let (recased_name, _) = adapter_identity_name(&desc, None);
    let recased = adapter_identity(&desc, &recased_name, 1, false).unwrap();
    assert_eq!(identity.adapter, recased.adapter);

    let other = DXGI_ADAPTER_DESC1 { VendorId: 0x10de, DeviceId: 0x1f02, ..desc };
    let (other_name, _) = adapter_identity_name(&other, None);
    let other_identity = adapter_identity(&other, &other_name, 1, false).unwrap();
    assert_ne!(identity.adapter, other_identity.adapter);
}

fn create() -> Result<Host, HostDeviceError> {
    crate::pipeline::prepare_host();
    crate::pix::load();
    #[cfg(feature = "aftermath")]
    crate::aftermath::enable();
    unsafe {
        let debug = d3d12_debug_on();
        if debug {
            let mut layer: Option<ID3D12Debug> = None;
            match D3D12GetDebugInterface(&mut layer) {
                Ok(()) => match &layer {
                    Some(l) => {
                        l.EnableDebugLayer();
                        tracing::info!("D3D12 debug layer: on (LEILA_D3D12_DEBUG)");
                    }
                    None => tracing::warn!(
                        "D3D12 debug layer: not available, no interface (LEILA_D3D12_DEBUG)"
                    ),
                },
                Err(e) => tracing::warn!(error = %e, "D3D12 debug layer: not available (LEILA_D3D12_DEBUG)"),
            }
            if d3d12_gbv_on()
                && let Some(l) = &layer
            {
                if let Ok(d1) = l.cast::<ID3D12Debug1>() {
                    d1.SetEnableGPUBasedValidation(true);
                    tracing::info!("D3D12 debug layer: GPU-based validation on (LEILA_D3D12_GBV)");
                } else {
                    tracing::warn!(
                        "D3D12 debug layer: GPU-based validation not available (LEILA_D3D12_GBV)"
                    );
                }
                if let Ok(d2) = l.cast::<ID3D12Debug2>() {
                    d2.SetGPUBasedValidationFlags(
                        D3D12_GPU_BASED_VALIDATION_FLAGS_DISABLE_STATE_TRACKING,
                    );
                }
            }
        }
        if dred_on() {
            let mut dred: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            if D3D12GetDebugInterface(&mut dred).is_ok()
                && let Some(dred) = dred
            {
                dred.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                dred.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                tracing::info!("device-removed data on (LEILA_D3D12_DRED): breadcrumbs and page faults");
            } else {
                tracing::warn!("device-removed data asked (LEILA_D3D12_DRED) but this D3D12 gave no settings for it");
            }
        }
        if crate::slfg::backend_streamline() {
            crate::slfg::init();
        }
        tracing::info!(build = build_name(), "Leila (github.com/tshadofr/Leila): build {}", build_name());
        let native = !on_wine();
        let pix = native
            && (crate::pix::capturing() || GetModuleHandleW(w!("WinPixGpuCapturer.dll")).is_ok());
        if pix || (native && GetModuleHandleW(w!("WinPixTimingCapturer.dll")).is_ok()) {
            crate::pix::mark_attached();
        }
        let (device, dynamic_depth_bias) = create_host_device()?;
        tracing::info!(
            supported = dynamic_depth_bias,
            "host device: dynamic depth bias (D3D12_OPTIONS16, ID3D12GraphicsCommandList9; LEILA_DYNAMIC_DEPTH_BIAS)"
        );
        let adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter3>(device.GetAdapterLuid()))
            .ok();
        let vendor_id = adapter
            .as_ref()
            .and_then(|a| a.GetDesc1().ok())
            .map_or(0, |d| d.VendorId);
        crate::pipeline::samplers::prime(&device);
        crate::tdr::log();
        #[cfg(feature = "aftermath")]
        crate::aftermath::initialize(&device);
        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        let o1_ok = device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
            .is_ok();
        let (lanes, known) = host_wave_lanes(o1_ok.then_some(o1.WaveLaneCountMax), vendor_id);
        let max = if o1_ok {
            std::env::var("LEILA_HOST_MAX_WAVE")
                .ok()
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|&n| n >= o1.WaveLaneCountMin && n <= o1.WaveLaneCountMax && n.is_power_of_two())
                .unwrap_or(lanes)
        } else {
            lanes
        };
        if known {
            tracing::info!(min = o1.WaveLaneCountMin, max, "host device: wave lanes");
        } else {
            tracing::warn!(
                max,
                vendor = format_args!("{vendor_id:#06x}"),
                "host device: wave lanes could not be read; using {max}-lane lowering"
            );
        }
        let wave_info = o1_ok.then(|| (o1.WaveLaneCountMin, o1.WaveLaneCountMax, o1.WaveOps.as_bool()));
        if o1_ok {
            leila_shader::emit::set_host_min_wave(o1.WaveLaneCountMin);
            tracing::info!(lanes = max, "host device: shaders translated for waves of this many lanes");
        }
        leila_shader::emit::set_host_max_wave(max);
        let inline_rt = crate::rt::inline_rt(&device);
        leila_shader::emit::set_host_inline_rt(inline_rt);
        let tier_label = raytracing_tier(&device).map(tier_text).unwrap_or_else(|| "unknown".to_owned());
        if inline_rt {
            tracing::info!(tier = %tier_label, "host device: inline ray queries on (DXR tier 1.1 or above)");
        } else if !crate::rt::inline_rt_switched_off() {
            tracing::warn!(
                tier = %tier_label,
                "host device: no inline ray queries (DXR tier below 1.1): translated ray-tracing programs keep their \
                 walks and every ray misses (no ray-traced shadow, GI or reflection hit); indirectly lit places will be dark"
            );
        }
        warn_missing_console_features(&device, o1_ok.then(|| o1.WaveOps.as_bool()));
        let messages = debug
            .then(|| device.cast::<ID3D12InfoQueue>().ok())
            .flatten();
        let queue: ID3D12CommandQueue = match crate::slfg::device_made(&device) {
            Some(queue) => queue,
            None => step(
                "creating the direct queue",
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                }),
            )?,
        };
        let compute: ID3D12CommandQueue = step(
            "creating the compute queue",
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: crate::queues::compute_type(),
                ..Default::default()
            }),
        )?;
        let compute_twin = if crate::queues::async_compute() {
            Some(ComputeTwin {
                queue: step(
                    "creating the asynchronous compute queue",
                    device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                        ..Default::default()
                    }),
                )?,
                fence: step("creating the asynchronous compute fence", device.CreateFence(0, D3D12_FENCE_FLAG_NONE))?,
                at: Mutex::new((false, 0)),
                private_fence: step(
                    "creating the asynchronous compute private fence",
                    device.CreateFence(0, D3D12_FENCE_FLAG_NONE),
                )?,
                private: Mutex::default(),
            })
        } else {
            None
        };
        let fence: ID3D12Fence = step("creating the direct fence", device.CreateFence(0, D3D12_FENCE_FLAG_NONE))?;
        let compute_fence: ID3D12Fence =
            step("creating the compute fence", device.CreateFence(0, D3D12_FENCE_FLAG_NONE))?;
        let copy_queue: ID3D12CommandQueue = step(
            "creating the copy queue",
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            }),
        )?;
        let copy_fence: ID3D12Fence = step("creating the copy fence", device.CreateFence(0, D3D12_FENCE_FLAG_NONE))?;
        let tiles_fence: ID3D12Fence =
            step("creating the geometry tiles fence", device.CreateFence(0, D3D12_FENCE_FLAG_NONE))?;
        let event = step("creating the fence event", CreateEventW(None, false, false, None))?;
        let rtv_size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
        let dsv_size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV);
        let adapter_desc = adapter.as_ref().and_then(|a| a.GetDesc1().ok());
        let nvidia = vendor_id == NVIDIA_VENDOR_ID;
        leila_shader::emit::set_host_nvidia(nvidia);
        if let Some((min, max, wave_ops)) = wave_info {
            let enabled = leila_shader::emit::enable_auto_lane_pairs(
                on_wine(),
                wave_ops,
                min,
                max,
                |hash, threads, stock_barriers, paired_barriers| {
                    tracing::info!(
                        hash = format_args!("{hash:016x}"),
                        threads = format_args!("{}x{}x{}", threads[0], threads[1], threads[2]),
                        stock_barriers,
                        paired_barriers,
                        "auto lane pairs: upgraded Wave64 compute shader to Wave32"
                    );
                },
            );
            if enabled {
                tracing::info!(
                    enabled,
                    "auto lane pairs: Wave32 pairing for barrier-emulated Wave64 compute shaders (LEILA_AUTO_LANE_PAIRS)"
                );
            }
        }
        if nvidia && leila_shader::emit::host_float_bits() != 0 {
            tracing::info!(
                bits = leila_shader::emit::host_float_bits(),
                "NVIDIA float forms enabled (LEILA_HOST_FLOAT: FMax/FMin, med3 clamp, legacy_mul, f16 toward-zero)"
            );
        }
        if native {
            set_windows_identity(adapter.as_ref().and_then(|adapter| windows_pipeline_identity(adapter, pix)));
        }
        let (uma, cache_coherent_uma, uma_source) = memory_architecture(&device);
        tracing::info!(
            uma = uma.unwrap_or(false),
            cache_coherent_uma,
            source = uma_source,
            "host device: memory architecture"
        );
        say_card(adapter.as_ref());
        let own_mb = adapter
            .as_ref()
            .and_then(|a| a.GetDesc1().ok())
            .map_or(0, |d| d.DedicatedVideoMemory as u64 >> 20);
        if let Some(warning) = series_x_small_card_warning(
            crate::console::current() == crate::console::Console::SeriesX,
            own_mb,
        ) {
            tracing::warn!("{warning}");
        }
        let small_card = crate::residency::is_small_card(own_mb);
        crate::residency::set_small_card(small_card);
        crate::residency::set_own_memory(own_mb << 20);
        tracing::info!(own_mb, small_card, "host device: card's own memory (an 8 GB or smaller card: LEILA_RESIDENCY_SMALL_CARD_OFF's small-card defaults)");
        let device_id = adapter
            .as_ref()
            .and_then(|a| a.GetDesc1().ok())
            .map_or(0, |d| d.DeviceId);
        let vendor_this = vendor_id == INTEL_VENDOR_ID;
        let intel_windows = vendor_this && native;
        HOST_INTEL_VENDOR.store(vendor_this, Ordering::Relaxed);
        HOST_INTEL.store(intel_windows, Ordering::Relaxed);
        HOST_INTEL_XE_HPG.store(
            adapter_desc.as_ref().is_some_and(|d| is_xe_hpg_device(d.VendorId, d.DeviceId)),
            Ordering::Relaxed,
        );
        tracing::info!(
            vendor = format_args!("{vendor_id:#06x}"),
            intel = intel_windows,
            intel_vendor = vendor_this,
            xe_hpg = is_intel_xe_hpg(),
            wine = !native,
            "host device: adapter vendor"
        );
        crate::rt::note_vendor(vendor_id);
        crate::rt::note_device_id(vendor_id, device_id);
        leila_shader::emit::set_host_amd(vendor_id == AMD_VENDOR_ID);
        leila_shader::emit::set_host_wine(on_wine());
        leila_shader::emit::set_host_intel(intel_windows);
        let rdna2 = rdna2_workarounds(
            amd_generation(vendor_id, device_id),
            crate::byteviews::supported(&device),
        );
        leila_shader::emit::set_host_rdna2(rdna2);
        tracing::info!(
            vendor = format_args!("{vendor_id:#06x}"),
            device = format_args!("{device_id:#06x}"),
            rdna2,
            "host device: translator AMD generation"
        );
        let nonuniform = leila_shader::emit::heap_nonuniform_programs();
        if !nonuniform.is_empty() {
            tracing::info!(
                programs = ?nonuniform.iter().map(|h| format!("{h:016x}")).collect::<Vec<_>>(),
                "shader: heap indices marked non-uniform for these programs (LEILA_HEAP_NONUNIFORM)"
            );
        }
        if let Some(programs) = leila_shader::emit::no_live_quads_key() {
            tracing::info!(
                programs,
                "shader translation: killed pixels leave at the kill, not with their quad (LEILA_NO_LIVE_QUADS; 0 turns it off)"
            );
        }
        if let (Some(_), Some(programs)) =
            (leila_shader::emit::no_live_quads_key(), leila_shader::emit::kills_go_on_key())
        {
            tracing::info!(
                programs,
                "shader translation: of those, every pixel goes on past the kill, the killed ones until the export (LEILA_KILLS_GO_ON; 0 turns it off)"
            );
        }
        if let Some(programs) = leila_shader::emit::no_live_quads_elsewhere() {
            tracing::warn!(
                programs,
                "LEILA_NO_LIVE_QUADS: not applied: it is for AMD cards on native Windows, and this host is not one"
            );
        }
        if let Some(programs) = leila_shader::emit::kills_go_on_elsewhere() {
            tracing::warn!(
                programs,
                "LEILA_KILLS_GO_ON: not applied: it is for AMD cards on native Windows, and this host is not one"
            );
        }
        let unread = leila_shader::emit::no_live_quads_unread();
        if !unread.is_empty() {
            tracing::warn!(
                ?unread,
                "LEILA_NO_LIVE_QUADS: entries that are no 16-digit shader hash (nor all); the value is read as unset unless all is in it"
            );
        }
        let unread = leila_shader::emit::kills_go_on_unread();
        if !unread.is_empty() {
            tracing::warn!(
                ?unread,
                "LEILA_KILLS_GO_ON: entries that are no 16-digit shader hash (nor all); the value is read as unset unless all is in it"
            );
        }
        if intel_background_work_off(leila_core::switch::on("LEILA_INTEL_BG_WORK"), intel_windows) {
            match device.cast::<ID3D12Device6>() {
                Ok(device6) => {
                    let set = device6.SetBackgroundProcessingMode(
                        D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK,
                        D3D12_MEASUREMENTS_ACTION_KEEP_ALL,
                        None,
                        None,
                    );
                    tracing::info!(
                        ok = set.is_ok(),
                        error = ?set.err(),
                        "host device: background shader work disabled (LEILA_INTEL_BG_WORK)"
                    );
                }
                Err(e) => tracing::warn!(error = %e, "host device: no ID3D12Device6, cannot disable background shader work"),
            }
        }
        crate::pipeline::set_glass_safe(vendor_id, device_id);
        let copy_enhanced_barrier = copy_enhanced_barrier_for_vendor(
            vendor_id,
            std::env::var("LEILA_COPY_ENHANCED_BARRIER").ok().as_deref(),
        );
        tracing::info!(
            enabled = copy_enhanced_barrier,
            amd = (vendor_id == AMD_VENDOR_ID),
            "copy queue: single-list enhanced barrier batching"
        );
        let graphics_queue_locked = graphics_queue_lock_for_vendor(
            vendor_id,
            std::env::var("LEILA_GRAPHICS_QUEUE_LOCK").ok().as_deref(),
        );
        tracing::info!(enabled = graphics_queue_locked, "graphics queue lock (LEILA_GRAPHICS_QUEUE_LOCK)");
        tracing::info!("host device: D3D12 device made");
        Ok(Host {
            device,
            dynamic_depth_bias,
            queues: [queue, compute],
            compute_twin,
            fences: [fence, compute_fence],
            submitted: Mutex::new([0; 2]),
            graphics_queue_lock: Mutex::new(()),
            joined: joined::Joined::default(),
            graphics_queue_locked,
            signalled: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
            waited: Mutex::new([0; 2]),
            ordered: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
            sends_made: std::sync::atomic::AtomicBool::new(false),
            sends_at: std::sync::atomic::AtomicU64::new(0),
            copy_queue,
            copy_fence,
            copy_sent: std::sync::atomic::AtomicU64::new(0),
            copy_waited: Mutex::new([0; 2]),
            tiles_fence,
            tiles_sent: std::sync::atomic::AtomicU64::new(0),
            tiles_waited: std::sync::atomic::AtomicU64::new(0),
            event,
            rtv_size,
            dsv_size,
            messages,
            presenter: Mutex::new(None),
            pix_queue_events: [Mutex::default(), Mutex::default()],
            adapter,
            copy_enhanced_barrier,
            uma,
        })
    }
}

fn decode_uma(ok: bool, uma: bool) -> Option<bool> {
    ok.then_some(uma)
}

fn memory_architecture(device: &ID3D12Device) -> (Option<bool>, bool, &'static str) {
    let mut arch1 = D3D12_FEATURE_DATA_ARCHITECTURE1::default();
    let asked1 = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_ARCHITECTURE1,
            (&raw mut arch1).cast(),
            size_of_val(&arch1) as u32,
        )
    };
    if asked1.is_ok() {
        let uma = decode_uma(true, arch1.UMA.as_bool());
        return (uma, arch1.CacheCoherentUMA.as_bool(), "d3d12-arch1");
    }
    let mut arch = D3D12_FEATURE_DATA_ARCHITECTURE::default();
    let asked = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_ARCHITECTURE,
            (&raw mut arch).cast(),
            size_of_val(&arch) as u32,
        )
    };
    if asked.is_ok() {
        let uma = decode_uma(true, arch.UMA.as_bool());
        (uma, arch.CacheCoherentUMA.as_bool(), "d3d12-arch")
    } else {
        (decode_uma(false, false), false, "unknown")
    }
}

#[cfg(test)]
#[test]
fn uma_architecture_decoding_is_tri_state() {
    assert_eq!(decode_uma(true, true), Some(true));
    assert_eq!(decode_uma(true, false), Some(false));
    assert_eq!(decode_uma(false, true), None);
    assert_eq!(decode_uma(false, false), None);
}

pub(crate) fn is_uma_if_ready() -> bool {
    host_if_initialized().is_some_and(Host::is_uma)
}

fn card_line(name: &str, vendor: u32, device: u32, driver: Option<u64>, own_mb: u64, budget_mb: Option<u64>) -> String {
    let driver = match driver {
        Some(v) => {
            let part = |shift: u32| (v >> shift) & 0xffff;
            let mut text = format!("driver {}.{}.{}.{}", part(48), part(32), part(16), part(0));
            if vendor == 0x10de {
                let public = Host::nvidia_driver_version_from_umd(v);
                text.push_str(&format!(" (NVIDIA {}.{:02})", public / 100, public % 100));
            }
            text
        }
        None => "driver version not given by the system".to_owned(),
    };
    let budget = match budget_mb {
        Some(mb) => format!("the system's budget for this process {mb} MB"),
        None => "budget not given by the system".to_owned(),
    };
    format!(
        "gpu            {name} (vendor {vendor:#06x}, device {device:#06x}), {driver}, {own_mb} MB of its own memory, {budget}"
    )
}

fn series_x_small_card_warning(series_x: bool, dedicated_mb: u64) -> Option<String> {
    if !series_x || dedicated_mb == 0 || dedicated_mb > 12 * 1024 {
        return None;
    }
    Some(format!(
        "card memory: the Series X profile is selected on a {dedicated_mb} MB card: the setup guide recommends \
         --console series-s for cards of 12 GB and under (Series X pools and shadows are sized for 10 GiB); keep \
         Series X only with a lower LEILA_RESOLUTION or --card-budget"
    ))
}

fn say_card(adapter: Option<&IDXGIAdapter3>) {
    let line = adapter.and_then(|adapter| unsafe {
        let desc = adapter.GetDesc1().ok()?;
        let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]);
        let driver = adapter.CheckInterfaceSupport(&IDXGIDevice::IID).ok().map(|v| v as u64);
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let budget = adapter
            .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
            .is_ok()
            .then_some(own.Budget >> 20);
        Some(card_line(
            name.trim(),
            desc.VendorId,
            desc.DeviceId,
            driver,
            (desc.DedicatedVideoMemory >> 20) as u64,
            budget,
        ))
    });
    let line = line.unwrap_or_else(|| "gpu            the adapter of the host device is not named by the system".to_owned());
    leila_core::runinfo::set("gpu", line["gpu".len()..].trim_start());
    println!("{line}");
}

#[cfg(test)]
#[test]
fn the_card_line_names_the_card_its_driver_and_its_memory() {
    assert_eq!(
        card_line("NVIDIA GeForce RTX 5060 Laptop GPU", 0x10de, 0x2d19, Some(0x0020_0000_000f_23b8), 7899, Some(7131)),
        "gpu            NVIDIA GeForce RTX 5060 Laptop GPU (vendor 0x10de, device 0x2d19), driver 32.0.15.9144 (NVIDIA \
         591.44), 7899 MB of its own memory, the system's budget for this process 7131 MB"
    );
    assert_eq!(
        card_line("AMD Radeon RX 7800 XT", 0x1002, 0x747e, None, 16_368, None),
        "gpu            AMD Radeon RX 7800 XT (vendor 0x1002, device 0x747e), driver version not given by the system, \
         16368 MB of its own memory, budget not given by the system"
    );
}

#[cfg(test)]
#[test]
fn series_x_on_a_small_card_warns_and_fits_on_a_large_one() {
    let small = series_x_small_card_warning(true, 8192).expect("an 8 GB card with Series X warns");
    assert!(small.contains("series-s"), "{small}");
    assert!(small.contains("8192 MB"), "{small}");
    assert!(series_x_small_card_warning(true, 6144).is_some());
    assert!(series_x_small_card_warning(true, 12 * 1024).is_some());
    assert_eq!(series_x_small_card_warning(true, 16 * 1024), None);
    assert_eq!(series_x_small_card_warning(true, 0), None);
    assert_eq!(series_x_small_card_warning(false, 8192), None);
}

pub fn high_performance_adapter_vram_mb() -> Option<u64> {
    let factory = unsafe { CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0)) }.ok()?;
    for adapter in crate::cardpick::cards(&factory) {
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else { continue };
        if desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        return Some((desc.DedicatedVideoMemory >> 20) as u64);
    }
    None
}

const BARRIER_OK: u8 = 0;
const BARRIER_NO_ENHANCED: u8 = 1;
const BARRIER_NO_DEVICE10: u8 = 2;
const BARRIER_NO_LIST7: u8 = 3;
static BARRIER_CAPABILITY: AtomicU8 = AtomicU8::new(BARRIER_OK);

fn barrier_capability() -> u8 {
    BARRIER_CAPABILITY.load(Ordering::Relaxed)
}

fn barriers_refusal(missing: u8, wine: bool) -> String {
    let (what, fix) = match missing {
        BARRIER_NO_DEVICE10 => (
            "ID3D12Device10, whose creation calls take a texture's layout",
            "update the graphics driver, and on Windows 10 keep the bundled bin\\D3D12\\D3D12Core.dll beside \
             leila.exe (unset LEILA_AGILITY)",
        ),
        BARRIER_NO_LIST7 => (
            "ID3D12GraphicsCommandList7, whose lists carry the barriers",
            "update the graphics driver, and on Windows 10 keep the bundled bin\\D3D12\\D3D12Core.dll beside \
             leila.exe (unset LEILA_AGILITY)",
        ),
        _ => (
            "D3D12_OPTIONS12.EnhancedBarriersSupported",
            "update the graphics driver, and on Windows 10 keep the bundled bin\\D3D12\\D3D12Core.dll beside \
             leila.exe (unset LEILA_AGILITY)",
        ),
    };
    let wine = if wine {
        " Under Wine/Proton this capability comes from vkd3d-proton: check that vkd3d-proton and the Vulkan driver \
         are current."
    } else {
        ""
    };
    format!(
        "host device: unsupported GPU: the host device has no D3D12 enhanced barriers, which the layer requires \
         ({what}). This is a missing GPU/driver capability, not a lost device. GPUs on older Windows 10 drivers \
         that predate enhanced barriers are not supported: {fix}. {SUPPORTED_GPUS}{wine}"
    )
}

unsafe fn create_host_device() -> Result<(ID3D12Device, bool), HostDeviceError> {
    BARRIER_CAPABILITY.store(BARRIER_OK, Ordering::Relaxed);
    let mut last_err: Option<windows::core::Error> = None;
    let mut shader_capped: Option<(ID3D12Device, bool)> = None;
    if let Ok(factory) = unsafe { CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0)) } {
        for (idx, adapter) in (1u32..).zip(crate::cardpick::cards(&factory)) {
            let desc = unsafe { adapter.GetDesc1() }.ok();
            if let Some(ref d) = desc
                && (d.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0
            {
                continue;
            }
            let name = desc
                .as_ref()
                .map(|d| {
                    let end = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                    String::from_utf16_lossy(&d.Description[..end])
                })
                .unwrap_or_else(|| format!("adapter #{idx}"));
            let vendor = desc.as_ref().map_or(0, |d| d.VendorId);
            let vram_mb = desc.as_ref().map_or(0, |d| d.DedicatedVideoMemory >> 20);
            let mut candidate: Option<ID3D12Device> = None;
            let created = unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut candidate) }
                .and_then(|()| candidate.ok_or_else(windows::core::Error::empty));
            match created {
                Ok(dev) => match enhanced_barriers(&dev) {
                    Ok(dynamic_depth_bias) => {
                        let caps = crate::caps::DeviceCaps::probe(&dev);
                        if caps_report() {
                            log_caps(&caps);
                        }
                        let missing = caps.missing_shader_caps();
                        if !caps.has_required_caps() {
                            tracing::info!(
                                adapter = %name,
                                vendor = format_args!("{vendor:#06x}"),
                                vram_mb,
                                missing = ?missing,
                                "host device: skipping adapter without the required shader capabilities"
                            );
                            if shader_capped.is_none() {
                                shader_capped = Some((dev, dynamic_depth_bias));
                            }
                            continue;
                        }
                        if let Some(ref d) = desc {
                            crate::mfg::set_device_adapter(d.AdapterLuid);
                        } else {
                            crate::mfg::set_device_adapter(unsafe { dev.GetAdapterLuid() });
                        }
                        tracing::info!(
                            adapter = %name,
                            vendor = format_args!("{vendor:#06x}"),
                            vram_mb,
                            "host device: selected high-performance adapter"
                        );
                        return Ok((dev, dynamic_depth_bias));
                    }
                    Err(e) => {
                        let caps = crate::caps::DeviceCaps::probe(&dev);
                        if caps_report() {
                            log_caps(&caps);
                        }
                        let e = crate::caps::refine_device_error(e, &caps, on_wine());
                        tracing::info!(
                            adapter = %name,
                            vendor = format_args!("{vendor:#06x}"),
                            vram_mb,
                            error = %e,
                            "host device: skipping adapter without enhanced barriers"
                        );
                        last_err = Some(e);
                    }
                },
                Err(e) => {
                    tracing::info!(
                        adapter = %name,
                        vendor = format_args!("{vendor:#06x}"),
                        vram_mb,
                        error = %e,
                        "host device: skipping adapter (D3D12CreateDevice failed)"
                    );
                    last_err = Some(e);
                }
            }
        }
    }
    if let Some(dev) = shader_capped {
        return Ok(dev);
    }
    let mut device: Option<ID3D12Device> = None;
    if let Err(e) = unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) } {
        BARRIER_CAPABILITY.store(BARRIER_OK, Ordering::Relaxed);
        return Err(HostDeviceError::unsupported(last_err.clone().unwrap_or(e)));
    }
    let device = match device {
        Some(d) => d,
        None => {
            BARRIER_CAPABILITY.store(BARRIER_OK, Ordering::Relaxed);
            return Err(HostDeviceError::unsupported(
                last_err.clone().unwrap_or_else(windows::core::Error::empty),
            ));
        }
    };
    let dynamic_depth_bias = enhanced_barriers(&device).map_err(|e| {
        let caps = crate::caps::DeviceCaps::probe(&device);
        HostDeviceError::unsupported(
            last_err.unwrap_or_else(|| crate::caps::refine_device_error(e, &caps, on_wine())),
        )
    })?;
    crate::mfg::set_device_adapter(unsafe { device.GetAdapterLuid() });
    Ok((device, dynamic_depth_bias))
}

fn enhanced_barriers(device: &ID3D12Device) -> windows::core::Result<bool> {
    BARRIER_CAPABILITY.store(BARRIER_OK, Ordering::Relaxed);
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
    let ok = unsafe {
        device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12, (&raw mut options).cast(), size_of_val(&options) as u32)
            .is_ok()
    };
    if !ok || !options.EnhancedBarriersSupported.as_bool() {
        BARRIER_CAPABILITY.store(BARRIER_NO_ENHANCED, Ordering::Relaxed);
        return Err(windows::core::Error::new(
            DXGI_ERROR_UNSUPPORTED,
            "the host device has no D3D12 enhanced barriers (D3D12_OPTIONS12.EnhancedBarriersSupported), which \
             the layer requires",
        ));
    }
    device.cast::<ID3D12Device10>().map_err(|e| {
        BARRIER_CAPABILITY.store(BARRIER_NO_DEVICE10, Ordering::Relaxed);
        windows::core::Error::new(
            e.code(),
            "the host device is no ID3D12Device10 (D3D12 enhanced barriers: a texture made in a layout), which the \
             layer requires",
        )
    })?;
    let list = crate::allocators::closed_list(crate::allocators::DIRECT, device)?;
    list.cast::<ID3D12GraphicsCommandList7>().map_err(|e| {
        BARRIER_CAPABILITY.store(BARRIER_NO_LIST7, Ordering::Relaxed);
        windows::core::Error::new(
            e.code(),
            "the host device's command lists are no ID3D12GraphicsCommandList7 (D3D12 enhanced barriers), \
             which the layer requires",
        )
    })?;
    let mut options16 = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
    let dynamic_bias = unsafe {
        device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS16, (&raw mut options16).cast(), size_of_val(&options16) as u32)
            .is_ok()
    } && options16.DynamicDepthBiasSupported.as_bool()
        && list.cast::<ID3D12GraphicsCommandList9>().is_ok();
    Ok(dynamic_bias)
}

const HELD_LATELY: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TwinSync {
    depth: usize,
    colour: usize,
    mips: [u32; 2],
    slices: [u32; 2],
}

impl TwinSync {
    fn for_copy(depth: usize, colour: usize, sub: [u32; 6], shape: [u32; 3], has_plane_pass: bool) -> Option<Self> {
        let [mips, slices, planes] = shape;
        if has_plane_pass || mips == 0 || slices == 0 {
            return None;
        }
        let [first_mip, mip_count, first_slice, slice_count, first_plane, plane_count] = sub;
        let (mips, slices) = if sub == crate::barriers::WHOLE {
            ([0, mips], [0, slices])
        } else if planes != 1 {
            return None;
        } else if mip_count == 0 {
            let (mip, slice) = (first_mip % mips, first_mip / mips);
            if slice >= slices {
                return None;
            }
            ([mip, mip + 1], [slice, slice + 1])
        } else {
            let end_mip = first_mip.checked_add(mip_count)?;
            let end_slice = first_slice.checked_add(slice_count)?;
            if end_mip > mips || end_slice > slices || slice_count == 0 || first_plane != 0 || plane_count != 1 {
                return None;
            }
            ([first_mip, end_mip], [first_slice, end_slice])
        };
        Some(Self { depth, colour, mips, slices })
    }

    fn covers(self, next: Self) -> bool {
        self.depth == next.depth
            && self.colour == next.colour
            && self.mips[0] <= next.mips[0]
            && next.mips[1] <= self.mips[1]
            && self.slices[0] <= next.slices[0]
            && next.slices[1] <= self.slices[1]
    }

    fn extend(self, next: Self) -> Option<(Self, [u32; 6])> {
        if self.depth != next.depth || self.colour != next.colour {
            return None;
        }
        let mut union = self;
        let mut strip = next;
        let (old, new, span, needed) = if self.mips == next.mips {
            (self.slices, next.slices, &mut union.slices, &mut strip.slices)
        } else if self.slices == next.slices {
            (self.mips, next.mips, &mut union.mips, &mut strip.mips)
        } else {
            return None;
        };
        if old[0] <= new[0] && new[0] <= old[1] && old[1] < new[1] {
            span[1] = new[1];
            needed[0] = old[1];
        } else if new[0] < old[0] && old[0] <= new[1] && new[1] <= old[1] {
            span[0] = new[0];
            needed[1] = old[0];
        } else {
            return None;
        }
        let [m, end_m] = strip.mips;
        let [s, end_s] = strip.slices;
        Some((union, [m, end_m - m, s, end_s - s, 0, 1]))
    }

    fn is_whole(self, [mips, slices, planes]: [u32; 3]) -> bool {
        planes == 1 && self.mips == [0, mips] && self.slices == [0, slices]
    }
}

#[derive(Default, Debug, Clone)]
struct TwinSyncTracker {
    entries: Vec<TwinSync>,
}

impl TwinSyncTracker {
    const CAP: usize = 8;

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn covers(&self, next: TwinSync) -> bool {
        self.entries.iter().any(|e| e.covers(next))
    }

    fn extend(&self, next: TwinSync) -> Option<(TwinSync, [u32; 6])> {
        self.entries.iter().find_map(|e| e.extend(next))
    }

    fn record(&mut self, entry: TwinSync) {
        if let Some(slot) = self.entries.iter_mut().find(|e| e.depth == entry.depth && e.colour == entry.colour) {
            *slot = entry;
            return;
        }
        if self.entries.len() >= Self::CAP {
            self.entries.remove(0);
        }
        self.entries.push(entry);
    }

    fn invalidate_resource(&mut self, raw: usize) {
        self.entries.retain(|e| e.depth != raw && e.colour != raw);
    }
}

pub(crate) struct HostList {
    pub(crate) bundles: OnceLock<Mutex<crate::descriptor::host::ListBundles>>,
    pub(crate) list: ID3D12GraphicsCommandList,
    pub(crate) list7: ID3D12GraphicsCommandList7,
    pub(crate) list9: Option<ID3D12GraphicsCommandList9>,
    pub(crate) compute: bool,
    deferred: Mutex<Deferred>,
    held_lately: [std::sync::atomic::AtomicUsize; HELD_LATELY],
    scratch: Mutex<Scratch>,
    named: Mutex<FastMap<usize, Named>>,
    private: Mutex<FastMap<usize, bool>>,
    entries: Mutex<Vec<(std::sync::Arc<crate::resource::HostTexture>, [u32; 6], u32)>>,
    away: Mutex<Vec<(std::sync::Arc<crate::resource::HostTexture>, u32)>>,
    has_away: std::sync::atomic::AtomicBool,
    has_barrier: std::sync::atomic::AtomicBool,
    own_work: std::sync::atomic::AtomicBool,
    pending_barriers: Mutex<crate::barriers::Batch>,
    has_pending_barriers: std::sync::atomic::AtomicBool,
    reads: Mutex<crate::barriers::Reads>,
    has_reads: std::sync::atomic::AtomicBool,
    last: std::sync::atomic::AtomicU8,
    plain_run: std::sync::atomic::AtomicU8,
    twin_sync: Mutex<TwinSyncTracker>,
    has_twin_sync: std::sync::atomic::AtomicBool,
    cut_units: std::sync::atomic::AtomicU64,
    title: bool,
    dirty: std::sync::atomic::AtomicBool,
    twins: Mutex<FastMap<usize, std::sync::Arc<crate::resource::Twin>>>,
    pass_state: std::sync::atomic::AtomicBool,
    uses_changed: std::sync::atomic::AtomicU64,
    texture_writes: std::sync::atomic::AtomicU64,
    prelude: OnceLock<Option<ID3D12GraphicsCommandList>>,
    behind: OnceLock<Option<ID3D12GraphicsCommandList>>,
    leases: Mutex<[Option<crate::allocators::Lease>; 3]>,
    pipelines: Mutex<std::collections::BTreeSet<String>>,
    shared_pipelines: Mutex<Vec<std::sync::Arc<str>>>,
    budget: OnceLock<Option<(ID3D12Resource, usize)>>,
    card_budget: OnceLock<Option<ID3D12Resource>>,
    indirect_args: Mutex<Option<(ID3D12Resource, u64)>>,
    card_constants: Mutex<Option<CardConstants>>,
    card_reads: Mutex<Vec<(usize, usize, usize)>>,
    rt_read: std::sync::atomic::AtomicBool,
    rt_write: std::sync::atomic::AtomicBool,
    repeat: std::sync::atomic::AtomicU8,
    hudless: std::sync::atomic::AtomicU64,
    card_fills: Mutex<Vec<(ID3D12Resource, u64, std::sync::Arc<crate::shadow::Shadow>, u64, u64)>>,
    card_declared: Mutex<Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>>,
    card_closed: Mutex<Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, std::sync::Arc<crate::shadow::Shadow>)>>,
    id: std::sync::atomic::AtomicU64,
    refresh_epoch: std::sync::atomic::AtomicU64,
    _alive: Counted,
    queries: crate::query::OnList,
    pub(crate) zones: crate::cardzones::OnList,
    pub(crate) drawstat: crate::drawstat::OnList,
    notes: Mutex<Vec<Note>>,
    pix_depth: std::sync::atomic::AtomicU32,
    #[cfg(feature = "diagnostics")]
    stamps: OnceLock<Option<(ID3D12QueryHeap, ID3D12Resource)>>,
    #[cfg(feature = "diagnostics")]
    barrier_marks: Mutex<crate::barriers::Marks>,
}

type Prelude = (ID3D12CommandAllocator, ID3D12GraphicsCommandList);

const LEASE_LIST: usize = 0;
const LEASE_PRELUDE: usize = 1;
const LEASE_BEHIND: usize = 2;

#[cfg(feature = "diagnostics")]
pub(crate) const STAMPS: u32 = 4096;

type Note = (String, Option<(u64, u64)>);

#[derive(Clone, Copy, Default)]
pub(crate) struct Repeat {
    pub(crate) syncs: bool,
    pub(crate) again: bool,
    pub(crate) worked: bool,
}

struct Named {
    _copy: std::sync::Arc<crate::resource::HostTexture>,
    last: u32,
    seen: u32,
    none: [bool; 2],
    write: bool,
}

impl Named {
    fn of(copy: &std::sync::Arc<crate::resource::HostTexture>) -> Named {
        Named { _copy: copy.clone(), last: 0, seen: 0, none: [false; 2], write: false }
    }
}

const WRITE_STATES: u32 = 0x4 | 0x8 | 0x10 | 0x100 | 0x400 | 0x1000 | 0x2_0000 | 0x8_0000 | 0x40_0000 | 0x80_0000;

pub(crate) const PLANE_CORNERS: &str = r#"
float4 corner(uint i : SV_VertexID) : SV_Position {
    return float4(float(i & 1) * 4.0 - 1.0, float(i >> 1) * 4.0 - 1.0, 0.0, 1.0);
}
"#;
pub(crate) const PLANE_STEPS: &str = r#"
Texture2DArray<uint> twin : register(t0);
float plane(float4 p : SV_Position) : SV_Depth {
    return float(twin.Load(int4(int2(p.xy), 0, 0))) * asfloat(0x37800080);
}
"#;
pub(crate) const PLANE_FLOATS: &str = r#"
Texture2DArray<float> twin : register(t0);
float plane(float4 p : SV_Position) : SV_Depth {
    return twin.Load(int4(int2(p.xy), 0, 0));
}
"#;

const PLANE_VIEWS: u32 = 256;

struct PlanePass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    made: Mutex<Vec<(bool, i32, Option<PlanePipeline>)>>,
}

type PlanePipeline = (ID3D12RootSignature, ID3D12PipelineState);

unsafe impl Send for PlanePass {}
unsafe impl Sync for PlanePass {}

fn plane_pass() -> Option<&'static PlanePass> {
    static PASS: OnceLock<Option<PlanePass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        unsafe {
            let views: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: PLANE_VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .ok()?;
            Some(PlanePass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: host.device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                made: Mutex::default(),
            })
        }
    })
    .as_ref()
}

pub(crate) fn compile(
    source: &str,
    entry: windows::core::PCSTR,
    target: windows::core::PCSTR,
) -> windows::core::Result<Vec<u8>> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            windows::core::s!("leila"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            let text = unsafe {
                std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                )
            };
            tracing::warn!("shaders of ours: one did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    let bytes = unsafe {
        std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize())
    };
    Ok(bytes.to_vec())
}

impl PlanePass {
    fn pipeline(&self, steps: bool, format: DXGI_FORMAT) -> Option<PlanePipeline> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, pipeline)) = made.iter().find(|m| (m.0, m.1) == (steps, format.0)) {
            return pipeline.clone();
        }
        let pipeline = match Self::make(steps, format) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    steps,
                    format = format.0,
                    "depth planes: no pipeline to draw one from its twin; such planes stay as they are"
                );
                None
            }
        };
        made.push((steps, format.0, pipeline.clone()));
        pipeline
    }

    fn make(steps: bool, format: DXGI_FORMAT) -> windows::core::Result<PlanePipeline> {
        use windows::core::s;
        let device = &host().ok_or_else(windows::core::Error::empty)?.device;
        let vs = compile(PLANE_CORNERS, s!("corner"), s!("vs_5_1"))?;
        let source = if steps { PLANE_STEPS } else { PLANE_FLOATS };
        let ps = compile(source, s!("plane"), s!("ps_5_1"))?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytes.as_ptr().cast(),
            BytecodeLength: bytes.len(),
        };
        unsafe {
            let range = D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
            };
            let param = D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &range,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            };
            let root = root_signature_from_params(device, &[param])?;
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
) {
    let (Some(host), Some(pass)) = (host(), plane_pass()) else {
        return;
    };
    let (of, twin) = unsafe { (depth.GetDesc(), plane.GetDesc()) };
    let steps = twin.Format.0 == 53;
    let format = DXGI_FORMAT(match of.Format.0 {
        44 => 45,
        19 => 20,
        typed => typed,
    });
    let Some((root, pipeline)) = pass.pipeline(steps, format) else {
        return;
    };
    let slices = u32::from(of.DepthOrArraySize);
    let mips = u32::from(of.MipLevels);
    if slices == 0 || mips == 0 {
        return;
    }
    unsafe {
        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetGraphicsRootSignature(&root);
        list.SetPipelineState(&pipeline);
        list.IASetPrimitiveTopology(
            windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4),
        );
    }
    for slice in 0..slices {
        for mip in 0..mips {
            let slot = pass.next.fetch_add(1, Ordering::Relaxed) % PLANE_VIEWS;
            let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT(if steps { 57 } else { 41 }),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                        MostDetailedMip: mip,
                        MipLevels: 1,
                        FirstArraySlice: slice,
                        ArraySize: 1,
                        ..Default::default()
                    },
                },
            };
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
            let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: pass.cpu + (slot * pass.step) as usize,
            };
            let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
                ptr: pass.gpu + u64::from(slot * pass.step),
            };
            unsafe {
                host.device
                    .CreateShaderResourceView(plane, Some(&view), cpu);
                crate::shows::wrote(cpu, Some(plane), "as a pass's view of a plane");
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
                list.DrawInstanced(3, 1, 0, 0);
            }
            crate::resource::PLANES[0].fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn record_twin_copy(
    list: &ID3D12GraphicsCommandList,
    depth: &crate::resource::HostTexture,
    twin: &crate::resource::Twin,
    sub: [u32; 6],
    colour: bool,
) {
    let whole = sub == crate::barriers::WHOLE;
    let [mips, slices, _] = depth.shape();
    let depth = &depth.texture;
    let (from, to) = if colour {
        (depth, &twin.colour.texture)
    } else {
        (&twin.colour.texture, depth)
    };
    crate::resource::TWINS[2 + usize::from(colour)].fetch_add(1, Ordering::Relaxed);
    if colour && twin.plane.is_some() {
        crate::resource::PLANES[1].fetch_add(1, Ordering::Relaxed);
    }
    let subresource = |texture: &ID3D12Resource, index: u32| D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index,
        },
    };
    let Some(through) = &twin.through else {
        unsafe {
            if whole {
                list.CopyResource(to, from);
            } else if sub[1] == 0 {
                list.CopyTextureRegion(&subresource(to, sub[0]), 0, 0, 0, &subresource(from, sub[0]), None);
            } else {
                for slice in sub[2]..(sub[2] + sub[3]).min(slices) {
                    for mip in sub[0]..(sub[0] + sub[1]).min(mips) {
                        let index = mip + slice * mips;
                        list.CopyTextureRegion(&subresource(to, index), 0, 0, 0, &subresource(from, index), None);
                    }
                }
            }
        }
        return;
    };
    let rows = &twin.through_rows;
    let planes = rows.len() as u32;
    if planes == 0 {
        return;
    }
    let (first_from, first_to) = if colour { (planes, 0) } else { (0, planes) };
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
        list.ResourceBarrier(&[transition(through, common, dest)]);
        for (i, row) in rows.iter().enumerate() {
            let index = first_from + i as u32;
            list.CopyTextureRegion(&placed(row), 0, 0, 0, &subresource(from, index), None);
        }
        list.ResourceBarrier(&[transition(through, dest, source)]);
        for (i, row) in rows.iter().enumerate() {
            let index = first_to + i as u32;
            list.CopyTextureRegion(&subresource(to, index), 0, 0, 0, &placed(row), None);
        }
        list.ResourceBarrier(&[transition(through, source, common)]);
    }
}

pub(crate) fn dred_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if let Some(mark) = crumbs_mark() {
            let _ = std::fs::remove_file(mark);
        }
        leila_core::switch::on("LEILA_D3D12_DRED")
    })
}

fn crumbs_mark() -> Option<std::path::PathBuf> {
    leila_core::Config::load().ok().map(|c| c.cache_dir.join("gpu-crumbs-next"))
}

static MESH_GROUPS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

static BUDGET_SPENT: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

static CLAMP_NOTES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn timing_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_GPU_TIMING"))
}

#[cfg(feature = "diagnostics")]
pub(crate) fn timing_run() -> bool {
    timing_on()
}

#[cfg(feature = "diagnostics")]
pub(crate) fn heap_kind(resource: &ID3D12Resource) -> String {
    let mut heap = D3D12_HEAP_PROPERTIES::default();
    if unsafe { resource.GetHeapProperties(Some(&mut heap), None) }.is_err() {
        return "heap unknown (reserved?)".into();
    }
    match heap.Type.0 {
        1 => "default".into(),
        2 => "upload (PC memory)".into(),
        3 => "readback (PC memory)".into(),
        5 => "gpu-upload (card memory)".into(),
        4 => format!(
            "custom {} cpu-page {}",
            match heap.MemoryPoolPreference.0 {
                1 => "L0 (PC memory)",
                2 => "L1 (card memory)",
                _ => "pool unknown",
            },
            match heap.CPUPageProperty.0 {
                1 => "not-available",
                2 => "write-combine",
                3 => "write-back",
                _ => "unknown",
            }
        ),
        t => format!("type {t}"),
    }
}

fn aftermath_wanted() -> bool {
    #[cfg(feature = "aftermath")]
    return crate::aftermath::wanted();
    #[cfg(not(feature = "aftermath"))]
    false
}

pub(crate) fn names_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        dred_on() || aftermath_wanted() || leila_core::switch::on("LEILA_NAME_OBJECTS")
    })
}

pub(crate) fn name(object: &impl Interface, text: impl FnOnce() -> String) {
    if names_on()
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

#[derive(Clone, Copy)]
enum CardMapped {
    GpuUpload,
    Cvv,
    Small,
}

struct Chunk {
    buffer: ID3D12Resource,
    data: usize,
    gpu: u64,
    card: bool,
    small: bool,
}

unsafe impl Send for Chunk {}

#[derive(Default)]
struct Scratch {
    chunks: Vec<(Chunk, u64)>,
    current: usize,
    used: u64,
}

unsafe impl Send for Scratch {}

impl Drop for Scratch {
    fn drop(&mut self) {
        give_chunks(std::mem::take(&mut self.chunks));
    }
}

const SCRATCH_CHUNK: u64 = 4 << 20;
const SCRATCH_FIRST: u64 = 256 << 10;
const SCRATCH_MIDDLE: u64 = 1 << 20;

fn scratch_mid_tier() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_SCRATCH_MID_TIER");
        tracing::info!(on, "list scratch: 1 MiB intermediate chunk tier (LEILA_SCRATCH_MID_TIER)");
        on
    })
}

fn scratch_chunk_size(mid: bool, previous: Option<u64>, len: u64) -> u64 {
    if previous.is_none() && len <= SCRATCH_FIRST {
        SCRATCH_FIRST
    } else if mid && previous.unwrap_or(0) < SCRATCH_MIDDLE && len <= SCRATCH_MIDDLE {
        SCRATCH_MIDDLE
    } else {
        SCRATCH_CHUNK
    }
}

#[cfg(test)]
#[test]
fn scratch_chunks_grow_without_undersizing_a_request() {
    assert_eq!(scratch_chunk_size(false, None, SCRATCH_FIRST), SCRATCH_FIRST);
    assert_eq!(scratch_chunk_size(false, None, SCRATCH_FIRST + 256), SCRATCH_CHUNK);
    assert_eq!(scratch_chunk_size(false, Some(SCRATCH_FIRST), SCRATCH_MIDDLE), SCRATCH_CHUNK);
    assert_eq!(scratch_chunk_size(false, Some(SCRATCH_FIRST), 256), SCRATCH_CHUNK);

    assert_eq!(scratch_chunk_size(true, None, SCRATCH_FIRST), SCRATCH_FIRST);
    assert_eq!(scratch_chunk_size(true, None, SCRATCH_FIRST + 256), SCRATCH_MIDDLE);
    assert_eq!(scratch_chunk_size(true, Some(SCRATCH_FIRST), SCRATCH_MIDDLE), SCRATCH_MIDDLE);
    assert_eq!(scratch_chunk_size(true, Some(SCRATCH_MIDDLE), 256), SCRATCH_CHUNK);
    assert_eq!(scratch_chunk_size(true, None, SCRATCH_MIDDLE + 256), SCRATCH_CHUNK);
    assert_eq!(scratch_chunk_size(true, Some(SCRATCH_FIRST), SCRATCH_MIDDLE + 1), SCRATCH_CHUNK);
    assert_eq!(scratch_chunk_size(true, Some(SCRATCH_CHUNK), 256), SCRATCH_CHUNK);
}

#[cfg(test)]
#[test]
fn scratch_middle_tier_tradeoff_is_visible_for_escalating_lists() {
    let first = scratch_chunk_size(true, None, SCRATCH_FIRST);
    let middle = scratch_chunk_size(true, Some(first), SCRATCH_MIDDLE);
    let last = scratch_chunk_size(true, Some(middle), SCRATCH_MIDDLE);
    assert_eq!([first, middle, last], [SCRATCH_FIRST, SCRATCH_MIDDLE, SCRATCH_CHUNK]);
    assert_eq!(first + middle, 5 * (1 << 18));
    assert_eq!(SCRATCH_FIRST + SCRATCH_CHUNK - (first + middle), 3 * (1 << 20));
}

#[inline]
fn scratch_span<const ALIGN: u64>(used: u64, len: u64) -> std::ops::Range<u64> {
    let start = used.next_multiple_of(ALIGN);
    start..start + len
}

#[test]
fn packed_words_do_not_overlap_an_aligned_cbv_or_run_past_the_chunk() {
    let first = scratch_span::<4>(0, 4);
    let second = scratch_span::<4>(first.end, 12);
    let cbv = scratch_span::<256>(second.end, 256);
    assert_eq!((first, second, cbv.clone()), (0..4, 4..16, 256..512));
    assert_eq!(scratch_span::<4>(cbv.end, 4), 512..516);
    assert_eq!(scratch_span::<4>(SCRATCH_FIRST - 4, 4).end, SCRATCH_FIRST);
    assert!(scratch_span::<256>(SCRATCH_FIRST - 4, 256).end > SCRATCH_FIRST);
}

#[test]
fn scratch_chunks_keep_the_two_old_tiers_off_and_grow_through_one_mib_on() {
    assert_eq!(scratch_chunk_size(false, None, SCRATCH_FIRST), SCRATCH_FIRST);
    assert_eq!(scratch_chunk_size(false, None, SCRATCH_FIRST + 1), SCRATCH_CHUNK);
    assert_eq!(scratch_chunk_size(false, Some(SCRATCH_FIRST), 4), SCRATCH_CHUNK);
    assert_eq!(scratch_chunk_size(false, Some(SCRATCH_CHUNK), 4), SCRATCH_CHUNK);
    assert_eq!(scratch_chunk_size(true, None, SCRATCH_FIRST), SCRATCH_FIRST);
    assert_eq!(scratch_chunk_size(true, None, SCRATCH_FIRST + 1), SCRATCH_MIDDLE);
    assert_eq!(scratch_chunk_size(true, Some(SCRATCH_FIRST), SCRATCH_MIDDLE), SCRATCH_MIDDLE);
    assert_eq!(scratch_chunk_size(true, Some(SCRATCH_FIRST), 4), SCRATCH_MIDDLE);
    assert_eq!(scratch_chunk_size(true, Some(SCRATCH_MIDDLE), 256), SCRATCH_CHUNK);
    assert_eq!(scratch_chunk_size(true, None, SCRATCH_MIDDLE + 1), SCRATCH_CHUNK);
    assert_eq!(scratch_chunk_size(true, Some(SCRATCH_FIRST), SCRATCH_MIDDLE + 1), SCRATCH_CHUNK);
    assert_eq!(scratch_chunk_size(true, Some(SCRATCH_CHUNK), 256), SCRATCH_CHUNK);
}

#[cfg(test)]
#[test]
#[ignore = "requires a D3D12 device and mapped scratch buffers"]
fn table_words_pack_between_aligned_scratch_views() {
    let list = host().expect("a D3D12 device").new_list().unwrap();
    let (first, offset, _) = list.scratch_words(1).unwrap();
    assert_eq!(offset, 0);
    assert!(list.scratch_words(0).is_none());
    assert!(list.scratch_words(usize::MAX).is_none());
    let (second, offset, _) = list.scratch_words(3).unwrap();
    assert_eq!(first.as_raw(), second.as_raw());
    assert_eq!(offset, 4);

    let (cbv, offset, gpu, _) = list.scratch_view(64).unwrap();
    assert_eq!(cbv.as_raw(), first.as_raw());
    assert_eq!((offset, gpu % 256), (256, 0));
    let words = (SCRATCH_FIRST - 512 - 4) / 4;
    assert_eq!(list.scratch_words(words as usize).unwrap().1, 512);
    let (last, offset, _) = list.scratch_words(1).unwrap();
    assert_eq!(last.as_raw(), first.as_raw());
    assert_eq!(offset, SCRATCH_FIRST - 4);
    let (next, offset, gpu, _) = list.scratch_view(1).unwrap();
    assert_ne!(next.as_raw(), first.as_raw());
    assert_eq!((offset, gpu % 256), (0, 0));
}

const SPARE_MOST: u64 = 128 << 20;

pub(crate) static SCRATCH_ON_CARD: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[track_caller]
fn scratch_buffer(host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8, bool, bool)> {
    if let Some((buffer, data)) = host.card_mapped_buffer(Pool::Bind, size) {
        crate::made::at("card-mapped buffer", size);
        SCRATCH_ON_CARD[0].fetch_add(1, Ordering::Relaxed);
        SCRATCH_ON_CARD[1].fetch_add(size, Ordering::Relaxed);
        let small = host.card_maps_small();
        return Some((buffer, data, !small, small));
    }
    host.upload_buffer(Pool::Bind, size).map(|(buffer, data)| (buffer, data, false, false))
}

struct Spare<T> {
    kept: Vec<(T, u64)>,
    bytes: u64,
}

impl<T> Spare<T> {
    const fn new() -> Self {
        Spare { kept: Vec::new(), bytes: 0 }
    }

    fn take(&mut self, size: u64) -> Option<T> {
        let at = self.kept.iter().rposition(|(_, s)| *s == size)?;
        self.bytes -= size;
        Some(self.kept.remove(at).0)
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

static SPARE: Mutex<Spare<Chunk>> = Mutex::new(Spare::new());

fn take_chunk(host: &Host, size: u64) -> Option<Chunk> {
    if let Some(chunk) = SPARE.lock().unwrap_or_else(|e| e.into_inner()).take(size)
    {
        ALIVE[3].fetch_sub(1, Ordering::Relaxed);
        ALIVE[4].fetch_sub(size, Ordering::Relaxed);
        ALIVE[5].fetch_add(1, Ordering::Relaxed);
        return Some(chunk);
    }
    let (buffer, data, card, small) = scratch_buffer(host, size)?;
    name(&buffer, || "list scratch".into());
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    ALIVE[1].fetch_add(1, Ordering::Relaxed);
    ALIVE[2].fetch_add(size, Ordering::Relaxed);
    Some(Chunk {
        buffer,
        data: data as usize,
        gpu,
        card,
        small,
    })
}

fn give_chunks(chunks: Vec<(Chunk, u64)>) {
    if chunks.is_empty() {
        return;
    }
    let mut freed = Vec::new();
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        for (chunk, size) in chunks {
            match spare.give(chunk, size, SPARE_MOST) {
                None => {
                    ALIVE[3].fetch_add(1, Ordering::Relaxed);
                    ALIVE[4].fetch_add(size, Ordering::Relaxed);
                }
                Some(chunk) => {
                    ALIVE[1].fetch_sub(1, Ordering::Relaxed);
                    ALIVE[2].fetch_sub(size, Ordering::Relaxed);
                    freed.push((chunk, size));
                }
            }
        }
    }
    for (chunk, size) in freed {
        let small = chunk.small;
        drop(chunk);
        if small {
            crate::nvapi::small_bar_give(size);
        }
    }
}

struct CardWork {
    sync: Vec<Prelude>,
    check: Vec<Prelude>,
    fetch: Prelude,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    differs: (ID3D12Resource, usize, u64),
    fetched: Option<(ID3D12Resource, usize, u64)>,
    taken: u32,
    out: u32,
    inflight: Option<CardInflight>,
}

struct CardInflight {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    table: (ID3D12Resource, usize, u64),
    fetched: (ID3D12Resource, usize, u32),
    landed: u32,
    brought: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, u64)>,
}

unsafe impl Send for CardWork {}

static CARD_WORK: Mutex<Option<CardWork>> = Mutex::new(None);

pub(crate) fn root_param_constants(
    shader_register: u32,
    num_32bit_values: u32,
) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: shader_register,
                RegisterSpace: 0,
                Num32BitValues: num_32bit_values,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

pub(crate) fn root_param_descriptor(
    parameter_type: D3D12_ROOT_PARAMETER_TYPE,
    shader_register: u32,
) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: parameter_type,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR {
                ShaderRegister: shader_register,
                RegisterSpace: 0,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

pub(crate) fn root_signature_from_params(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER],
) -> windows::core::Result<ID3D12RootSignature> {
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    unsafe {
        let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

pub(crate) fn card_compare_root_signature(
    device: &ID3D12Device,
) -> windows::core::Result<ID3D12RootSignature> {
    root_signature_from_params(
        device,
        &[
            root_param_constants(0, 6),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
        ],
    )
}

pub(crate) fn card_fetch_root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    root_signature_from_params(
        device,
        &[
            root_param_constants(0, 8),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
            root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 2),
        ],
    )
}

pub(crate) const CARD_COMPARE_WIDE: &str = r#"
cbuffer Span : register(b0) {
    uint first;
    uint skew;
    uint size;
    uint pieces;
    uint out_at;
    uint compare;
};
StructuredBuffer<uint> now : register(t0);
RWStructuredBuffer<uint> hashes : register(u0);
RWStructuredBuffer<uint> differs : register(u1);
groupshared uint4 part[64];
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex) {
    uint piece = first + group.x;
    uint lo = piece * 65536u;
    lo = lo > skew ? lo - skew : 0u;
    uint hi = min((piece + 1u) * 65536u - skew, size);
    lo = lo & ~15u;
    hi = (hi + 15u) & ~15u;
    uint4 h = uint4(0x9E3779B9u, 0x85EBCA6Bu, 0xC2B2AE35u, 0x27D4EB2Fu) ^ ((t + 1u) * 0x9E3779B1u);
    [loop]
    for (uint at = lo + t * 16u; at < hi; at += 1024u) {
        uint w = at / 4u;
        uint4 v = uint4(now[w], now[w + 1u], now[w + 2u], now[w + 3u]);
        h = (h ^ v) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
    h = (h ^ (h >> 16)) * 0x85EBCA6Bu;
    h += h.yzwx;
    h = (h ^ (h >> 13)) * 0xC2B2AE35u;
    h += h.zwxy;
    h ^= h >> 16;
    part[t] = h;
    GroupMemoryBarrierWithGroupSync();
    if (t != 0u || group.x >= pieces) return;
    uint4 all = uint4(0u, 0u, 0u, 0u);
    [loop]
    for (uint i = 0u; i < 64u; i++) {
        all += part[i];
    }
    uint hw = piece * 4u;
    if (compare != 0u) {
        uint4 old = uint4(hashes[hw], hashes[hw + 1u], hashes[hw + 2u], hashes[hw + 3u]);
        differs[(out_at / 4u) + group.x] = any(all != old) ? 1u : 0u;
        if (compare == 2u) {
            hashes[hw] = all.x;
            hashes[hw + 1u] = all.y;
            hashes[hw + 2u] = all.z;
            hashes[hw + 3u] = all.w;
        }
    } else {
        hashes[hw] = all.x;
        hashes[hw + 1u] = all.y;
        hashes[hw + 2u] = all.z;
        hashes[hw + 3u] = all.w;
    }
}
"#;

fn inflight_fetch() -> bool {
    late()
}

const INFLIGHT_FETCH_BYTES: u64 = 64 << 20;

pub(crate) const INFLIGHT_SLOT: u64 = (64 << 10) + 16;

pub(crate) fn inflight_slots(bytes: u64) -> u32 {
    let wanted = (bytes >> 16).clamp(1, 1 << 15);
    1u32 << (63 - wanted.leading_zeros())
}

pub(crate) const INFLIGHT_NONE: u32 = 0xffff_ffff;

pub(crate) fn inflight_piece_from(span: &crate::shadow::CardSpan, i: u32) -> usize {
    let lo = (span.first + i) as usize * 65536;
    let lo = lo.saturating_sub(span.skew as usize);
    lo & !15
}

pub(crate) fn inflight_gets_slot(k: u32, floor: u32, slots: u32) -> bool {
    k.wrapping_sub(floor) < slots
}

pub(crate) const CARD_FETCH: &str = r#"
#define SLOT 65552u
#define NONE 0xffffffffu
cbuffer Span : register(b0) {
    uint first;
    uint skew;
    uint size;
    uint pieces;
    uint out_at;
    uint landed;
    uint slots;
    uint groups;
};
StructuredBuffer<uint> now : register(t0);
RWStructuredBuffer<uint> differs : register(u0);
RWStructuredBuffer<uint> table : register(u1);
RWStructuredBuffer<uint> fetched : register(u2);
groupshared uint ticket;
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex) {
    [loop]
    for (uint i = group.x; i < pieces; i += groups) {
        if (t == 0u) {
            uint entry = NONE;
            if (differs[(out_at / 4u) + i] != 0u) {
                uint k;
                InterlockedAdd(table[0], 1u, k);
                entry = k;
            }
            table[1u + (out_at / 4u) + i] = entry;
            ticket = entry;
        }
        GroupMemoryBarrierWithGroupSync();
        uint k = ticket;
        GroupMemoryBarrierWithGroupSync();
        if (k != NONE && (k - landed) < slots) {
            uint piece = first + i;
            uint lo = piece * 65536u;
            lo = lo > skew ? lo - skew : 0u;
            uint hi = min((piece + 1u) * 65536u - skew, size);
            lo = lo & ~15u;
            hi = (hi + 15u) & ~15u;
            uint into = (k % slots) * (SLOT / 4u);
            [loop]
            for (uint at = lo + t * 16u; at < hi; at += 1024u) {
                uint w = at / 4u;
                uint d = into + (at - lo) / 4u;
                fetched[d] = now[w];
                fetched[d + 1u] = now[w + 1u];
                fetched[d + 2u] = now[w + 2u];
                fetched[d + 3u] = now[w + 3u];
            }
        }
    }
}
"#;

static CARD_PASSES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

struct CardRange {
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    declared: (usize, usize),
    span: crate::shadow::CardSpan,
    at: u32,
    compared: bool,
}

struct CardPlan {
    ranges: Vec<CardRange>,
    check: Option<ID3D12CommandList>,
    _synced: Vec<std::sync::Arc<crate::shadow::Shadow>>,
    lists: Vec<(bool, Prelude)>,
    sent_as: u64,
    inflight: bool,
    inflight_landed: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StepFrom {
    CopyRegion,
    CopyResource,
    FillTable,
    FillRoot,
    FillUpload,
    FillFootprint,
}

impl StepFrom {
    #[cfg(feature = "diagnostics")]
    pub(crate) const N: usize = 6;
    #[cfg(feature = "diagnostics")]
    pub(crate) const ALL: [StepFrom; Self::N] =
        [Self::CopyRegion, Self::CopyResource, Self::FillTable, Self::FillRoot, Self::FillUpload, Self::FillFootprint];

    #[cfg(feature = "diagnostics")]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::CopyRegion => "title buffer-region copies",
            Self::CopyResource => "title whole-buffer copies",
            Self::FillTable => "fills for table constant views",
            Self::FillRoot => "fills for root constant views not on 256 bytes",
            Self::FillUpload => "fills of upload blocks",
            Self::FillFootprint => "fills of texture copy footprints",
        }
    }
}

enum Step {
    Copy(usize, usize, usize, StepFrom),
    Fill(usize, usize, usize, StepFrom),
    Refresh(std::sync::Arc<crate::shadow::Shadow>, usize, usize, Ask),
    Run(Box<dyn Fn() + Send>),
    Host(Box<dyn Fn() + Send>),
    HostRead(usize, usize, Box<dyn Fn() + Send>),
    GpuWrite(std::sync::Arc<crate::shadow::Shadow>, usize, usize),
    Exact(std::sync::Arc<crate::shadow::Shadow>, usize, usize, Ask),
}

#[derive(Clone, Copy)]
pub(crate) struct QueueFence {
    pub(crate) queue: usize,
    pub(crate) value: u64,
}

impl QueueFence {
    pub(crate) fn reached(self, completed: impl FnOnce(usize) -> u64) -> bool {
        let done = completed(self.queue);
        done != u64::MAX && done >= self.value
    }

    pub(crate) fn is_complete(self) -> bool {
        self.reached(capture_completed)
    }
}

pub(crate) fn capture_completed(queue: usize) -> u64 {
    host().map_or(0, |h| h.completed_fence(queue))
}

type AfterSignal = Box<dyn FnOnce(QueueFence) + Send>;

#[derive(Default)]
struct Deferred {
    copies: Vec<Step>,
    uploads: Vec<ID3D12Resource>,
    upload_bytes: u64,
    kept: Vec<windows::core::IUnknown>,
    kept_ids: FastSet<usize>,
    copies_held: FastMap<usize, std::sync::Arc<crate::shadow::Shadow>>,
    held: Vec<Box<dyn std::any::Any + Send>>,
    refreshed: FastSet<(usize, usize, usize)>,
    table_constants: TableFills,
    textures: FastSet<usize>,
    writes: Vec<(usize, crate::queue::Written, usize)>,
    backs: Vec<(ID3D12Resource, usize, [usize; 3])>,
    wrote: FastMap<usize, std::sync::Arc<crate::resource::HostTexture>>,
    texture_backs: Vec<crate::copyback::Back>,
    readbacks: Vec<crate::copyback::readbacks::Writes>,
    readback_backs: Vec<crate::copyback::readbacks::Back>,
    budget_zeroed: bool,
    indirect_used: u64,
    open_uses: Vec<std::sync::Arc<crate::bufobj::Object>>,
    at_close: crate::fillclose::AtClose,
    #[cfg(feature = "diagnostics")]
    heap_constants: crate::constcheck::Held,
    #[cfg(feature = "diagnostics")]
    fed_reads: crate::heapfeed::Reads,
    ends_at_write: bool,
    after_signal: Vec<AfterSignal>,
}

#[derive(Default)]
struct TableFills {
    entries: FastMap<(usize, usize), (usize, u64)>,
}

impl TableFills {
    #[inline]
    fn get(&self, key: (usize, usize)) -> Option<(usize, u64)> {
        self.entries.get(&key).copied()
    }

    #[inline]
    fn insert(&mut self, key: (usize, usize), raw: usize, offset: u64) {
        self.entries.insert(key, (raw, offset));
    }

    #[inline]
    fn clear(&mut self) {
        self.entries.clear();
    }

    fn reuse(&mut self) {
        self.entries.reuse();
    }
}

impl Deferred {
    fn hold_upload(&mut self, buffer: ID3D12Resource, size: u64) {
        ALIVE[6].fetch_add(1, Ordering::Relaxed);
        ALIVE[7].fetch_add(size, Ordering::Relaxed);
        self.upload_bytes += size;
        self.uploads.push(buffer);
    }
}

impl Deferred {
    fn clear(&mut self) {
        let Deferred {
            copies,
            uploads,
            upload_bytes,
            kept,
            kept_ids,
            copies_held,
            held,
            refreshed,
            table_constants,
            textures,
            writes,
            backs,
            wrote,
            texture_backs,
            readbacks,
            readback_backs,
            budget_zeroed,
            indirect_used,
            open_uses,
            at_close,
            #[cfg(feature = "diagnostics")]
            heap_constants,
            #[cfg(feature = "diagnostics")]
            fed_reads,
            ends_at_write,
            after_signal,
        } = self;
        after_signal.clear();
        ALIVE[6].fetch_sub(uploads.len() as u64, Ordering::Relaxed);
        ALIVE[7].fetch_sub(*upload_bytes, Ordering::Relaxed);
        copies.reuse();
        uploads.reuse();
        *upload_bytes = 0;
        kept.reuse();
        kept_ids.reuse();
        copies_held.reuse();
        held.reuse();
        refreshed.reuse();
        table_constants.reuse();
        textures.reuse();
        writes.reuse();
        backs.reuse();
        wrote.reuse();
        texture_backs.reuse();
        readbacks.reuse();
        readback_backs.reuse();
        *budget_zeroed = false;
        *indirect_used = 0;
        open_uses.reuse();
        at_close.reuse();
        #[cfg(feature = "diagnostics")]
        heap_constants.reuse();
        #[cfg(feature = "diagnostics")]
        fed_reads.reuse();
        *ends_at_write = false;
    }
}

pub(crate) const KEEP_BYTES: usize = 256 << 10;

pub(crate) type FastHash = std::hash::BuildHasherDefault<crate::descriptor::stage::KeyHasher>;
pub(crate) type FastMap<K, V> = std::collections::HashMap<K, V, FastHash>;
pub(crate) type FastSet<K> = std::collections::HashSet<K, FastHash>;

pub(crate) trait Reuse {
    fn reuse(&mut self);
}

impl<T> Reuse for Vec<T> {
    fn reuse(&mut self) {
        if self.capacity().saturating_mul(std::mem::size_of::<T>()) > KEEP_BYTES {
            *self = Vec::new();
        } else {
            self.clear();
        }
    }
}

impl<K, V, S: Default> Reuse for std::collections::HashMap<K, V, S> {
    fn reuse(&mut self) {
        if self.capacity().saturating_mul(std::mem::size_of::<(K, V)>()) > KEEP_BYTES {
            *self = Self::default();
        } else {
            self.clear();
        }
    }
}

impl<K, S: Default> Reuse for std::collections::HashSet<K, S> {
    fn reuse(&mut self) {
        if self.capacity().saturating_mul(std::mem::size_of::<K>()) > KEEP_BYTES {
            *self = Self::default();
        } else {
            self.clear();
        }
    }
}

impl Drop for Deferred {
    fn drop(&mut self) {
        ALIVE[6].fetch_sub(self.uploads.len() as u64, Ordering::Relaxed);
        ALIVE[7].fetch_sub(self.upload_bytes, Ordering::Relaxed);
    }
}

thread_local! {
    static SENT_OBJECTS: std::cell::RefCell<FastSet<usize>> = std::cell::RefCell::new(FastSet::default());
}

struct SentObjects(Option<FastSet<usize>>);

impl SentObjects {
    fn new() -> Self {
        Self(None)
    }

    fn insert(&mut self, id: usize) -> bool {
        let set = self.0.get_or_insert_with(|| SENT_OBJECTS.with(|cell| std::mem::take(&mut *cell.borrow_mut())));
        set.insert(id)
    }
}

impl Drop for SentObjects {
    fn drop(&mut self) {
        if let Some(mut set) = self.0.take() {
            if std::thread::panicking() {
                return;
            }
            set.reuse();
            SENT_OBJECTS.with(|cell| {
                let mut slot = cell.borrow_mut();
                if set.capacity() >= slot.capacity() {
                    *slot = set;
                }
            });
        }
    }
}

#[cfg(test)]
mod sent_objects_tests {
    use super::{SENT_OBJECTS, SentObjects};

    #[test]
    fn sent_objects_dedupes_and_reuses_its_set_without_polluting_on_panic() {
        {
            let _empty = SentObjects::new();
        }
        let mut seen = Vec::new();
        {
            let mut sent = SentObjects::new();
            for id in [0x1000usize, 0x2000, 0x1000, 0x3000] {
                if sent.insert(id) {
                    seen.push(id);
                }
            }
        }
        assert_eq!(seen, vec![0x1000, 0x2000, 0x3000]);
        let tls_cap = SENT_OBJECTS.with(|c| {
            let s = c.borrow();
            assert!(s.is_empty());
            s.capacity()
        });
        assert!(tls_cap >= 3, "expected retained capacity across submissions, got {tls_cap}");
        let panicked = std::panic::catch_unwind(|| {
            let mut sent = SentObjects::new();
            assert!(sent.insert(0xDEAD));
            panic!("simulated callback panic");
        });
        assert!(panicked.is_err());
        {
            let mut sent = SentObjects::new();
            assert!(sent.insert(0xDEAD));
        }
    }
}

pub(crate) fn late() -> bool {
    !timing_on()
}

static RELAY_MOVED: std::sync::Condvar = std::sync::Condvar::new();

static LINE_LANDED: std::sync::Condvar = std::sync::Condvar::new();

static QUEUE_ORDER: Mutex<u64> = Mutex::new(0);

struct FetchMark {
    fence: ID3D12Fence,
    value: u64,
    told: u64,
}
unsafe impl Send for FetchMark {}
static RELAY_FETCH: Mutex<Option<FetchMark>> = Mutex::new(None);

static RELAY_STATS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

static INFLIGHT_STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

pub(crate) fn fallback_fetched_mark(inflight: bool, after: u64, landed: Option<u64>) -> u64 {
    match (inflight, landed) {
        (false, _) => after,
        (true, Some(landed)) => landed.min(after),
        (true, None) => 0,
    }
}

pub(crate) fn inflight_raise(landed: u32, k: u32) -> u32 {
    let next = k.wrapping_add(1);
    if (next.wrapping_sub(landed) as i32) > 0 { next } else { landed }
}

fn inflight_tickets_landed(plans: &[&CardPlan]) {
    let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(work) = work.as_mut() else {
        return;
    };
    let dwords = (work.differs.2 / 4) as usize;
    let Some(inflight) = work.inflight.as_mut() else {
        return;
    };
    let table = unsafe { std::slice::from_raw_parts((inflight.table.1 as *const u32).add(1), dwords) };
    for plan in plans.iter().filter(|p| p.inflight) {
        for r in plan.ranges.iter().filter(|r| r.compared) {
            for p in 0..r.span.pieces {
                if let Some(&k) = table.get((r.at + p) as usize)
                    && k != INFLIGHT_NONE
                {
                    inflight.landed = inflight_raise(inflight.landed, k);
                }
            }
        }
    }
    if let Some(last) = plans.iter().map(|p| p.sent_as).max() {
        inflight.brought.retain(|b| b.3 > last);
    }
}

fn landable(line: &[Option<(usize, u64)>], completed: [u64; 2]) -> usize {
    line.iter().position(|f| f.is_some_and(|(q, f)| f > completed[q])).unwrap_or(line.len())
}

fn flagged_pieces(flags: &[(usize, u32, bool)]) -> std::collections::HashSet<(usize, u32)> {
    flags.iter().filter(|f| f.2).map(|f| (f.0, f.1)).collect()
}

const LATE_MOST: usize = 256;

type Declared = (std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>);

type Closed = (std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>, std::sync::Arc<crate::shadow::Shadow>);

fn closed_in_line(closed: &[Closed]) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
    closed
        .iter()
        .flat_map(|(_, ranges, from)| ranges.iter().map(move |&(a, b)| (std::sync::Arc::as_ptr(from) as usize, a, b)))
}

fn merge_release_ranges(
    into: &mut std::borrow::Cow<'_, [(usize, usize)]>,
    ranges: &[(usize, usize)],
    mut duplicate: impl FnMut((usize, usize)),
) {
    for &range in ranges {
        if into.contains(&range) {
            duplicate(range);
        } else {
            into.to_mut().push(range);
        }
    }
}

#[cfg(test)]
mod release_range_tests {
    use super::merge_release_ranges;
    use std::borrow::Cow;

    #[test]
    fn duplicate_ranges_keep_the_borrowed_slice() {
        let back = [(4, 8), (12, 16)];
        let closed = [(4, 8), (12, 16)];
        let mut merged = Cow::Borrowed(&back[..]);
        let mut duplicates = Vec::new();

        merge_release_ranges(&mut merged, &closed, |range| duplicates.push(range));

        assert!(matches!(merged, Cow::Borrowed(_)));
        assert_eq!(&*merged, &back);
        assert_eq!(duplicates, closed);
    }

    #[test]
    fn new_ranges_clone_only_when_the_merge_is_needed() {
        let back = [(4, 8), (12, 16)];
        let closed = [(4, 8), (20, 24)];
        let mut merged = Cow::Borrowed(&back[..]);
        let mut duplicates = Vec::new();

        merge_release_ranges(&mut merged, &closed, |range| duplicates.push(range));

        assert!(matches!(merged, Cow::Owned(_)));
        assert_eq!(&*merged, &[(4, 8), (12, 16), (20, 24)]);
        assert_eq!(duplicates, [(4, 8)]);
    }
}

#[cfg(test)]
mod nvidia_blackwell_tests {
    use super::is_nvidia_blackwell_description;

    #[test]
    fn is_nvidia_blackwell_description_distinguishes_blackwell_from_ada_and_ampere() {
        for blackwell in [
            "NVIDIA GeForce RTX 5060 Laptop GPU",
            "NVIDIA GeForce RTX 5070 Ti",
            "NVIDIA GeForce RTX 5080",
            "NVIDIA GeForce RTX 5090",
            "NVIDIA RTX PRO 6000 Blackwell Workstation Edition",
        ] {
            assert!(is_nvidia_blackwell_description(blackwell), "{blackwell}");
        }
        for other in [
            "NVIDIA GeForce RTX 4070 Ti SUPER",
            "NVIDIA GeForce RTX 4060 Ti",
            "NVIDIA GeForce RTX 3070 Ti",
            "Quadro RTX 5000",
            "NVIDIA RTX 5000 Ada Generation",
        ] {
            assert!(!is_nvidia_blackwell_description(other), "{other}");
        }
    }
}

fn release(flight: &Flight) {
    let mut all: Vec<(
        &std::sync::Arc<crate::shadow::Shadow>,
        std::borrow::Cow<'_, [(usize, usize)]>,
    )> = flight
        .back
        .iter()
        .map(|(shadow, ranges)| {
            (shadow, std::borrow::Cow::Borrowed(ranges.as_slice()))
        })
        .collect();
    for (shadow, ranges, _) in &flight.closed {
        match all.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
            Some((_, list)) => {
                let number = flight.number;
                merge_release_ranges(list, ranges, |range| {
                    crate::shadow::race(1, || {
                        format!("flight {number}: {range:x?} both written and closed, or closed twice")
                    });
                });
            }
            None => all.push((shadow, std::borrow::Cow::Borrowed(ranges.as_slice()))),
        }
    }
    for (shadow, ranges) in &all {
        shadow.copy_back_done(ranges);
    }
    #[cfg(feature = "diagnostics")]
    {
        let open: Vec<(&std::sync::Arc<crate::shadow::Shadow>, (usize, usize))> = all
            .iter()
            .flat_map(|(shadow, ranges)| ranges.iter().map(move |&range| (*shadow, range)))
            .filter(|(shadow, range)| !shadow.holds(*range))
            .collect();
        if open.is_empty() {
            return;
        }
        let line = line();
        for (shadow, range) in open {
            let held = line.line.iter().find_map(|item| match item {
                Late::Run(f)
                    if f.back.iter().any(|(s, r)| std::sync::Arc::ptr_eq(s, shadow) && r.contains(&range))
                        || f.closed.iter().any(|(s, r, _)| std::sync::Arc::ptr_eq(s, shadow) && r.contains(&range)) =>
                {
                    Some(f.number)
                }
                _ => None,
            });
            if let Some(later) = held {
                let number = flight.number;
                crate::shadow::race(0, || format!("flight {number} released {range:x?}, which flight {later} in the air declared"));
            }
        }
    }
}

struct Sent {
    number: u64,
    queue: usize,
    fence: u64,
    card: Option<CardPlan>,
    back: Vec<Declared>,
    closed: Vec<Closed>,
    backs: Vec<(usize, usize)>,
    writes: Vec<(usize, crate::queue::Written, usize, u64)>,
    touch: Option<FlightTouch>,
    layers: Vec<crate::cardzones::Layer>,
    sent_at: crate::cardzones::Sending,
}

struct Flight {
    number: u64,
    queue: usize,
    fence: u64,
    lists: Vec<crate::list::Detached>,
    order: Vec<usize>,
    card: Option<CardPlan>,
    back: Vec<Declared>,
    closed: Vec<Closed>,
    backs: Vec<(usize, usize)>,
    touch: Option<FlightTouch>,
    layers: Vec<crate::cardzones::Layer>,
    sent_at: crate::cardzones::Sending,
}

impl Flight {
    fn touch_ref(&self) -> Option<&Touch> {
        Some(self.touch.as_ref()?.get_or_build(|noted, from| {
            let runs: Vec<&HostList> = self.order.iter().map(|&i| self.lists[i].host()).collect();
            Touch::of(&runs, self.card.as_ref(), noted, from)
        }))
    }
}

enum FlightTouch {
    Ready(Box<Touch>),
    Pending {
        noted: PreludeNotes,
        from: u64,
        built: std::sync::OnceLock<Box<Touch>>,
    },
}

impl FlightTouch {
    fn get_or_build(&self, build: impl FnOnce(&PreludeNotes, u64) -> Touch) -> &Touch {
        match self {
            FlightTouch::Ready(t) => t,
            FlightTouch::Pending { noted, from, built } => built.get_or_init(|| Box::new(build(noted, *from))),
        }
    }
}

#[derive(Default)]
struct PreludeNotes {
    moves: Vec<usize>,
    read: Vec<usize>,
}

#[derive(Clone, Copy)]
struct TexUse {
    write: bool,
    bracket: bool,
}

#[derive(Default)]
struct Touch {
    textures: FastMap<usize, TexUse>,
    private: FastMap<usize, bool>,
    reads: FastMap<usize, Vec<(usize, usize)>>,
    writes: FastMap<usize, Vec<(usize, usize)>>,
    steps: FastMap<usize, Vec<(usize, usize)>>,
    held: FastSet<usize>,
    card: FastSet<usize>,
    fills: FastSet<usize>,
    from: u64,
    rt_read: bool,
    rt_write: bool,
}

impl Touch {
    fn of(runs: &[&HostList], card: Option<&CardPlan>, noted: &PreludeNotes, from: u64) -> Touch {
        use std::sync::Arc;
        let mut t = Touch { from, ..Touch::default() };
        let add = |to: &mut FastMap<usize, Vec<(usize, usize)>>, shadow: usize, from: usize, end: usize| {
            to.entry(shadow).or_default().push((from, end));
        };
        for list in runs {
            for (&key, &write) in list.private.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                *t.private.entry(key).or_insert(false) |= write;
            }
            t.rt_read |= list.rt_read.load(Ordering::Relaxed);
            t.rt_write |= list.rt_write.load(Ordering::Relaxed);
            for (&key, n) in list.named.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                t.textures.entry(key).or_insert(TexUse { write: false, bracket: false }).write |= n.write;
            }
            {
                let deferred = list.deferred();
                for step in &deferred.copies {
                    match step {
                        Step::Refresh(shadow, address, len, _) | Step::Exact(shadow, address, len, _) => {
                            add(&mut t.reads, Arc::as_ptr(shadow) as usize, *address, *address + *len)
                        }
                        Step::GpuWrite(shadow, address, len) => {
                            add(&mut t.writes, Arc::as_ptr(shadow) as usize, *address, *address + *len)
                        }
                        _ => {}
                    }
                }
                for &key in deferred.copies_held.keys() {
                    t.held.insert(key);
                }
            }
            for (shadow, address, len) in list.card_declared.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                add(&mut t.writes, Arc::as_ptr(shadow) as usize, *address, *address + *len);
            }
            for (shadow, address, len, from) in list.card_closed.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                add(&mut t.writes, Arc::as_ptr(shadow) as usize, *address, *address + *len);
                add(&mut t.steps, Arc::as_ptr(from) as usize, *address, *address + *len);
            }
            for &(shadow, from, end) in list.card_reads.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                add(&mut t.steps, shadow, from, end);
            }
        }
        for &key in &noted.moves {
            t.textures.entry(key).or_insert(TexUse { write: false, bracket: false }).bracket = true;
        }
        t.fills.extend(noted.read.iter().copied());
        if let Some(plan) = card {
            t.card.extend(plan.ranges.iter().map(|r| Arc::as_ptr(&r.shadow) as usize));
        }
        for ranges in t.reads.values_mut().chain(t.writes.values_mut()).chain(t.steps.values_mut()) {
            *ranges = crate::shadow::joined(std::mem::take(ranges));
        }
        t
    }

    fn names(&self, shadow: usize) -> bool {
        self.held.contains(&shadow)
            || self.reads.contains_key(&shadow)
            || self.writes.contains_key(&shadow)
            || self.steps.contains_key(&shadow)
            || self.card.contains(&shadow)
            || self.fills.contains(&shadow)
    }
}

#[derive(Default)]
struct Shared {
    order: bool,
    textures: bool,
    ranges: bool,
    held: bool,
}

fn meet(a: &Touch, b: &Touch) -> Shared {
    let mut s = Shared::default();
    for (k, u) in &a.textures {
        let Some(v) = b.textures.get(k) else { continue };
        if u.write || v.write {
            s.order = true;
            s.textures = true;
        } else if u.bracket || v.bracket {
            s.order = true;
        }
    }
    for (&k, &w) in &a.private {
        if let Some(&other) = b.private.get(&k)
            && (w || other)
        {
            s.order = true;
        }
    }
    for (x, y) in [(a, b), (b, a)] {
        for (k, w) in &x.writes {
            if y.reads.get(k).is_some_and(|r| ranges_meet(r, w))
                || y.writes.contains_key(k)
            {
                s.order = true;
                s.ranges = true;
            }
            if y.steps.get(k).is_some_and(|r| ranges_meet(r, w)) || y.card.contains(k) || y.fills.contains(k) {
                s.order = true;
            }
        }
        if x.fills.iter().any(|k| y.card.contains(k)) {
            s.order = true;
        }
    }
    if !a.card.is_empty() && !b.card.is_empty() {
        s.order = true;
    }
    if (a.rt_write && (b.rt_read || b.rt_write)) || (b.rt_write && a.rt_read) {
        s.order = true;
    }
    s.held = a.held.iter().any(|k| b.names(*k)) || b.held.iter().any(|k| a.names(*k));
    s
}

#[cfg(test)]
mod async_compute_tests {
    use super::*;

    #[test]
    fn private_resources_meet_across_the_queues() {
        let (mut a, mut b) = (Touch::default(), Touch::default());
        a.private.insert(0x2000, false);
        b.private.insert(0x2000, false);
        assert!(!meet(&a, &b).order, "two reads meet nothing");
        a.private.insert(0x3000, true);
        b.private.insert(0x3000, false);
        let s = meet(&a, &b);
        assert!(s.order && !s.textures, "a write meets a read");
        let (mut a, mut b) = (Touch::default(), Touch::default());
        a.private.insert(0x4000, true);
        b.private.insert(0x4000, true);
        assert!(meet(&a, &b).order, "two writes meet");
        let (mut a, mut b) = (Touch::default(), Touch::default());
        a.textures.insert(0x5000, TexUse { write: true, bracket: false });
        b.private.insert(0x5000, true);
        assert!(!meet(&a, &b).order, "a title texture is not a private resource");
    }

    #[test]
    fn disjoint_writers_meet_on_both_queue_configurations() {
        let (mut a, mut b) = (Touch::default(), Touch::default());
        a.writes.insert(7, vec![(0, 64)]);
        b.writes.insert(7, vec![(128, 192)]);
        let s = meet(&a, &b);
        assert!(s.order && s.ranges);
        b.writes.clear();
        b.reads.insert(7, vec![(128, 192)]);
        assert!(!meet(&a, &b).order, "a read of other bytes");
        b.reads.insert(7, vec![(32, 40)]);
        assert!(meet(&a, &b).order, "a read of the bytes written");
    }

    #[test]
    fn meet_orders_cross_queue_rt_writes_without_serializing_non_rt_work() {
        let none = Touch::default();
        let read = Touch { rt_read: true, ..Touch::default() };
        let write = Touch { rt_write: true, ..Touch::default() };
        let both = Touch { rt_read: true, rt_write: true, ..Touch::default() };

        assert!(meet(&write, &read).order);
        assert!(meet(&read, &write).order);
        assert!(meet(&write, &write).order);
        assert!(meet(&both, &read).order);
        assert!(meet(&read, &both).order);

        assert!(!meet(&read, &read).order);
        assert!(!meet(&write, &none).order);
        assert!(!meet(&none, &write).order);
        assert!(!meet(&read, &none).order);
        assert!(!meet(&none, &none).order);
    }

    #[test]
    fn textures_of_the_layers_move_on_a_compute_list_only_between_its_states() {
        const NPSR: u32 = 0x40;
        const PSR: u32 = 0x80;
        const UAV: u32 = 0x8;
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        assert!(takes_states(false, NPSR | PSR | COPY_SOURCE, COPY_DEST));
        assert!(!takes_states(true, NPSR | PSR | COPY_SOURCE, COPY_DEST));
        assert!(takes_states(true, 0, NPSR));
        assert!(takes_states(true, UAV, COPY_SOURCE));
        assert_eq!(use_on(true, NPSR | PSR), NPSR);
        assert_eq!(use_on(false, NPSR | PSR), NPSR | PSR);
        assert_eq!(use_on(true, PSR), 0);
        assert_eq!(own_to(NPSR | PSR | COPY_SOURCE, NPSR), NPSR | PSR | COPY_SOURCE);
        assert_eq!(own_to(NPSR | PSR, UAV), UAV);
        for read in [NPSR, PSR, NPSR | PSR, COPY_SOURCE, 0] {
            assert_eq!(own_to(0, read), 0, "{read:#x}");
        }
        assert_eq!(own_to(0, COPY_DEST), COPY_DEST);
        assert_eq!(own_to(UAV, COPY_SOURCE), COPY_SOURCE);
    }
}

fn untold(t: &Touch, newest: &Touch) -> u32 {
    t.textures.iter().filter(|(k, u)| u.bracket && !u.write && !newest.textures.contains_key(*k)).count() as u32
}

fn bracketed(t: &Touch, f: &Touch, floor: u64) -> u32 {
    let into = floor > f.from;
    f.textures.iter().filter(|(k, u)| u.bracket && (into || !u.write) && !t.textures.contains_key(*k)).count() as u32
}

fn across(
    queue: usize,
    t: &Touch,
    flights: &[(u64, Option<&Touch>)],
    waited: u64,
    floor: u64,
) -> (u64, Option<(u64, [u32; 2])>) {
    let mut shared = 0;
    let mut pairs = [0u64; 3];
    let (mut latest, mut found) = (0, [0u32; 2]);
    for &(fence, other) in flights {
        let Some(other) = other else {
            shared = fence;
            continue;
        };
        let s = meet(t, other);
        if s.order {
            shared = fence;
        }
        for (n, on) in pairs.iter_mut().zip([s.textures, s.ranges, s.held]) {
            *n += u64::from(on);
        }
        if fence > waited {
            let n = bracketed(t, other, floor);
            if n > 0 {
                latest = fence;
                found[1] += n;
            }
        }
    }
    crate::queues::unordered(queue, pairs);
    if let Some(&(fence, Some(newest))) = flights.last()
        && fence > waited
    {
        let n = untold(t, newest);
        if n > 0 {
            latest = fence;
            found[0] = n;
        }
    }
    (shared, (latest > 0).then_some((latest, found)))
}

fn ranges_meet(ranges: &[(usize, usize)], other: &[(usize, usize)]) -> bool {
    other.iter().any(|&(from, to)| touches(ranges, from, to))
}

#[allow(clippy::large_enum_variant)]
enum Late {
    Run(Flight),
    Write(usize, crate::queue::Written, usize, u64),
    Signal(crate::fence::FenceRef, u64),
}

struct Line {
    line: Vec<Late>,
    written: Vec<(usize, usize)>,
    by_copy: Vec<(usize, usize, usize)>,
    lists: usize,
    settling: bool,
    poke: bool,
    landed: Vec<(std::time::Instant, Vec<crate::list::Detached>, Vec<usize>)>,
    in_hand: Vec<(usize, crate::queue::Written, usize)>,
}

unsafe impl Send for Line {}

impl Line {
    const fn new() -> Self {
        Self {
            line: Vec::new(),
            written: Vec::new(),
            by_copy: Vec::new(),
            lists: 0,
            settling: false,
            poke: false,
            landed: Vec::new(),
            in_hand: Vec::new(),
        }
    }

    fn push_signal(&mut self, fence: crate::object::This, value: u64) -> bool {
        if self.line.is_empty() && !self.settling {
            return false;
        }
        self.line.push(Late::Signal(crate::fence::FenceRef::retain(fence), value));
        true
    }
}

fn settle_late_signal(fence: crate::fence::FenceRef, value: u64) {
    crate::fence::set(fence.as_this(), value);
}

static LINE: Mutex<Line> = Mutex::new(Line::new());
static LINE_MOVED: std::sync::Condvar = std::sync::Condvar::new();

fn line() -> std::sync::MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

const WHY_SYNC: usize = 2;
const WHY_VALUE: usize = 4;
const WHY_STALE: usize = 5;
const WHY_READ: usize = 6;
const WHY_RUN: usize = 7;
const WHY_MOST: usize = 8;
const WHY_FENCE: usize = 10;
const WHY_PRESENT: usize = 3;

static LATE_STATS: [std::sync::atomic::AtomicU64; 18] = [const { std::sync::atomic::AtomicU64::new(0) }; 18];

static LATE_WAITED: [std::sync::atomic::AtomicU64; 11] = [const { std::sync::atomic::AtomicU64::new(0) }; 11];

#[cfg(feature = "diagnostics")]
static READ_SETTLES: [std::sync::atomic::AtomicU64; 10] = [const { std::sync::atomic::AtomicU64::new(0) }; 10];

#[cfg(feature = "diagnostics")]
static READ_FIRST: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

#[cfg(feature = "diagnostics")]
fn read_first(step: &Step, written: &[(usize, usize)], by_copy: &[(usize, usize, usize)]) {
    let (kind, from, len) = match step {
        &Step::Fill(_, src, len, _) => {
            let only = crate::shadow::find(src as u64, len as u64).is_some_and(|c| {
                let owner = std::sync::Arc::as_ptr(&c) as usize;
                by_copy.iter().filter(|&&(_, a, b)| a < src + len && src < b).all(|&(o, _, _)| o == owner)
            });
            (if only { 0 } else { 1 }, src, len)
        }
        &Step::Copy(_, src, len, _) => (2, src, len),
        &Step::HostRead(src, len, _) => (3, src, len),
        &Step::Refresh(_, at, len, _) => (4, at, len),
        &Step::Exact(_, at, len, _) => (4, at, len),
        _ => (5, 0, 0),
    };
    READ_FIRST[kind].fetch_add(1, Ordering::Relaxed);
    READ_FIRST[6].fetch_add(len as u64, Ordering::Relaxed);
    let met: usize = written.iter().filter(|r| r.0 < from + len && from < r.1).map(|r| r.1 - r.0).sum();
    READ_FIRST[7].fetch_add(met as u64, Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
struct ReadSettle {
    started: std::time::Instant,
    fetching: u64,
}

#[cfg(feature = "diagnostics")]
impl ReadSettle {
    fn flying() -> u64 {
        line().line.iter().filter(|l| matches!(l, Late::Run(_))).count() as u64
    }

    fn begin(runs: &[&HostList]) -> Self {
        READ_SETTLES[1].fetch_add(Self::flying(), Ordering::Relaxed);
        let (written, by_copy) = {
            let line = line();
            (line.written.clone(), line.by_copy.clone())
        };
        let (mut before, mut total) = (None, 0u64);
        for list in runs {
            for step in &list.deferred().copies {
                if before.is_none() && blocked_by_steps(&written, &by_copy, std::iter::once(step)).is_some() {
                    before = Some(total);
                    read_first(step, &written, &by_copy);
                }
                total += 1;
            }
        }
        READ_SETTLES[8].fetch_add(before.unwrap_or(total), Ordering::Relaxed);
        READ_SETTLES[9].fetch_add(total, Ordering::Relaxed);
        ReadSettle {
            started: std::time::Instant::now(),
            fetching: RELAY_STATS[3].load(Ordering::Relaxed),
        }
    }

    fn end(self) {
        let left = Self::flying();
        READ_SETTLES[0].fetch_add(1, Ordering::Relaxed);
        READ_SETTLES[2].fetch_add(left, Ordering::Relaxed);
        READ_SETTLES[3].fetch_add(self.started.elapsed().as_micros() as u64, Ordering::Relaxed);
        READ_SETTLES[4].fetch_add(RELAY_STATS[3].load(Ordering::Relaxed).saturating_sub(self.fetching), Ordering::Relaxed);
        READ_SETTLES[5].fetch_add(u64::from(left == 0), Ordering::Relaxed);
    }
}

const SWEEP_SETTLE_MS: u64 = 5000;

#[allow(clippy::type_complexity)]
static IN_AIR: std::sync::RwLock<(Vec<(usize, usize)>, Vec<(usize, usize, usize)>)> =
    std::sync::RwLock::new((Vec::new(), Vec::new()));

static IN_AIR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static IN_AIR_MIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);
static IN_AIR_MAX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[inline]
fn in_air_disjoint(from: usize, to: usize) -> bool {
    let s1 = IN_AIR_SEQ.load(Ordering::Acquire);
    if s1 & 1 != 0 {
        return false;
    }
    let min = IN_AIR_MIN.load(Ordering::Acquire);
    let max = IN_AIR_MAX.load(Ordering::Acquire);
    std::sync::atomic::fence(Ordering::Acquire);
    if IN_AIR_SEQ.load(Ordering::Acquire) != s1 {
        return false;
    }
    min >= max || to <= min || from >= max
}

fn in_air_changed(written: &[(usize, usize)], by_copy: &[(usize, usize, usize)]) {
    let mut now = IN_AIR.write().unwrap_or_else(|e| e.into_inner());
    let mut min = usize::MAX;
    let mut max = 0usize;
    for &(a, b) in written {
        if a < b {
            min = min.min(a);
            max = max.max(b);
        }
    }
    for &(_, a, b) in by_copy {
        if a < b {
            min = min.min(a);
            max = max.max(b);
        }
    }
    let seq = IN_AIR_SEQ.load(Ordering::Relaxed);
    IN_AIR_SEQ.store(seq.wrapping_add(1), Ordering::Relaxed);
    std::sync::atomic::fence(Ordering::Release);
    now.0.clear();
    now.0.extend_from_slice(written);
    now.1.clear();
    now.1.extend_from_slice(by_copy);
    IN_AIR_MIN.store(min, Ordering::Relaxed);
    IN_AIR_MAX.store(max, Ordering::Relaxed);
    IN_AIR_SEQ.store(seq.wrapping_add(2), Ordering::Release);
}

pub(crate) fn flights_write(from: usize, to: usize) -> bool {
    if in_air_disjoint(from, to) {
        return false;
    }
    touches(&IN_AIR.read().unwrap_or_else(|e| e.into_inner()).0, from, to)
}

pub(crate) fn flights_write_only(copy: &crate::shadow::Shadow, from: usize, to: usize) -> bool {
    if in_air_disjoint(from, to) {
        return true;
    }
    let owner = copy as *const crate::shadow::Shadow as usize;
    let now = IN_AIR.read().unwrap_or_else(|e| e.into_inner());
    now.1
        .iter()
        .filter(|&&(_, a, b)| a < to && from < b)
        .all(|&(o, _, _)| o == owner)
}

pub(crate) fn fill_late() -> bool {
    late()
}

static FILL_LATE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) static CONSTANTS_IN_PLACE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) static CARD_CONSTANTS: [std::sync::atomic::AtomicU64; 12] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 12];

pub(crate) fn copy_late() -> bool {
    late()
}

pub(crate) fn refresh_late() -> bool {
    late()
}

struct CardCopy {
    src: std::sync::Arc<crate::shadow::Shadow>,
    from: u64,
    dst: std::sync::Arc<crate::shadow::Shadow>,
    to: u64,
    len: u64,
}

enum Planned {
    Copy(
        std::sync::Arc<crate::shadow::Shadow>,
        std::sync::Arc<crate::shadow::Shadow>,
        usize,
        usize,
        Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    ),
    Refresh(Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>),
    Fill(std::sync::Arc<crate::shadow::Shadow>, ID3D12Resource, u64, u64, usize, usize, usize),
    Wait(usize, usize, usize),
}

thread_local! {
    static CARD_COPIES: std::cell::RefCell<Vec<CardCopy>> = const { std::cell::RefCell::new(Vec::new()) };
    static PLANNED: std::cell::RefCell<FastMap<usize, Planned>> =
        std::cell::RefCell::new(FastMap::default());
}

fn fill_waits<'a>(plan: impl Iterator<Item = &'a Planned>) -> Vec<Vec<(usize, usize)>> {
    let mut lists = Vec::new();
    for step in plan {
        if let &Planned::Wait(list, from, to) = step {
            if list >= lists.len() {
                lists.resize_with(list + 1, Vec::new);
            }
            lists[list].push((from, to));
        }
    }
    lists
}

#[test]
fn fill_waits_keep_disjoint_ranges_on_their_own_list() {
    assert!(fill_waits(std::iter::empty()).is_empty());
    let plan = [Planned::Wait(2, 4, 8), Planned::Wait(0, 1, 2), Planned::Wait(2, 12, 16)];
    assert_eq!(fill_waits(plan.iter()), vec![vec![(1, 2)], vec![], vec![(4, 8), (12, 16)]]);
}

fn planned(step: &Step) -> bool {
    PLANNED.with(|p| {
        let p = p.borrow();
        !p.is_empty() && p.contains_key(&(step as *const Step as usize))
    })
}

static CARD_ORDER: [std::sync::atomic::AtomicU64; 10] = [const { std::sync::atomic::AtomicU64::new(0) }; 10];

static RECHECK: [std::sync::atomic::AtomicU64; 9] = [const { std::sync::atomic::AtomicU64::new(0) }; 9];

fn clone_step_shadow(runs: &[&HostList], list: usize, step_idx: usize) -> Option<std::sync::Arc<crate::shadow::Shadow>> {
    let deferred = runs.get(list)?.deferred();
    match deferred.copies.get(step_idx)? {
        Step::Refresh(shadow, ..) | Step::Exact(shadow, ..) | Step::GpuWrite(shadow, ..) => Some(shadow.clone()),
        _ => None,
    }
}

fn plan_card_order(runs: &[&HostList]) {
    let _zone = leila_tracy::zone!("plan_card_order");
    use std::sync::Arc;
    PLANNED.with(|p| p.borrow_mut().clear());
    CARD_COPIES.with(|c| c.borrow_mut().clear());
    if !(copy_late() || refresh_late() || fill_late()) {
        return;
    }
    let card = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    let (written, by_copy, owners) = {
        let line = line();
        if line.written.is_empty() {
            return;
        }
        let mut owners: Vec<(usize, Arc<crate::shadow::Shadow>)> = Vec::new();
        for item in &line.line {
            if let Late::Run(flight) = item {
                for shadow in flight.back.iter().map(|(s, _)| s).chain(flight.closed.iter().map(|(_, _, from)| from)) {
                    let key = Arc::as_ptr(shadow) as usize;
                    if !owners.iter().any(|o| o.0 == key) {
                        owners.push((key, shadow.clone()));
                    }
                }
            }
        }
        (line.written.clone(), line.by_copy.clone(), owners)
    };
    let any_written = |from: usize, to: usize| touches(&written, from, to);
    struct Item {
        list: usize,
        step_idx: usize,
        at: usize,
        kind: u8,
        from: usize,
        to: usize,
        src: usize,
        shadow_ptr: usize,
    }
    let mut items: Vec<Item> = Vec::new();
    for (i, list) in runs.iter().enumerate() {
        for (step_idx, step) in list.deferred().copies.iter().enumerate() {
            let at = step as *const Step as usize;
            let item = |kind, from, len, src, shadow_ptr| Item {
                list: i,
                step_idx,
                at,
                kind,
                from,
                to: from + len,
                src,
                shadow_ptr,
            };
            items.push(match step {
                &Step::Copy(dst, src, len, _) => item(0, dst, len, src, 0),
                &Step::Fill(dst, src, len, _) => item(1, src, len, dst, 0),
                Step::Refresh(shadow, address, len, _) => item(2, *address, *len, 0, Arc::as_ptr(shadow) as usize),
                Step::Exact(shadow, address, len, _) => item(3, *address, *len, 0, Arc::as_ptr(shadow) as usize),
                &Step::HostRead(src, len, _) => item(3, src, len, 0, 0),
                Step::GpuWrite(shadow, address, len) => item(4, *address, *len, 0, Arc::as_ptr(shadow) as usize),
                Step::Run(_) => item(5, 0, 0, 0, 0),
                Step::Host(_) => continue,
            });
        }
    }
    let mut gpu_writes: FastMap<usize, Vec<(usize, usize, usize)>> = FastMap::default();
    for t in items.iter().filter(|t| t.kind == 4 && t.shadow_ptr != 0) {
        gpu_writes.entry(t.shadow_ptr).or_default().push((t.list, t.from, t.to));
    }
    let shaders_write = |copy: usize, before_list: usize, from: usize, to: usize| {
        gpu_writes.get(&copy).is_some_and(|w| w.iter().any(|&(l, a, b)| l < before_list && a < to && from < b))
    };
    if items.iter().any(|t| t.kind == 5) {
        return;
    }
    if fill_late() {
        let met = items.iter().filter(|t| t.kind == 1 && any_written(t.from, t.to)).count();
        FILL_LATE[3].fetch_add(met as u64, Ordering::Relaxed);
    }
    let one_owner = |from: usize, to: usize| -> Option<usize> {
        let mut owners = by_copy.iter().filter(|&&(_, a, b)| a < to && from < b).map(|&(o, _, _)| o);
        let first = owners.next()?;
        owners.all(|o| o == first).then_some(first)
    };
    let usable = |c: &crate::shadow::Shadow, from: usize, len: usize| {
        !c.writes_stay() && c.offset_in(from as u64).is_some() && c.left(from as u64) >= len as u64
    };
    let key = |c: &Arc<crate::shadow::Shadow>| Arc::as_ptr(c) as usize;
    let mut plan: FastMap<usize, Planned> = PLANNED.with(|p| std::mem::take(&mut *p.borrow_mut()));
    let mut reads: Vec<usize> = Vec::new();
    let mut writes: Vec<usize> = Vec::new();
    fn take(reads: &mut Vec<usize>, writes: &mut Vec<usize>, from: &[usize], to: usize) -> bool {
        if from.iter().any(|f| writes.contains(f) || *f == to) || reads.contains(&to) {
            return false;
        }
        reads.extend(from.iter().copied());
        writes.push(to);
        true
    }
    for (n, t) in items.iter().enumerate() {
        match t.kind {
            1 if fill_late() => {
                let (src, len, dst) = (t.from, t.to - t.from, t.src);
                if !any_written(src, src + len) {
                    continue;
                }
                if let Some(owner) = one_owner(src, src + len)
                    && let Some(shadow) = crate::shadow::find(src as u64, len as u64)
                    && key(&shadow) == owner
                    && usable(&shadow, src, len)
                    && let Some(from) = shadow.offset_in(src as u64)
                    && let Some((chunk, at)) = runs[t.list].fill_chunk(dst, len)
                    && !shaders_write(owner, t.list, src, src + len)
                {
                    plan.insert(t.at, Planned::Fill(shadow, chunk, at, from, t.list, src, src + len));
                } else {
                    plan.insert(t.at, Planned::Wait(t.list, src, src + len));
                }
            }
            0 if copy_late() && card => {
                let (dst, src, len) = (t.from, t.src, t.to - t.from);
                if !any_written(src, src + len) && !any_written(dst, dst + len) {
                    continue;
                }
                let why: Result<Planned, &str> = (|| {
                    if touches(&written, dst, dst + len) {
                        return Err("flights write its destination");
                    }
                    let source = crate::shadow::find(src as u64, len as u64).ok_or("no host copy of its source")?;
                    let dest = crate::shadow::find(dst as u64, len as u64).ok_or("no host copy of its destination")?;
                    if !usable(&source, src, len) || !usable(&dest, dst, len) || key(&source) == key(&dest) {
                        return Err("the fed heap's copy, too short, or the same copy");
                    }
                    if by_copy.iter().any(|&(o, a, b)| a < src + len && src < b && o != key(&source)) {
                        return Err("another copy's shaders write its source");
                    }
                    let mut extra: Vec<(Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
                    for (m, u) in items.iter().enumerate() {
                        if m == n {
                            continue;
                        }
                        if m > n && u.kind == 0 && u.src < dst + len && dst < u.src + (u.to - u.from) {
                            return Err("another title buffer copy after it reads its destination");
                        }
                        if !(u.from < dst + len && dst < u.to) {
                            continue;
                        }
                        match (u.kind, u.shadow_ptr) {
                            (2 | 4, c_ptr) if c_ptr != 0 && c_ptr == key(&dest) => {}
                            (1, _) if m < n && !(fill_late() && any_written(u.from, u.to)) => {}
                            (2 | 3, _) if m < n => {}
                            (2, c_ptr) if c_ptr != 0 => {
                                if c_ptr == key(&source) {
                                    return Err("its source's copy holds its destination's bytes");
                                }
                                if extra.iter().any(|e| key(&e.0) == c_ptr) {
                                    continue;
                                }
                                let Some(c) = clone_step_shadow(runs, u.list, u.step_idx) else {
                                    return Err("another step of the submission touches its destination");
                                };
                                let (start, n) = c.span();
                                let (a, b) = (dst.max(start as usize), (dst + len).min((start + n) as usize));
                                if a >= b || !usable(&c, a, b - a) {
                                    return Err("another copy over its destination is the fed heap's, or too short");
                                }
                                extra.push((c, a, b));
                            }
                            (4, _) => return Err("another copy's shaders write its destination in this submission"),
                            (0, _) => return Err("another title buffer copy writes its destination"),
                            (1, _) => return Err("a fill after it reads its destination"),
                            (3, _) => return Err("a texture, a read on the CPU or an exact refresh after it reads its destination"),
                            _ => return Err("another step of the submission touches its destination"),
                        }
                    }
                    let tos: Vec<usize> = std::iter::once(key(&dest)).chain(extra.iter().map(|e| key(&e.0))).collect();
                    if tos.iter().any(|&to| to == key(&source) || reads.contains(&to)) || writes.contains(&key(&source)) {
                        return Err("its copies meet another card copy of the list");
                    }
                    for &to in &tos {
                        take(&mut reads, &mut writes, &[key(&source)], to);
                    }
                    Ok(Planned::Copy(source, dest, src, len, extra))
                })();
                #[cfg(feature = "diagnostics")]
                say_blocked_copy(runs[t.list], dst, src, len, &by_copy, why.as_ref().err().copied());
                match why {
                    Ok(p) => {
                        plan.insert(t.at, p);
                    }
                    Err(_) => {
                        CARD_ORDER[2].fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            2 if refresh_late() && card => {
                if t.shadow_ptr == 0 {
                    continue;
                }
                let (from, to) = (t.from, t.to);
                let mine = t.shadow_ptr;
                if !touches_other(&written, &by_copy, mine, from, to) {
                    continue;
                }
                let Some(copy) = clone_step_shadow(runs, t.list, t.step_idx) else {
                    continue;
                };
                let why: Result<Planned, &str> = (|| {
                    let mut pieces = Vec::new();
                    let mut sources = Vec::new();
                    for &(o, a, b) in by_copy.iter().filter(|&&(o, a, b)| o != mine && a < to && from < b) {
                        let (a, b) = (a.max(from), b.min(to));
                        if o == 0 {
                            return Err("a read-back writes those bytes");
                        }
                        if by_copy.iter().any(|&(p, c, d)| p != o && c < b && a < d) {
                            return Err("two copies' shaders write the same bytes");
                        }
                        let source = owners.iter().find(|w| w.0 == o).map(|w| w.1.clone()).ok_or("the writing flight is being landed")?;
                        if !usable(&source, a, b - a) || !usable(&copy, a, b - a) {
                            return Err("the fed heap's copy, or too short");
                        }
                        if shaders_write(mine, usize::MAX, a, b) {
                            return Err("its own shaders write those bytes in this submission");
                        }
                        sources.push(o);
                        pieces.push((source, a, b));
                    }
                    if !take(&mut reads, &mut writes, &sources, mine) {
                        return Err("its copies meet another card copy of the list");
                    }
                    Ok(Planned::Refresh(pieces))
                })();
                #[cfg(feature = "diagnostics")]
                say_blocked_refresh(&copy, from, to, &by_copy, why.as_ref().err().copied());
                match why {
                    Ok(p) => {
                        plan.insert(t.at, p);
                    }
                    Err(_) => {
                        CARD_ORDER[5].fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            _ => {}
        }
    }
    PLANNED.with(|p| *p.borrow_mut() = plan);
}

fn recheck_plan() -> bool {
    let stale = |w: &crate::shadow::Shadow, a: usize, n: usize, kind: usize| -> bool {
        let Some(why) = w.stale_why(a, n) else {
            return false;
        };
        RECHECK[kind * 3 + why].fetch_add(1, Ordering::Relaxed);
        true
    };
    PLANNED.with(|p| {
        let mut p = p.borrow_mut();
        let before = p.len();
        let mut waits = Vec::new();
        p.retain(|at, planned| match planned {
            Planned::Copy(source, _, src, len, _) => !stale(source, *src, *len, 0),
            &mut Planned::Fill(ref shadow, _, _, _, list, from, to) => {
                if stale(shadow, from, to - from, 2) {
                    waits.push((*at, Planned::Wait(list, from, to)));
                    return false;
                }
                true
            }
            Planned::Refresh(pieces) => !pieces.iter().fold(false, |any, (w, a, b)| stale(w, *a, b - a, 1) || any),
            Planned::Wait(..) => true,
        });
        let dropped = before - p.len();
        CARD_ORDER[6].fetch_add(dropped as u64, Ordering::Relaxed);
        p.extend(waits);
        before > p.len()
    })
}

#[cfg(feature = "diagnostics")]
fn say_blocked_copy(list: &HostList, dst: usize, src: usize, len: usize, by_copy: &[(usize, usize, usize)], why: Option<&str>) {
    static SAID: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.len() >= 24 || said.contains(&(dst, src, len)) {
            return;
        }
        said.push((dst, src, len));
    }
    let span = |at: usize| crate::shadow::find(at as u64, len as u64).map(|c| {
        let (a, n) = c.span();
        format!("{a:#x}+{n:#x}{}", if c.carded() { " on the card" } else { "" })
    });
    let met: Vec<String> = by_copy
        .iter()
        .filter(|&&(_, a, b)| a < src + len && src < b || a < dst + len && dst < b)
        .map(|&(o, a, b)| format!("{a:#x}..{b:#x} by {o:#x}"))
        .collect();
    let pipelines: Vec<String> = list.pipeline_names().into_iter().take(4).collect();
    tracing::debug!(
        dst = format_args!("{dst:#x}"),
        src = format_args!("{src:#x}"),
        len,
        source = ?span(src),
        destination = ?span(dst),
        met = ?met,
        pipelines = ?pipelines,
        on_card = why.is_none(),
        why_not = why.unwrap_or(""),
        "settles: a title buffer copy reads or writes bytes flights' shaders write (the first 24)"
    );
}

#[cfg(feature = "diagnostics")]
fn say_blocked_refresh(copy: &crate::shadow::Shadow, from: usize, to: usize, by_copy: &[(usize, usize, usize)], why: Option<&str>) {
    static SAID: Mutex<Vec<(u64, usize, usize)>> = Mutex::new(Vec::new());
    let (start, n) = copy.span();
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.len() >= 24 || said.contains(&(start, from, to)) {
            return;
        }
        said.push((start, from, to));
    }
    let met: Vec<String> = by_copy
        .iter()
        .filter(|&&(_, a, b)| a < to && from < b)
        .map(|&(o, a, b)| format!("{a:#x}..{b:#x} by {o:#x}"))
        .collect();
    tracing::debug!(
        copy = format_args!("{start:#x}+{n:#x}{}", if copy.carded() { " on the card" } else { "" }),
        id = format_args!("{:#x}", copy as *const _ as usize),
        range = format_args!("{from:#x}..{to:#x}"),
        met = ?met,
        on_card = why.is_none(),
        why_not = why.unwrap_or(""),
        "settles: a refresh meets bytes another copy's shaders write (the first 24)"
    );
}

fn touches(ranges: &[(usize, usize)], from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    let at = ranges.partition_point(|r| r.1 <= from);
    ranges.get(at).is_some_and(|r| r.0 < to)
}

fn touches_other(
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
    copy: usize,
    from: usize,
    to: usize,
) -> bool {
    touches(written, from, to)
        && by_copy
            .iter()
            .any(|&(owner, a, b)| owner != copy && a < to && b > from)
}

fn join_ranges(ranges: &mut Vec<(usize, usize)>, more: impl IntoIterator<Item = (usize, usize)>) {
    let n = ranges.len();
    ranges.extend(more.into_iter().filter(|r| r.0 < r.1));
    if ranges.len() == n {
        return;
    }
    ranges.sort_unstable();
    ranges.dedup_by(|next, last| {
        if next.0 > last.1 {
            return false;
        }
        last.1 = last.1.max(next.1);
        true
    });
}

fn join_copy_ranges(
    ranges: &mut Vec<(usize, usize, usize)>,
    more: impl IntoIterator<Item = (usize, usize, usize)>,
) {
    let n = ranges.len();
    ranges.extend(more.into_iter().filter(|r| r.1 < r.2));
    if ranges.len() != n {
        compact_copy_ranges(ranges);
    }
}

fn compact_copy_ranges(ranges: &mut Vec<(usize, usize, usize)>) {
    ranges.sort_unstable();
    ranges.dedup_by(|next, last| {
        if next.0 != last.0 || next.1 > last.2 {
            return false;
        }
        last.2 = last.2.max(next.2);
        true
    });
}

#[test]
fn flight_ranges_reuse_storage_and_keep_readbacks_and_owners_distinct() {
    let mut all = Vec::with_capacity(16);
    let mut owned = Vec::with_capacity(16);
    let storage = (all.as_ptr(), owned.as_ptr());
    for more in [
        &[(1, 50, 60), (1, 10, 30), (0, 20, 45), (2, 60, 70)][..],
        &[(1, 20, 21), (1, 30, 50), (2, 62, 70), (2, 90, 100)],
        &[(3, 70, 70), (0, 80, 77)],
        &[],
    ] {
        join_ranges(&mut all, more.iter().map(|&(_, a, b)| (a, b)));
        join_copy_ranges(&mut owned, more.iter().copied());
    }
    assert_eq!(all, [(10, 70), (90, 100)]);
    assert_eq!(owned, [(0, 20, 45), (1, 10, 60), (2, 60, 70), (2, 90, 100)]);
    assert_eq!(storage, (all.as_ptr(), owned.as_ptr()));
    assert!(touches_other(&all, &owned, 1, 44, 45));
    assert!(!touches_other(&all, &owned, 1, 45, 60));
}

fn flying() -> bool {
    if !late() {
        return false;
    }
    let line = line();
    line.settling || line.line.iter().any(|l| matches!(l, Late::Run(_)))
}

fn late_blocked(runs: &[&HostList]) -> Option<usize> {
    let _zone = leila_tracy::zone!("late_blocked");
    let (written, by_copy) = {
        let line = line();
        if line.written.is_empty() {
            return None;
        }
        (line.written.clone(), line.by_copy.clone())
    };
    blocked_by(&written, &by_copy, runs, true)
}

fn blocked_by_steps<'a>(
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
    steps: impl IntoIterator<Item = &'a Step>,
) -> Option<(usize, Option<usize>)> {
    if written.is_empty() {
        return None;
    }
    let any_written = |from: usize, to: usize| touches(written, from, to);
    let mut read_stat: Option<Option<usize>> = None;
    for step in steps {
        match step {
            &Step::Copy(dst, src, len, _) => {
                if planned(step) {
                    continue;
                }
                if read_stat.is_none() && (any_written(src, src + len) || any_written(dst, dst + len)) {
                    read_stat = Some(Some(15));
                }
            }
            &Step::Fill(_, src, len, _) => {
                if read_stat.is_none() && !planned(step) && any_written(src, src + len) {
                    read_stat = Some(Some(16));
                }
            }
            &Step::HostRead(src, len, _) => {
                if read_stat.is_none() && any_written(src, src + len) {
                    read_stat = Some(Some(16));
                }
            }
            Step::Refresh(shadow, address, len, _) => {
                if read_stat.is_none() && !planned(step) {
                    let (from, to) = (*address, *address + *len);
                    let copy = std::sync::Arc::as_ptr(shadow) as usize;
                    if touches_other(written, by_copy, copy, from, to) {
                        read_stat = Some(Some(17));
                    }
                }
            }
            Step::Exact(shadow, address, len, _) => {
                if read_stat.is_none() {
                    let (from, to) = (*address, *address + *len);
                    let copy = std::sync::Arc::as_ptr(shadow) as usize;
                    if touches_other(written, by_copy, copy, from, to) {
                        read_stat = Some(Some(17));
                    }
                }
            }
            Step::Run(_) => return Some((WHY_RUN, None)),
            Step::GpuWrite(..) | Step::Host(_) => {}
        }
    }
    read_stat.map(|stat| (WHY_READ, stat))
}

fn blocked_by(
    written: &[(usize, usize)],
    by_copy: &[(usize, usize, usize)],
    runs: &[&HostList],
    count: bool,
) -> Option<usize> {
    if written.is_empty() {
        return None;
    }
    let mut read_stat: Option<Option<usize>> = None;
    for list in runs {
        let deferred = list.deferred();
        if let Some((why, stat)) = blocked_by_steps(written, by_copy, &deferred.copies) {
            if why == WHY_RUN {
                return Some(WHY_RUN);
            }
            if read_stat.is_none() {
                read_stat = Some(stat);
            }
        }
    }
    if let Some(stat) = read_stat {
        if count
            && let Some(slot) = stat
        {
            LATE_STATS[slot].fetch_add(1, Ordering::Relaxed);
        }
        return Some(WHY_READ);
    }
    None
}

fn stale_under_flights(runs: &[&HostList]) -> bool {
    use std::sync::Arc;
    let mut spans: Vec<(Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    for list in runs {
        for step in &list.deferred().copies {
            let refreshed = match step {
                Step::Refresh(shadow, address, len, _) => Some((shadow, address, len)),
                Step::Exact(shadow, address, len, _) => Some((shadow, address, len)),
                _ => None,
            };
            if let Some((shadow, address, len)) = refreshed
                && shadow.writes_pending()
            {
                match spans.iter_mut().find(|s| Arc::ptr_eq(&s.0, shadow)) {
                    Some(s) => (s.1, s.2) = (s.1.min(*address), s.2.max(*address + *len)),
                    None => spans.push((shadow.clone(), *address, *address + *len)),
                }
            }
        }
    }
    let mut runs_left = 512;
    spans.iter().any(|(shadow, from, to)| shadow.merge_under_writes(*from, *to - *from, &mut runs_left))
}

pub(crate) fn late_signal(fence: crate::object::This, value: u64) -> bool {
    if !late() {
        return false;
    }
    let mut line = line();
    if !line.push_signal(fence, value) {
        return false;
    }
    LATE_STATS[14].fetch_add(1, Ordering::Relaxed);
    drop(line);
    LINE_MOVED.notify_one();
    RELAY_MOVED.notify_one();
    true
}

#[cfg(test)]
mod late_signal_tests {
    use super::{Late, Line, settle_late_signal};
    use crate::object::{self, S_OK, This};

    #[test]
    fn late_signal_retains_fence_until_settled_or_dropped() {
        let make_fence = |initial: u64| -> This {
            let mut out: This = std::ptr::null();
            assert_eq!(
                crate::fence::create(
                    std::ptr::null(),
                    initial,
                    0,
                    &crate::fence::FENCE_IIDS[0],
                    &mut out,
                ),
                S_OK
            );
            out
        };
        let release_com = |obj: This| -> u32 {
            let rel: extern "system" fn(This) -> u32 =
                unsafe { std::mem::transmute(*(*obj).table().add(2)) };
            rel(obj)
        };
        let refs = |obj: This| -> u32 {
            object::add_ref(obj);
            release_com(obj)
        };

        let mut line = Line::new();
        let f1 = make_fence(0);
        let f2 = make_fence(0);
        let f3 = make_fence(0);

        assert!(!line.push_signal(f1, 7));
        assert_eq!(refs(f1), 1);

        line.settling = true;
        assert!(line.push_signal(f1, 7));
        assert_eq!(refs(f1), 2);
        assert!(line.push_signal(f2, 9));
        assert_eq!(refs(f2), 2);

        assert_eq!(release_com(f1), 1);
        assert_eq!(crate::fence::value(f1), 0);

        for item in line.line.drain(..) {
            match item {
                Late::Signal(fence, value) => settle_late_signal(fence, value),
                _ => unreachable!("only Late::Signal items queued"),
            }
        }
        assert_eq!(crate::fence::value(f2), 9);
        assert_eq!(refs(f2), 1);
        assert_eq!(release_com(f2), 0);

        assert!(line.push_signal(f3, 11));
        assert_eq!(refs(f3), 2);
        line.line.clear();
        assert_eq!(refs(f3), 1);
        assert_eq!(release_com(f3), 0);
    }
}

pub(crate) fn late_met(wait: &crate::list::ValueWait) -> Option<[u64; 2]> {
    let (address, bytes) = wait.place();
    {
        let line = line();
        if line.line.is_empty() && line.in_hand.is_empty() {
            return None;
        }
        let mut unsure = touches(&line.written, address, address + bytes);
        let mut flight = None;
        let writes = line.in_hand.iter().map(|(at, what, n)| (None, at, what, n)).chain(line.line.iter().filter_map(|item| match item {
            Late::Run(f) => {
                flight = Some((f.queue, f.fence));
                None
            }
            Late::Write(at, what, n, mark) => Some((flight.map(|(q, f)| (q, f, *mark)), at, what, n)),
            Late::Signal(..) => None,
        }));
        for (by, at, what, n) in writes {
            if *at >= address + bytes || address >= *at + *n {
                continue;
            }
            match what {
                crate::queue::Written::Value(v) if *at == address && *n >= bytes => {
                    if wait.holds_for(*v) {
                        LATE_STATS[13].fetch_add(1, Ordering::Relaxed);
                        let mut after = [0; 2];
                        if let Some((queue, fence, mark)) = by {
                            after[queue] = if mark == 0 { fence } else { mark.min(fence) };
                            crate::queues::met_at(mark != 0 && mark < fence);
                        }
                        return Some(after);
                    }
                }
                _ => unsure = true,
            }
        }
        if !unsure {
            return None;
        }
    }
    settle_now(WHY_VALUE);
    wait.met().then_some([0; 2])
}

pub(crate) fn settle_now(why: usize) {
    if !late() {
        return;
    }
    let Some(host) = host_if_initialized() else {
        return;
    };
    let locking = crate::submitzones::within(crate::submitzones::Kind::Lock);
    let mut submitted = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
    drop(locking);
    host.settle(&mut submitted, why);
}

pub(crate) fn settle_for_fence() {
    settle_now(WHY_FENCE);
}

pub(crate) fn settle_for_suspend() {
    settle_now(WHY_SYNC);
}

#[cfg(test)]
pub(crate) fn set_line_landing(landing: bool) {
    line().settling = landing;
    if !landing {
        LINE_LANDED.notify_all();
    }
}

static LAND_STATS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn lander() {
    frame_thread();
    loop {
        let landed = {
            let mut line = line();
            while line.landed.is_empty() {
                let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
            }
            std::mem::take(&mut line.landed)
        };
        let _zones = crate::submitzones::enter(crate::submitzones::Place::Land);
        for (at, lists, order) in landed {
            crate::list::recycle(lists, &order);
            LAND_STATS[1].fetch_max(at.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
    }
}

fn late_helper() {
    frame_thread();
    loop {
        {
            let mut line = line();
            while !line.poke {
                let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                line = LINE_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
            }
            line.poke = false;
        }
        let _zone = leila_tracy::zone!("queues looked at after a landing");
        crate::queue::release_held(false, crate::queue::Releaser::Helper);
    }
}

fn late_threads() {
    static HELPER: std::sync::Once = std::sync::Once::new();
    HELPER.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("leila-late-wait".into()).spawn(late_helper) {
            tracing::warn!(error = %e, "submissions: no thread to look at what queues hold once flights land");
        }
        if let Err(e) = std::thread::Builder::new().name("leila-land".into()).spawn(lander) {
            fail(format_args!("no thread to reset the lists of landed submissions: {e}"));
        }
        tracing::debug!("submissions: sent to the card without a wait for each, landed by a thread of their own");
        if let Err(e) = std::thread::Builder::new().name("leila-relay".into()).spawn(relay_worker) {
            fail(format_args!("no thread to land submissions sent ahead: {e}"));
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
    if line.line.iter().any(|item| matches!(item, Late::Run(f) if f.queue == crate::queues::COMPUTE)) {
        crate::queues::settled();
    }
    let was_working = working(false);
    let zone = crate::submitzones::within(crate::submitzones::Kind::Landings);
    let waiting = std::time::Instant::now();
    let noted = crate::stall::doing(crate::stall::Doing::LineWait, why as u64);
    while !done(&line) {
        line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    drop(noted);
    drop(line);
    drop(zone);
    stood(waiting);
    working(was_working);
    let us = waiting.elapsed().as_micros() as u64;
    LATE_STATS[12].fetch_add(us, Ordering::Relaxed);
    LATE_WAITED[why.min(10)].fetch_add(us, Ordering::Relaxed);
    SUBMISSION_US[1].fetch_add(us, Ordering::Relaxed);
}

struct RelayFetch {
    list: Prelude,
    fence: ID3D12Fence,
    event: HANDLE,
    sent: u64,
    buffer: Option<(ID3D12Resource, usize, u64)>,
}

fn relay_worker() {
    frame_thread();
    let Some(host) = host() else {
        return;
    };
    #[cfg(feature = "diagnostics")]
    crate::copystat::own_thread();
    crate::shadow::wide_behind();
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        fail(format_args!("no event for the thread that lands submissions sent ahead"));
    };
    let mut fetch: Option<RelayFetch> = None;
    loop {
        let next = {
            let mut line = line();
            loop {
                if line.line.is_empty() {
                    let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                    line = RELAY_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                let fences: Vec<Option<(usize, u64)>> = line
                    .line
                    .iter()
                    .map(|l| match l {
                        Late::Run(flight) => Some((flight.queue, flight.fence)),
                        _ => None,
                    })
                    .collect();
                let completed = host.fences.each_ref().map(|f| unsafe { f.GetCompletedValue() });
                let n = landable(&fences, completed);
                if n == 0 {
                    break Err(fences[0].unwrap_or((crate::queues::GRAPHICS, 0)));
                }
                line.settling = true;
                let items: Vec<Late> = line.line.drain(..n).collect();
                line.in_hand = items
                    .iter()
                    .filter_map(|l| match l {
                        Late::Write(at, what, bytes, _) => Some((*at, *what, *bytes)),
                        _ => None,
                    })
                    .collect();
                break Ok(items);
            }
        };
        match next {
            Ok(items) => {
                host.joined_if_short();
                host.relay_land(items, &mut fetch);
            }
            Err((queue, target)) => {
                host.joined_before_wait(queue, target);
                let waiting = std::time::Instant::now();
                let waited = unsafe {
                    host.fences[queue].SetEventOnCompletion(target, event).map(|()| {
                        wait_card(event, "the relay");
                    })
                };
                if waited.is_err() {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                RELAY_STATS[2].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
    }
}

fn relay_hand_back(back: &[Declared]) {
    let _zone = leila_tracy::zone!("relay: hand back what shaders wrote");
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
    if work.is_empty() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    let scanning = std::time::Instant::now();
    let found = crate::shadow::find_all(&work);
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::BackScanUs, scanning.elapsed().as_micros() as u64);
    let (mut now, mut title) = (Vec::new(), Vec::new());
    for ((shadow, from, to), found) in work.iter().zip(found) {
        let mut written = 0;
        for (at, n) in found {
            written += shadow.relay_merge(at, n, &mut now, &mut title);
        }
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::compared(*from, to - from, written);
        let _ = (from, to);
    }
}

fn late_line(frames: f64) {
    if !late() {
        return;
    }
    let s: Vec<f64> = LATE_STATS.iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::debug!(
        "submissions sent ahead per frame: {:.1} in {:.1} settles, {:.1} ms waiting for the card in them; \
         settled for: a synchronous submission or present {:.1}, a wait for a memory value {:.1}, \
         title memory changed under shader writes {:.1}, title memory read {:.1} (by a buffer copy {:.1}, a fill of upload memory {:.1}, \
         another copy {:.1}), a step of ours {:.1}, lists in the air {:.1}, \
         a blocking fence wait {:.1}, present pacing {:.1}; \
         {:.1} waits for memory values met by a flight's bottom-of-pipe write, {:.1} fence signals set behind flights",
        s[0],
        s[1],
        s[12] / 1000.0,
        s[WHY_SYNC],
        s[WHY_VALUE],
        s[WHY_STALE],
        s[WHY_READ],
        s[15],
        s[16],
        s[17],
        s[WHY_RUN],
        s[WHY_MOST],
        s[WHY_FENCE],
        s[WHY_PRESENT],
        s[13],
        s[14],
    );
    {
        let most = LAND_STATS[0].swap(0, Ordering::Relaxed);
        let longest = LAND_STATS[1].swap(0, Ordering::Relaxed) as f64 / 1000.0;
        let r = crate::queue::release_waited().map(|us| us as f64 / 1000.0 / frames);
        tracing::debug!(
            "landed lists: at most {most} waiting at once for their reset, {longest:.2} ms the longest from a landing to its reset; \
             waiting to look at what queues hold, per frame: the title's queue calls {:.2} ms, its presents {:.2}, \
             fence signals {:.2}, the thread that looks after a landing {:.2}, the memory value watcher {:.2}",
            r[0],
            r[1],
            r[2],
            r[3],
            r[4],
        );
    }
    {
        let w: Vec<f64> = LATE_WAITED.iter().map(|w| w.swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames).collect();
        let said = format!(
            "of the waiting for the card in settles, per frame, by what settled: a synchronous submission or present {:.1} ms, \
             a wait for a memory value {:.1}, title memory changed under shader writes {:.1}, \
             title memory read {:.1}, a step of ours {:.1}, lists in the air {:.1}, a blocking fence wait {:.1}, \
             present pacing {:.1}",
            w[WHY_SYNC],
            w[WHY_VALUE],
            w[WHY_STALE],
            w[WHY_READ],
            w[WHY_RUN],
            w[WHY_MOST],
            w[WHY_FENCE],
            w[WHY_PRESENT],
        );
        if crate::feed::clock_log() { tracing::info!("{said}") } else { tracing::debug!("{said}") }
    }
    #[cfg(feature = "diagnostics")]
    {
        let r: Vec<u64> = READ_SETTLES.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        let n = r[0].max(1) as f64;
        tracing::debug!(
            "settles for title memory read per frame (with the relay): {:.1}, each {:.1} ms; flights in the air when \
             one began {:.1}, still in the air when it ended {:.1} (the card kept busy behind it), {:.1} of them \
             left nothing in the air (the card idle until the next submission is prepared); {:.1} ms of the \
             relay's waits for fetches of card copies' pieces ended inside them (a fetch runs behind every flight \
             sent before it, so pieces come down inside their own flight where they can); \
             of the settling submissions' steps, {:.0} of {:.0} came before the first one the flights block (those \
             could be done while waiting); settles for the sweep (at least {} ms apart): {:.2} a frame, {:.1} \
             ms a frame",
            r[0] as f64 / frames,
            r[3] as f64 / 1e3 / n,
            r[1] as f64 / n,
            r[2] as f64 / n,
            r[5] as f64 / frames,
            r[4] as f64 / 1e3 / frames,
            r[8] as f64 / n,
            r[9] as f64 / n,
            SWEEP_SETTLE_MS,
            r[6] as f64 / frames,
            r[7] as f64 / 1e3 / frames,
        );
        let l: Vec<u64> = FILL_LATE.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        tracing::debug!(
            "  fills of upload memory that met flights' writes when their submission began, per frame \
             (on: {}): {:.1}; done on the card in their list's prelude {:.1} ({:.3} MB, in {:.1} \
             lists' preludes, each a barrier that waits for the work before it, the copies and a barrier for the \
             scratch); the others on the CPU after the flights they meet: before their list's steps {:.1} waits \
             ({:.1} ms), the rest found those flights landed by then",
            u8::from(fill_late()),
            l[3] as f64 / frames,
            l[0] as f64 / frames,
            l[4] as f64 / 1e6 / frames,
            l[5] as f64 / frames,
            l[1] as f64 / frames,
            l[2] as f64 / 1e3 / frames,
        );
        tracing::debug!(
            "  tables' constant views in the fed graphics heap, read in the heap view with no copy: {:.1} a frame",
            CONSTANTS_IN_PLACE.swap(0, Ordering::Relaxed) as f64 / frames,
        );
        let c: Vec<f64> = CARD_CONSTANTS.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::debug!(
            "  constant views of bytes in a buffer on the card, a frame: tables' views of what flights write {:.1} \
             bound where they are, {:.1} copied on the card for not lying on 256 bytes, {:.1} for the view's room; \
             of memory the GPU owns {:.1} bound where they are, {:.1} copied for not lying on 256 bytes, {:.1} for \
             the view's room; root views of memory the GPU owns not on 256 bytes, copied {:.1}; of the tables' \
             views not on 256 bytes of their host buffer, {:.1} at a title address on 256 bytes, {:.1} inside a \
             piece: {:.1} filled on the CPU from its system copy (no copy), and copied on the card {:.1} of a \
             piece a program was declared to write, {:.1} with no scratch memory (a copy on the card is three \
             legacy barrier calls and ends an open render pass)",
            c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7], c[8], c[9], c[10], c[11],
        );
        let w: Vec<f64> = WIDE_REFRESH.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64).collect();
        let lw: Vec<f64> = crate::watch::LOCK_WAITS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64).collect();
        tracing::debug!(
            "the refreshes spread over threads per frame: {:.1} flushes, {:.1} ms of wall time, \
             {:.0} jobs (a copy each) of {:.1} ms in all (so {:.1} threads at once on average), the longest job of each \
             flush {:.1} ms summed, the submitting thread in jobs itself {:.1} ms (it stood {:.1} ms waiting for the \
             others); waits for the guards' lock {:.1} ms ({:.0} of 0.1 ms or more), for the write-watch journal's {:.1} \
             ms ({:.0}), all threads",
            w[0] / frames,
            w[1] / 1e3 / frames,
            w[2] / frames,
            w[3] / 1e3 / frames,
            w[3] / w[1].max(1.0),
            w[4] / 1e3 / frames,
            w[5] / 1e3 / frames,
            (w[1] - w[5]).max(0.0) / 1e3 / frames,
            lw[0] / 1e3 / frames,
            lw[2] / frames,
            lw[1] / 1e3 / frames,
            lw[3] / frames,
        );
        let p = crate::shadow::wide_stats().map(|v| v as f64);
        let notes = crate::stall::notes();
        tracing::debug!(
            "  the threads kept for work spread over threads, per frame: calls from the submitting side {:.1}, {:.1} ms \
             of wall time, {:.1} ms of it waiting for the kept threads after its own jobs; calls from the thread that \
             lands flights {:.1}, {:.1} ms, {:.1} ms waiting; jobs of another call run by a caller {:.1}; the stall \
             diagnostic's notes {:.0} and lock takers noted {:.0}",
            p[0] / frames,
            p[1] / 1e3 / frames,
            p[2] / 1e3 / frames,
            p[3] / frames,
            p[4] / 1e3 / frames,
            p[5] / 1e3 / frames,
            p[6] / frames,
            notes[0] as f64 / frames,
            notes[1] as f64 / frames,
        );
        let g = crate::shadow::gaps_stats().map(|v| v as f64);
        tracing::debug!(
            "  refreshes around ranges shaders of flights in the air may be writing, per frame: {:.0}, in {:.0} gaps",
            g[0] / frames,
            g[1] / frames,
        );
        let d = crate::shadow::snap_stats().map(|v| v as f64);
        tracing::debug!(
            "  shader-written ranges declared per frame: {:.0} declarations (their time: the phase \
             \"submission: shader-written ranges declared\"; {:.1} ms waiting for the copy's declared ranges' lock, {:.1} for the flights' counts', {:.1} for the snapshot's), each finding {:.1} \
             declared ranges and {:.1} flights' counted ranges in its copy on average; {:.0} found the snapshot's memory \
             without its lock, {:.1} snapshot buffers made ({:.1} ms); {:.1} MB noted for snapshots, taken in {:.1} \
             takings of {:.1} ms",
            d[0] / frames,
            d[2] / 1e3 / frames,
            d[3] / 1e3 / frames,
            d[4] / 1e3 / frames,
            d[1] / d[0].max(1.0),
            d[11] / d[0].max(1.0),
            d[12] / frames,
            d[6] / frames,
            d[7] / 1e3 / frames,
            d[10] / 1e6 / frames,
            d[8] / frames,
            d[9] / 1e3 / frames,
        );
        let k: Vec<[f64; 2]> = crate::safecopy::NOT_IN_PLACE
            .iter()
            .map(|r| [r[0].swap(0, Ordering::Relaxed) as f64 / frames, r[1].swap(0, Ordering::Relaxed) as f64 / 1e6 / frames])
            .collect();
        tracing::debug!(
            "reads of title memory through the kernel per frame, by why not in place: into title memory {:.0} \
             ({:.1} MB), the runtime changing the mapping {:.0} ({:.1} MB), the guards' lock held {:.0} ({:.1} MB), view \
             memory not read-only by us now (open for writing, absent, an alias) {:.0} ({:.1} MB), memory the guards \
             do not keep (write-watched heaps, windows) {:.0} ({:.1} MB)",
            k[0][0], k[0][1], k[2][0], k[2][1], k[3][0], k[3][1], k[4][0], k[4][1], k[5][0], k[5][1],
        );
        let c: Vec<u64> = CARD_ORDER.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        tracing::debug!(
            "  done on the card in queue order instead of settling, per frame: title buffer copies whose bytes \
             flights write (on: {}) {:.1} ({:.3} MB; with {:.1} card copies of their bytes into other \
             copies over the destination that the submission refreshes after the copy), {:.1} left to the settle; \
             refreshes over bytes another copy's shaders write (on: {}) {:.1} followed by card \
             copies ({:.3} MB; {:.1} of them of copies not in the card's memory: windows), {:.1} left to the settle \
             (the first ones of each kind are said once, with why); {:.1} steps taken off the plan after the asking \
             (the title wrote their source under the flights' writes: copies, refreshes and fills), \
             and the waits that made {:.1} ms",
            u8::from(copy_late()),
            c[0] as f64 / frames,
            c[1] as f64 / 1e6 / frames,
            c[8] as f64 / frames,
            c[2] as f64 / frames,
            u8::from(refresh_late()),
            c[3] as f64 / frames,
            c[4] as f64 / 1e6 / frames,
            c[9] as f64 / frames,
            c[5] as f64 / frames,
            c[6] as f64 / frames,
            c[7] as f64 / 1e3 / frames,
        );
        let r: Vec<f64> = RECHECK.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::debug!(
            "  steps taken off the plan after the asking, per frame, by why their source counted as written under \
             the flights' writes (not write-watched / the asking did not cover it / a 64 KiB page of it written \
             since the copy took it): title buffer copies {:.1} / {:.1} / {:.1}, refreshes (by piece) {:.1} / {:.1} / \
             {:.1}, fills {:.1} / {:.1} / {:.1}",
            r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7], r[8],
        );
        let f: Vec<u64> = READ_FIRST.iter().map(|r| r.swap(0, Ordering::Relaxed)).collect();
        tracing::debug!(
            "  the first blocked step of those settles, per frame: a fill of upload memory only one host copy's \
             shaders may write {:.1} (a copy on the card behind the flights could take it without the settle), \
             another fill {:.1}, a title buffer copy {:.1}, a read of ours {:.1}, a refresh of a copy over bytes \
             another copy's shaders write {:.1}, a step that may write title memory {:.1}; it read {:.3} MB on \
             average, and met {:.1} MB of declared shader writes",
            f[0] as f64 / frames,
            f[1] as f64 / frames,
            f[2] as f64 / frames,
            f[3] as f64 / frames,
            f[4] as f64 / frames,
            f[5] as f64 / frames,
            f[6] as f64 / 1e6 / n,
            f[7] as f64 / 1e6 / n,
        );
    }
    {
        let r: Vec<f64> = RELAY_STATS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::debug!(
            "the relay per frame: {:.1} flights landed in {:.1} landings by the thread that copies back, \
             beside the submitting thread; that thread waited {:.1} ms for the card with nothing to land and {:.1} ms for \
             fetches of card copies' pieces, and was {:.1} ms landing in all (the frame line's \"copying back\" is its time; \
             \"settles\" above are waits of other threads for it)",
            r[1],
            r[0],
            r[2] / 1000.0,
            r[3] / 1000.0,
            r[4] / 1000.0,
        );
        if inflight_fetch() {
            let i: Vec<f64> = INFLIGHT_STATS.iter().map(|i| i.swap(0, Ordering::Relaxed) as f64 / frames).collect();
            tracing::debug!(
                "card copies' pieces fetched inside their flights per frame: {:.1} pieces \
                 ({:.2} MB) merged with no fetch of their own; {:.1} landings fetched after their flight (the wait above), {:.1} of \
                 them because a flight's pieces overflowed the slots",
                i[0],
                i[1] / (1 << 20) as f64,
                i[3],
                i[2],
            );
        }
    }
    {
        let [pages, runs, bytes] = crate::shadow::merged_stats().map(|n| n as f64 / frames);
        tracing::debug!(
            "title bytes put in under flights' shader writes per frame: {pages:.0} pages looked at, \
             {runs:.0} changed runs, {:.2} MB",
            bytes / (1 << 20) as f64
        );
    }
}

fn push_declared_range<T>(
    out: &mut Vec<(T, Vec<(usize, usize)>)>,
    by_key: &mut FastMap<usize, usize>,
    key: usize,
    make: impl FnOnce() -> T,
    range: (usize, usize),
) {
    if let Some(&idx) = by_key.get(&key) {
        let ranges = &mut out[idx].1;
        if !ranges.contains(&range) {
            ranges.push(range);
        }
    } else {
        let idx = out.len();
        by_key.insert(key, idx);
        out.push((make(), vec![range]));
    }
}

fn declared_writes(runs: &[&HostList]) -> Vec<Declared> {
    let mut back: Vec<Declared> = Vec::new();
    let mut by_shadow: FastMap<usize, usize> = FastMap::default();
    let mut add = |shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize| {
        push_declared_range(
            &mut back,
            &mut by_shadow,
            std::sync::Arc::as_ptr(shadow) as usize,
            || shadow.clone(),
            (address, address + len),
        );
    };
    for list in runs {
        for step in &list.deferred().copies {
            if let Step::GpuWrite(shadow, address, len) = step {
                add(shadow, *address, *len);
            }
        }
        for (shadow, address, len) in list.card_declared.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            add(shadow, *address, *len);
        }
    }
    back
}

fn read_backs(list: &HostList) {
    #[cfg(feature = "diagnostics")]
    list.deferred().heap_constants.compare();
    let texture_backs = std::mem::take(&mut list.deferred().texture_backs);
    if !texture_backs.is_empty() {
        crate::copyback::ran(texture_backs);
    }
    let readback_backs = std::mem::take(&mut list.deferred().readback_backs);
    if !readback_backs.is_empty() {
        crate::copyback::readbacks::land(readback_backs);
    }
    for (buffer, at, [row, rows, pitch]) in &list.deferred().backs {
        let mut data = std::ptr::null_mut();
        unsafe {
            if buffer.Map(0, None, Some(&mut data)).is_ok() && !data.is_null() {
                let from = data.cast::<u8>().cast_const();
                for line in 0..*rows {
                    std::ptr::copy_nonoverlapping(from.add(line * row.next_multiple_of(256)), (*at as *mut u8).add(line * pitch), *row);
                }
                buffer.Unmap(0, None);
            }
        }
    }
}

fn hand_back(back: &[Declared]) {
    let _zone = leila_tracy::zone!("hand back what shaders wrote");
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
        let written = shadow.copy_back_with(*from, to - from, found);
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::compared(*from, to - from, written);
    }
    for (shadow, declared) in back {
        shadow.copy_back_done(declared);
    }
}

fn mips_seen_index() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_MIPS_SEEN_INDEX"))
}

const MIPS_SEEN_INDEX_FROM: usize = 96;

struct MipsSeenIndex {
    map: Option<FastMap<usize, usize>>,
    enabled: bool,
}

impl MipsSeenIndex {
    fn new(enabled: bool) -> Self {
        Self { map: None, enabled }
    }

    fn position<T>(&self, key: usize, seen: &[T], key_of: impl Fn(&T) -> usize) -> Option<usize> {
        match &self.map {
            Some(map) => map.get(&key).copied(),
            None => (0..seen.len()).find(|&i| key_of(&seen[i]) == key),
        }
    }

    fn note<T>(&mut self, slot: usize, seen: &[T], key_of: impl Fn(&T) -> usize) {
        if let Some(map) = self.map.as_mut() {
            map.insert(key_of(&seen[slot]), slot);
        } else if self.enabled && seen.len() >= MIPS_SEEN_INDEX_FROM {
            let mut map = FastMap::default();
            map.reserve(seen.len() * 2);
            for (i, item) in seen.iter().enumerate() {
                map.insert(key_of(item), i);
            }
            self.map = Some(map);
        }
    }
}

#[cfg(test)]
mod mips_seen_index_tests {
    use super::{MIPS_SEEN_INDEX_FROM, MipsSeenIndex};

    #[test]
    fn mips_seen_index_scans_small_batches_and_indexes_large_ones() {
        for enabled in [false, true] {
            let mut seen: Vec<usize> = Vec::new();
            let mut index = MipsSeenIndex::new(enabled);
            for k in 0..(MIPS_SEEN_INDEX_FROM + 8) {
                let key = k * 3 + 1;
                assert_eq!(index.position(key, &seen, |x| *x), None);
                seen.push(key);
                index.note(seen.len() - 1, &seen, |x| *x);
                assert_eq!(index.position(key, &seen, |x| *x), Some(k));
                assert_eq!(index.position(key + 1, &seen, |x| *x), None);
            }
            assert_eq!(index.position(1, &seen, |x| *x), Some(0));
            assert_eq!(
                index.position(*seen.last().unwrap(), &seen, |x| *x),
                Some(seen.len() - 1)
            );
            assert_eq!(index.map.is_some(), enabled);
        }
    }
}

impl Host {
    pub(crate) fn ray_queries(&self) -> bool {
        static RAY: OnceLock<bool> = OnceLock::new();
        *RAY.get_or_init(|| {
            let supported = host_ray_queries(raytracing_tier(&self.device));
            tracing::info!(supported, "host device: ray queries (DXR tier 1.1)");
            supported
        })
    }

    pub(crate) fn mesh_shaders(&self) -> bool {
        static MESH: OnceLock<bool> = OnceLock::new();
        *MESH.get_or_init(|| {
            let mesh = mesh_shaders_supported(&self.device).unwrap_or(false);
            tracing::info!(supported = mesh, "host device: mesh shaders");
            mesh
        })
    }

    pub(crate) fn format_casting(&self) -> (Option<&'static ID3D12Device10>, bool, bool) {
        static CASTING: OnceLock<(Option<ID3D12Device10>, bool, bool)> = OnceLock::new();
        let (device, relaxed, device10) = CASTING.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS12,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
            };
            let relaxed = ok && options.RelaxedFormatCastingSupported.as_bool();
            let device = self.device.cast::<ID3D12Device10>().ok();
            let device10 = device.is_some();
            (device.filter(|_| relaxed), relaxed, device10)
        });
        (device.as_ref(), *relaxed, *device10)
    }

    pub(crate) fn device10(&self) -> Option<&'static ID3D12Device10> {
        static DEVICE: OnceLock<Option<ID3D12Device10>> = OnceLock::new();
        DEVICE.get_or_init(|| self.device.cast().ok()).as_ref()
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
            tracing::info!(supported, "host device: depth bounds test");
            supported
        })
    }

    #[track_caller]
    pub(crate) fn new_list(&self) -> windows::core::Result<HostList> {
        self.counted_list(true, false)
    }

    #[track_caller]
    pub(crate) fn new_list_for(&self, compute: bool) -> windows::core::Result<HostList> {
        self.counted_list(true, compute)
    }

    #[track_caller]
    pub(crate) fn new_closed_list_for(&self, compute: bool) -> windows::core::Result<HostList> {
        self.counted_list(false, compute)
    }

    #[track_caller]
    fn counted_list(&self, open: bool, compute: bool) -> windows::core::Result<HostList> {
        crate::made::at("host list", 0);
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let before = private_bytes();
        let list = self.make_list(open, compute);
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

    #[track_caller]
    fn own_pair(&self) -> Option<Prelude> {
        self.own_pair_of(D3D12_COMMAND_LIST_TYPE_DIRECT)
    }

    #[track_caller]
    fn own_pair_of(&self, kind: D3D12_COMMAND_LIST_TYPE) -> Option<Prelude> {
        crate::made::at("allocator and list", 0);
        let made: windows::core::Result<Prelude> = unsafe {
            (|| {
                let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(kind)?;
                let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, kind, &allocator, None)?;
                list.Close()?;
                Ok((allocator, list))
            })()
        };
        match made {
            Ok(pair) => Some(pair),
            Err(e) => {
                tracing::warn!(error = %e, "copies in the card's memory: no allocator and list");
                None
            }
        }
    }

    #[track_caller]
    fn closed_list(&self, kind: usize) -> Option<ID3D12GraphicsCommandList> {
        crate::made::at(if kind == crate::allocators::COPY { "copy list" } else { "list" }, 0);
        match crate::allocators::closed_list(kind, &self.device) {
            Ok(list) => Some(list),
            Err(e) => {
                tracing::warn!(error = %e, "host lists: no list of our own");
                None
            }
        }
    }

    #[track_caller]
    fn prelude_list(&self, compute: bool) -> Option<ID3D12GraphicsCommandList> {
        LISTS[1].fetch_add(1, Ordering::Relaxed);
        self.closed_list(crate::queues::allocator_kind(compute))
    }

    fn make_list(&self, open: bool, compute: bool) -> windows::core::Result<HostList> {
        let _zone = leila_tracy::zone!("host list made");
        let kind = crate::queues::allocator_kind(compute);
        let (lease, list) = if open {
            let (lease, list) = crate::allocators::create(kind, &self.device)?;
            (Some(lease), list)
        } else {
            (None, crate::allocators::closed_list(kind, &self.device)?)
        };
        {
            let prelude = OnceLock::new();
            #[cfg(feature = "diagnostics")]
            crate::passes::watch(&list);
            let list7 = list.cast::<ID3D12GraphicsCommandList7>()?;
            let list9 = list.cast::<ID3D12GraphicsCommandList9>().ok();
            Ok(HostList {
                list,
                list7,
                list9,
                compute,
                bundles: Default::default(),
                deferred: Mutex::default(),
                held_lately: Default::default(),
                scratch: Mutex::default(),
                named: Mutex::default(),
                private: Mutex::default(),
                entries: Mutex::default(),
                away: Mutex::default(),
                has_away: std::sync::atomic::AtomicBool::new(false),
                has_barrier: std::sync::atomic::AtomicBool::new(false),
            own_work: std::sync::atomic::AtomicBool::new(false),
                pending_barriers: Mutex::default(),
                has_pending_barriers: std::sync::atomic::AtomicBool::new(false),
                reads: Mutex::default(),
                has_reads: std::sync::atomic::AtomicBool::new(false),
                last: std::sync::atomic::AtomicU8::new(crate::waits::NOTHING),
                plain_run: std::sync::atomic::AtomicU8::new(0),
                twin_sync: Mutex::default(),
                has_twin_sync: std::sync::atomic::AtomicBool::new(false),
                cut_units: std::sync::atomic::AtomicU64::new(0),
                title: false,
                dirty: std::sync::atomic::AtomicBool::new(lease.is_some()),
                twins: Mutex::default(),
                pass_state: std::sync::atomic::AtomicBool::new(false),
                uses_changed: std::sync::atomic::AtomicU64::new(0),
                texture_writes: std::sync::atomic::AtomicU64::new(0),
                prelude,
                behind: OnceLock::new(),
                leases: Mutex::new([lease, None, None]),
                pipelines: Mutex::default(),
                shared_pipelines: Mutex::default(),
                budget: OnceLock::new(),
                card_budget: OnceLock::new(),
                indirect_args: Mutex::default(),
                card_constants: Mutex::default(),
                card_reads: Mutex::default(),
                rt_read: std::sync::atomic::AtomicBool::new(false),
                rt_write: std::sync::atomic::AtomicBool::new(false),
                repeat: std::sync::atomic::AtomicU8::new(0),
                hudless: std::sync::atomic::AtomicU64::new(0),
                card_fills: Mutex::default(),
                card_declared: Mutex::default(),
                card_closed: Mutex::default(),
                id: std::sync::atomic::AtomicU64::new(fresh_id()),
                refresh_epoch: std::sync::atomic::AtomicU64::new(0),
                _alive: Counted::new(),
                queries: crate::query::OnList::default(),
                zones: crate::cardzones::OnList::default(), drawstat: crate::drawstat::OnList::default(),
                notes: Mutex::default(),
                pix_depth: std::sync::atomic::AtomicU32::new(0),
                #[cfg(feature = "diagnostics")]
                stamps: OnceLock::new(),
                #[cfg(feature = "diagnostics")]
                barrier_marks: Mutex::default(),
            })
        }
    }

    fn card_clock(&self) -> Option<&'static CardClock> {
        static CLOCK: OnceLock<Option<CardClock>> = OnceLock::new();
        static WATCH: std::sync::Once = std::sync::Once::new();
        let clock = CLOCK
            .get_or_init(|| {
                let fence = || unsafe { self.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok();
                let now = std::time::Instant::now();
                Some(CardClock {
                    copy_fence: self.copy_fence.clone(),
                    copies: std::sync::Condvar::new(),
                    fences: [fence()?, fence()?],
                    host: self.fences.clone(),
                    state: Mutex::new(ClockState {
                        sent: [ClockPoint::default(); 2],
                        idle: [Some(now); 2],
                        none: None,
                        waits: Default::default(),
                        held: [None; 2],
                        both: None,
                        copies: ClockCopies::default(),
                    }),
                    sent: [std::sync::Condvar::new(), std::sync::Condvar::new()],
                    waits: [std::sync::Condvar::new(), std::sync::Condvar::new()],
                })
            })
            .as_ref()?;
        WATCH.call_once(|| {
            for queue in [crate::queues::GRAPHICS, crate::queues::COMPUTE] {
                let name = format!("leila-card-clock-{}", crate::queues::name(queue));
                if let Err(e) = std::thread::Builder::new().name(name).spawn(move || card_clock_watch(clock, queue)) {
                    tracing::warn!(error = %e, "card's clock: no thread; its idle times stay 0");
                }
                let name = format!("leila-card-clock-{}-held", crate::queues::name(queue));
                if let Err(e) = std::thread::Builder::new().name(name).spawn(move || card_clock_held(clock, queue)) {
                    tracing::warn!(error = %e, "card's clock: no thread; its held times stay 0");
                }
            }
            if crate::feed::clock_log() {
                let name = "leila-card-clock-copies".to_owned();
                if let Err(e) = std::thread::Builder::new().name(name).spawn(move || card_clock_copies(clock)) {
                    tracing::warn!(error = %e, "card's clock: no thread; the copies' times stay 0");
                }
            }
        });
        Some(clock)
    }

    fn small_list(&self) -> Option<Small> {
        self.small_list_for(false)
    }

    fn small_list_for(&self, compute: bool) -> Option<Small> {
        let kind = crate::queues::allocator_kind(compute);
        let finished = FINISHED.load(Ordering::Acquire);
        let kept = {
            let mut pool = if compute { &SMALL_COMPUTE_LISTS } else { &SMALL_LISTS }
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (_, lease, ..) in pool.iter_mut().filter(|(n, ..)| *n <= finished) {
                *lease = None;
            }
            pool.iter().position(|(n, ..)| *n <= finished).map(|i| pool.swap_remove(i).2)
        };
        let list = match kept {
            Some(list) => list,
            None => self.closed_list(kind)?,
        };
        match crate::submitzones::host(|| crate::allocators::open(kind, &list)) {
            Ok(lease) => Some((lease, list)),
            Err(e) => {
                tracing::warn!(error = %e, "submissions: a list sent ahead of one did not open");
                None
            }
        }
    }

    fn sync_list(&self, number: u64, compute: bool) -> Option<ID3D12CommandList> {
        let (lease, list) = self.small_list_for(compute)?;
        crate::cardzones::layer(&list, false, "layer: title's waits for earlier work, recorded again");
        let recorded = crate::barriers::sync_on(&list).is_ok();
        if recorded {
            crate::cardzones::layer_close(&list);
        }
        let closed = unsafe { list.Close() }.is_ok();
        let out = if recorded && closed { list.cast().ok() } else { None };
        keep_small_for(compute, number, (lease, list), Vec::new());
        out
    }

    fn small_and_heap_send(&self, number: u64) -> Vec<crate::shadow::OwnedSend> {
        let _zone = leila_tracy::zone!("small_and_heap_send");
        let taking = std::time::Instant::now();
        let pieces = crate::pieces::take();
        let owned_all = if crate::shadow::owned_sends_waiting() {
            crate::shadow::owned_sends(number)
        } else {
            Vec::new()
        };
        let (owned, up): (Vec<_>, Vec<_>) = owned_all
            .into_iter()
            .partition(|send| send.copy.readback().is_some());
        crate::submitzones::count(4, taking.elapsed().as_nanos() as u64);
        let heap = if crate::heapfeed::queued() {
            crate::submitzones::part(5, || crate::heapfeed::take_for_send(number))
        } else {
            None
        };
        let up_copies: usize = up.iter().map(|send| send.spans.copy_count()).sum();
        let total = pieces.len() + up_copies + heap.as_ref().map_or(0, |(q, _)| q.len());
        crate::submitzones::count(12, total as u64 * 1_000_000);
        if total > 0 {
            let split = !pieces.is_empty() && pieces.len() < total && copies_before_tiles();
            if !pieces.is_empty() {
                crate::sparse::send(self);
                if !split {
                    self.copies_behind_tiles();
                }
            }
            let mut copies: Vec<CopyRef<'_>> = Vec::with_capacity(total);
            for c in &pieces {
                copies.push(CopyRef {
                    class: c.class,
                    to: &c.to,
                    from: &c.from,
                    offset: c.offset,
                    at: c.at,
                    len: c.len,
                });
            }
            let zeros = self.zeros();
            for send in &up {
                let class = if send.copy.uploaded() { CopyClass::Object } else { CopyClass::Taken };
                send.spans.for_each(|at, offset, len| {
                    copies.push(CopyRef {
                        class,
                        to: &send.copy.buffer,
                        from: &send.upload,
                        offset,
                        at,
                        len,
                    });
                });
                if let Some(zeros) = zeros {
                    for (at, len) in zero_pieces(send.copy_len(), send.tail) {
                        copies.push(CopyRef { class, to: &send.copy.buffer, from: zeros, offset: 0, at, len });
                    }
                }
            }
            if let Some((ref queued, ref buffer)) = heap {
                for q in queued {
                    copies.push(CopyRef {
                        class: CopyClass::Heap,
                        to: buffer,
                        from: &q.buffer,
                        offset: q.offset,
                        at: q.at,
                        len: q.len,
                    });
                }
            }
            if split {
                let names = |c: &CopyRef<'_>| (c.to.as_raw() as usize, c.from.as_raw() as usize);
                let (first, others) = copies.split_at(pieces.len());
                if self.tiles_pending() && apart(first.iter().map(names), others.iter().map(names)) {
                    crate::submitzones::part(6, || self.copy_send_refs(number, others));
                    crate::ablate::did(crate::flip::COPIES_BEFORE_TILES, 1);
                    copies.truncate(pieces.len());
                }
                self.copies_behind_tiles();
            }
            crate::submitzones::part(6, || self.copy_send_refs(number, &copies));
            crate::heapfeed::copies_went();
            drop(copies);
            let retiring = std::time::Instant::now();
            if !pieces.is_empty() {
                crate::pieces::sent(&pieces);
            }
            let mut retired_bytes: usize = pieces
                .iter()
                .fold(0usize, |acc, c| acc.saturating_add(c.len as usize));
            let mut retired_up: Vec<ID3D12Resource> = Vec::new();
            let mut retired_shadows: Vec<std::sync::Arc<crate::shadow::Shadow>> =
                Vec::with_capacity(up.len());
            let mut leases = Vec::new();
            for mut send in up {
                leases.extend(send.lease.take());
                if send.own_buffer() {
                    retired_bytes = retired_bytes.saturating_add(send.own_buffer_bytes() as usize);
                    retired_up.push(send.upload);
                }
                retired_shadows.push(send.copy);
            }
            if let Some((queued, _buffer)) = heap {
                for q in queued {
                    if q.arena.is_none() {
                        retired_bytes = retired_bytes.saturating_add(q.len as usize);
                        retired_up.push(q.buffer);
                    }
                }
            }
            if !pieces.is_empty() || !retired_up.is_empty() || !retired_shadows.is_empty() {
                retire_release(retired_bytes, (pieces, retired_up, retired_shadows));
            }
            if !leases.is_empty() {
                retire(leases);
            }
            crate::submitzones::count(7, retiring.elapsed().as_nanos() as u64);
        }
        owned
    }

    fn small_send(&self, number: u64) -> Vec<crate::shadow::OwnedSend> {
        let _zone = leila_tracy::zone!("small_send");
        let owned = if crate::shadow::owned_sends_waiting() { crate::shadow::owned_sends(number) } else { Vec::new() };
        if owned.is_empty() {
            return Vec::new();
        }
        let (owned, up): (Vec<_>, Vec<_>) = owned.into_iter().partition(|send| send.copy.readback().is_some());
        if !up.is_empty() {
            let zeros = self.zeros();
            let up_copies: usize = up.iter().map(|send| send.spans.copy_count()).sum();
            let mut copies: Vec<CopyUp> = Vec::with_capacity(up_copies);
            for send in &up {
                let class = if send.copy.uploaded() { CopyClass::Object } else { CopyClass::Taken };
                send.spans.for_each(|at, offset, len| {
                    copies.push(CopyUp {
                        class,
                        to: send.copy.buffer.clone(),
                        from: send.upload.clone(),
                        offset,
                        at,
                        len,
                    });
                });
                if let Some(zeros) = zeros {
                    for (at, len) in zero_pieces(send.copy_len(), send.tail) {
                        let (to, from) = (send.copy.buffer.clone(), zeros.clone());
                        copies.push(CopyUp { class, to, from, offset: 0, at, len });
                    }
                }
            }
            self.copy_send(number, &copies);
            for send in up {
                if send.own_buffer() {
                    retire(send.upload);
                }
                retire(send.copy);
                if let Some(lease) = send.lease {
                    retire(lease);
                }
            }
        }
        owned
    }

    fn send_readback_owned(&self, number: u64, owned: Vec<crate::shadow::OwnedSend>) {
        if owned.is_empty() {
            return;
        }
        self.graphics_send(crate::queues::SEND_READBACK, |t| owned.iter().any(|send| t.names(std::sync::Arc::as_ptr(&send.copy) as usize)));
        let Some((lease, list)) = self.small_list() else {
            fail(format_args!("no host list to send readback objects' bytes up"));
        };
        crate::cardzones::layer(&list, true, "layer: readback objects' bytes up");
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                scoped_uav_barriers(&list, owned.iter().map(|send| &send.copy.buffer));
                for send in &owned {
                    send.spans.for_each(|at, offset, len| {
                        list.CopyBufferRegion(&send.copy.buffer, at, &send.upload, offset, len);
                    });
                }
                crate::cardzones::layer_close(&list);
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    list.Close()?;
                    let cmd: ID3D12CommandList = list.cast()?; self.with_queue(crate::queues::GRAPHICS, |q| q.ExecuteCommandLists(&[Some(cmd)]));
                    Ok(())
                })?;
                Ok(())
            })()
        };
        if let Err(e) = sent {
            fail(format_args!("readback objects' bytes could not be sent up ({e})"));
        }
        self.card_sent(crate::queues::GRAPHICS);
        let mut held: Vec<std::sync::Arc<crate::shadow::Shadow>> = Vec::with_capacity(owned.len());
        let mut retired_up: Vec<ID3D12Resource> = Vec::new();
        let mut retired_bytes: usize = 0;
        for send in owned {
            if send.own_buffer() {
                retired_bytes = retired_bytes.saturating_add(send.own_buffer_bytes() as usize);
                retired_up.push(send.upload);
            }
            held.push(send.copy);
        }
        if !retired_up.is_empty() {
            retire_release(retired_bytes, retired_up);
        }
        keep_small(number, (lease, list), held);
    }

    fn card_tables_send(&self, number: u64, queue: usize) {
        let compute = queue == crate::queues::COMPUTE && crate::queues::async_compute();
        let queue = if compute { queue } else { crate::queues::GRAPHICS };
        if !crate::cardtable::on() {
            return;
        }
        let tables: Vec<_> = crate::cardtable::live()
            .into_iter()
            .map(|t| {
                let runs = t.take(compute);
                (t, runs)
            })
            .filter(|(_, runs)| !runs.is_empty())
            .collect();
        if tables.is_empty() {
            return;
        }
        let Some((lease, list)) = self.small_list_for(compute) else {
            fail(format_args!("no host list to send the view heaps' tables up"));
        };
        crate::cardzones::layer(&list, !compute, "layer: view heap tables up");
        let read = if compute {
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
        } else {
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
        };
        let (mut count, mut bytes) = (0, 0);
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                let to_copy: Vec<_> = tables
                    .iter()
                    .map(|(t, _)| transition(&t.card, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST))
                    .collect();
                list.ResourceBarrier(&to_copy);
                for (t, runs) in &tables {
                    for &(at, len) in runs {
                        list.CopyBufferRegion(&t.card, at, &t.source, at, len);
                        count += 1;
                        bytes += len;
                    }
                }
                let to_read: Vec<_> =
                    tables.iter().map(|(t, _)| transition(&t.card, D3D12_RESOURCE_STATE_COPY_DEST, read)).collect();
                list.ResourceBarrier(&to_read);
                crate::cardzones::layer_close(&list);
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    list.Close()?;
                    let cmd: ID3D12CommandList = list.cast()?;
                    self.with_queue(queue, |q| q.ExecuteCommandLists(&[Some(cmd)]));
                    Ok(())
                })
            })()
        };
        if let Err(e) = sent {
            fail(format_args!("the view heaps' tables could not be sent up ({e})"));
        }
        self.card_sent(queue);
        crate::cardtable::note_sent(compute, count, bytes);
        crate::traffic::add(crate::traffic::TABLES, bytes);
        retire_release(0, tables.iter().flat_map(|(t, _)| [t.source.clone(), t.card.clone()]).collect::<Vec<ID3D12Resource>>());
        keep_small_for(compute, number, (lease, list), Vec::new());
    }

    fn copy_list(&self) -> Option<Small> {
        let finished = FINISHED.load(Ordering::Acquire);
        let mut dropped_leases = Vec::new();
        let kept = {
            let mut pool = COPY_LISTS.lock().unwrap_or_else(|e| e.into_inner());
            for (_, lease, _) in pool.iter_mut().filter(|(n, ..)| *n <= finished) {
                if let Some(l) = lease.take() {
                    dropped_leases.push(l);
                }
            }
            pool.iter().position(|(n, ..)| *n <= finished).map(|i| pool.swap_remove(i).2)
        };
        drop(dropped_leases);
        let list = match kept {
            Some(list) => list,
            None => self.closed_list(crate::allocators::COPY)?,
        };
        match crate::submitzones::host(|| crate::allocators::open(crate::allocators::COPY, &list)) {
            Ok(lease) => Some((lease, list)),
            Err(e) => {
                tracing::warn!(error = %e, "copy queue: no list");
                None
            }
        }
    }

    pub(crate) fn copy_send(&self, number: u64, copies: &[CopyUp]) {
        if copies.is_empty() {
            return;
        }
        let refs: Vec<CopyRef<'_>> = copies
            .iter()
            .map(|c| CopyRef {
                class: c.class,
                to: &c.to,
                from: &c.from,
                offset: c.offset,
                at: c.at,
                len: c.len,
            })
            .collect();
        self.copy_send_refs(number, &refs);
    }

    pub(crate) fn copy_send_refs(&self, number: u64, copies: &[CopyRef<'_>]) {
        let _zone = leila_tracy::zone!("copy_send");
        if copies.is_empty() {
            return;
        }
        crate::traffic::add(crate::traffic::SENDS, 1);
        let mut cut: Vec<CopyRef<'_>> = Vec::new();
        let copies = if copy_last_bytes() && last_bytes(copies, &mut cut) { &cut[..] } else { copies };
        let opt = crate::perf_flags::opt_copy_batch();
        let info = |i: usize| {
            let c = &copies[i];
            (c.to.as_raw() as usize, c.from.as_raw() as usize, c.at, c.offset, c.len, c.class as usize)
        };
        let mut runs = copy_stream::prepare(copies.len(), info, || copy_runs(copies));
        let count = runs.len();
        if count == 0 {
            return;
        }
        crate::traffic::add(crate::traffic::RUNS, count as u64);
        let mut emit_run = |list: &ID3D12GraphicsCommandList, k: usize, local: &mut [u64; 2 * COPY_CLASSES]| {
            runs.emit(k, info, opt, |i, len| {
                let c = &copies[i];
                unsafe { list.CopyBufferRegion(c.to, c.at, c.from, c.offset, len) };
                local[2 * c.class as usize] += 1;
                local[2 * c.class as usize + 1] += len;
            });
        };
        let mut first_list: Option<Small> = None;
        if copy_submission_path(opt, count, self.copy_enhanced_barrier)
            == CopySubmissionPath::SingleListGlobalBarrier
        {
            let Some((lease, list)) = self.copy_list() else {
                fail(format_args!("no list for the copy queue"));
            };
            if let Ok(list7) = list.cast::<ID3D12GraphicsCommandList7>() {
                let global = D3D12_GLOBAL_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC_COPY,
                    SyncAfter: D3D12_BARRIER_SYNC_COPY,
                    AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
                    AccessAfter: D3D12_BARRIER_ACCESS_COPY_DEST,
                };
                let group = D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_GLOBAL,
                    NumBarriers: 1,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &global },
                };
                let mut local = [0u64; 2 * COPY_CLASSES];
                let sent = unsafe {
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        for r_idx in 0..count {
                            if r_idx > 0 {
                                list7.Barrier(&[group]);
                            }
                            emit_run(&list, r_idx, &mut local);
                        }
                        list.Close()?;
                        self.copy_queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                        Ok(())
                    })
                };
                if let Err(e) = sent {
                    fail(format_args!("copies could not be sent on the copy queue ({e})"));
                }
                keep_copy(number, (lease, list));
                for (idx, val) in local.into_iter().enumerate() {
                    if val != 0 {
                        COPY_COUNTS[idx].fetch_add(val, Ordering::Relaxed);
                    }
                }
                COPY_COUNTS[COPY_LIST_COUNT].fetch_add(1, Ordering::Relaxed);
                self.copies_went();
                return;
            }
            first_list = Some((lease, list));
        }
        for r_idx in 0..count {
            let Some((lease, list)) = first_list.take().or_else(|| self.copy_list()) else {
                fail(format_args!("no list for the copy queue"));
            };
            let mut local = [0u64; 2 * COPY_CLASSES];
            let sent = unsafe {
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    emit_run(&list, r_idx, &mut local);
                    list.Close()?;
                    self.copy_queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                    Ok(())
                })
            };
            if let Err(e) = sent {
                fail(format_args!("copies could not be sent on the copy queue ({e})"));
            }
            keep_copy(number, (lease, list));
            for (idx, val) in local.into_iter().enumerate() {
                if val != 0 {
                    COPY_COUNTS[idx].fetch_add(val, Ordering::Relaxed);
                }
            }
            COPY_COUNTS[COPY_LIST_COUNT].fetch_add(1, Ordering::Relaxed);
            self.copies_went();
        }
    }

    fn try_feed_early(
        &self,
        flying: bool,
        take: impl FnOnce(u64) -> Option<(Vec<crate::heapfeed::Queued>, ID3D12Resource)>,
    ) -> Option<usize> {
        let _lock = self.submitted.try_lock().ok()?;
        let prior = started();
        if !flying && prior > finished() {
            return Some(0);
        }
        let number = prior + 1;
        let Some((queued, buffer)) = take(number) else { return Some(0) };
        let count = queued.len();
        EARLY_NUMBER.store(number, Ordering::Release);
        let copies: Vec<CopyRef<'_>> = queued
            .iter()
            .map(|q| CopyRef {
                class: CopyClass::Heap,
                to: &buffer,
                from: &q.buffer,
                offset: q.offset,
                at: q.at,
                len: q.len,
            })
            .collect();
        self.copy_send_refs(number, &copies);
        crate::heapfeed::copies_went();
        drop(copies);
        self.signal_copies();
        let value = self.copy_sent.load(Ordering::Acquire);
        let mut held = vec![buffer];
        held.extend(queued.into_iter().filter(|q| q.arena.is_none()).map(|q| q.buffer));
        EARLY_BUFFERS.lock().unwrap_or_else(|e| e.into_inner()).push((value, held));
        drop(_lock);
        release_early(self);
        Some(count)
    }

    fn behind_early(&self, number: u64) {
        if early_go_before(EARLY_NUMBER.load(Ordering::Acquire), number) {
            self.behind_copies(crate::queues::GRAPHICS);
        }
    }

    fn copies_first(&self, number: u64) {
        if !crate::flip::on(crate::flip::COPIES_FIRST) || !crate::heapfeed::may_go_ahead() {
            return;
        }
        let began = std::time::Instant::now();
        let copies = crate::heapfeed::send(self, number);
        if copies == 0 {
            return;
        }
        self.signal_copies();
        crate::feed::add(crate::feed::FIRST, 1);
        crate::feed::add(crate::feed::FIRST_COPIES, copies as u64);
        crate::feed::add(crate::feed::FIRST_US, began.elapsed().as_micros() as u64);
        crate::flip::COPIES_SENT[0].fetch_add(1, Ordering::Relaxed);
    }

    fn copies_went(&self) {
        COPIES_UNSIGNALLED.store(true, Ordering::Relaxed);
        if !crate::feed::clock_log() {
            return;
        }
        if let Some(clock) = self.card_clock() {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            state.copies.open = true;
            state.copies.since.get_or_insert_with(std::time::Instant::now);
            clock_both(&mut state);
        }
    }

    pub(crate) fn signal_copies(&self) {
        if COPIES_UNSIGNALLED.swap(false, Ordering::Relaxed) {
            let value = self.copy_sent.load(Ordering::Acquire) + 1;
            if let Err(e) = unsafe { self.copy_queue.Signal(&self.copy_fence, value) } {
                fail(format_args!("the copy queue's fence could not be signalled ({e})"));
            }
            self.copy_sent.store(value, Ordering::Release);
            crate::heapfeed::copies_signalled(value);
            COPY_COUNTS[COPY_SIGNAL_COUNT].fetch_add(1, Ordering::Relaxed);
            if crate::feed::clock_log()
                && let Some(clock) = self.card_clock()
            {
                let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
                state.copies.open = false;
                state.copies.target = value;
                drop(state);
                clock.copies.notify_one();
            }
        }
    }

    fn behind_copies(&self, queue: usize) {
        self.signal_copies();
        let value = self.copy_sent.load(Ordering::Acquire);
        let mut waited = self.copy_waited.lock().unwrap_or_else(|e| e.into_inner());
        if value <= waited[queue] {
            return;
        }
        waited[queue] = value;
        COPY_WAITS[0].fetch_add(1, Ordering::Relaxed);
        if unsafe { self.copy_fence.GetCompletedValue() } >= value {
            return;
        }
        if copy_wait_cpu() && copies_reached_soon(&self.copy_fence, value) {
            return;
        }
        if let Err(e) = self.with_queue_ahead(queue, |q| unsafe { q.Wait(&self.copy_fence, value) }) {
            fail(format_args!("a host queue could not be told to wait for the copy queue ({e})"));
        }
        COPY_WAITS[1].fetch_add(1, Ordering::Relaxed);
        crate::cardzones::behind(queue, crate::cardzones::WAIT_COPY);
        if queue == crate::queues::GRAPHICS
            && crate::feed::clock_log()
            && let Some(clock) = self.card_clock()
        {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            let before = state.sent[queue];
            state.waits[queue].push_back((before, HeldAt::Copies, value));
            drop(state);
            clock.waits[queue].notify_one();
        }
    }

    fn pieces_send(&self, number: u64) {
        let _zone = leila_tracy::zone!("pieces_send");
        let copies = crate::pieces::take();
        if copies.is_empty() {
            return;
        }
        crate::sparse::send(self);
        self.copies_behind_tiles();
        self.copy_send(number, &copies);
        crate::pieces::sent(&copies);
        if crate::perf_flags::opt_copy_batch() {
            retire(copies);
        } else {
            for c in copies {
                retire(c.from);
                retire(c.to);
            }
        }
    }

    fn texture_send(&self, number: u64, gfx_batch: &mut PreludeBatch<Option<ID3D12CommandList>>) {
        let _zone = leila_tracy::zone!("texture_send");
        self.mips_send(number, gfx_batch);
        if let Some(drained) = crate::texevents::take() {
            self.texture_drain(number, drained, gfx_batch);
        }
        let due = crate::texevents::due();
        if !due.is_empty() {
            let began = std::time::Instant::now();
            for handle in due {
                crate::descriptor::mirror_now(handle);
                crate::texevents::tried(handle);
            }
            crate::texevents::flips_took(began.elapsed().as_micros() as u64);
        }
        for (handle, hosted) in crate::texevents::lingered(finished()) {
            if let Some(texture) = hosted.made()
                && crate::descriptor::unmake_shown(handle, texture)
            {
                crate::slotfree::nulled(
                    handle,
                    false,
                    || "a released texture of the registry".to_string(),
                    || "by the end of a linger".to_string(),
                );
                crate::texevents::nulled();
            }
        }
    }

    fn texture_drain(&self, number: u64, drained: crate::texevents::Drained, gfx_batch: &mut PreludeBatch<Option<ID3D12CommandList>>) {
        for (handle, hosted) in drained.unbind {
            crate::texevents::linger(handle, hosted, number);
        }
        if !drained.uploads.is_empty() {
            self.graphics_send(crate::queues::SEND_EVENT_TEXTURES, |_| false);
            let read = crate::texevents::shader_read();
            let Some((lease, list)) = self.small_list() else {
                fail(format_args!("no host list for the texture events' uploads"));
            };
            crate::cardzones::layer(&list, true, "layer: texture uploads");
            let mut seen = std::collections::BTreeSet::new();
            let textures: Vec<(&crate::texevents::Hosted, &ID3D12Resource)> = drained
                .uploads
                .iter()
                .map(|u| &*u.hosted)
                .filter(|h| seen.insert(std::ptr::from_ref(*h) as usize))
                .filter_map(|h| Some((h, h.texture(crate::texevents::Maker::Drain)?)))
                .collect();
            let to_copy: Vec<D3D12_RESOURCE_BARRIER> = textures
                .iter()
                .filter(|(h, _)| h.ready())
                .map(|(_, texture)| transition(texture, read, D3D12_RESOURCE_STATE_COPY_DEST))
                .collect();
            let to_read: Vec<D3D12_RESOURCE_BARRIER> =
                textures.iter().map(|(_, texture)| transition(texture, D3D12_RESOURCE_STATE_COPY_DEST, read)).collect();
            let sent = unsafe {
                (|| -> windows::core::Result<()> {
                    if !to_copy.is_empty() {
                        list.ResourceBarrier(&to_copy);
                    }
                    for upload in &drained.uploads {
                        let Some((buffer, copies)) = upload.copies() else { continue };
                        let Some(texture) = upload.hosted.made() else { continue };
                        for (subresource, footprint) in copies {
                            let to = D3D12_TEXTURE_COPY_LOCATION {
                                pResource: std::mem::transmute_copy(texture),
                                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
                            };
                            let from = D3D12_TEXTURE_COPY_LOCATION {
                                pResource: std::mem::transmute_copy(buffer),
                                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                            };
                            list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                        }
                    }
                    if !to_read.is_empty() {
                        list.ResourceBarrier(&to_read);
                    }
                    crate::cardzones::layer_close(&list);
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        list.Close()?;
                        let cmd: ID3D12CommandList = list.cast()?;
                        if let Some(cmd) = gfx_batch.push(Some(cmd), crate::perf_flags::wddm_batch()) {
                            self.with_queue(crate::queues::GRAPHICS, |q| q.ExecuteCommandLists(&[cmd]));
                        }
                        Ok(())
                    })?;
                    Ok(())
                })()
            };
            if let Err(e) = sent {
                fail(format_args!("the texture events' uploads could not be sent ({e})"));
            }
            for (h, _) in &textures {
                h.set_sent(number);
            }
            keep_small(number, (lease, list), Vec::new());
            if !crate::perf_flags::wddm_batch() {
                self.card_sent(crate::queues::GRAPHICS);
            }
        }
        retire_unique_upload_buffers(
            drained.uploads.into_iter().filter_map(|upload| upload.buffer()),
        );
        for handle in drained.mirrors {
            crate::descriptor::mirror_now(handle);
        }
    }

    fn mips_send(&self, number: u64, gfx_batch: &mut PreludeBatch<Option<ID3D12CommandList>>) {
        use crate::mips::Op;
        use crate::texevents::Hosted;
        crate::mips::submission();
        crate::mips::compact::frame();
        let ops = crate::mips::take();
        if ops.is_empty() {
            return;
        }
        let _zone = leila_tracy::zone!("mips: the handles' copies");
        struct Seen {
            hosted: std::sync::Arc<Hosted>,
            texture: ID3D12Resource,
            state: D3D12_RESOURCE_STATES,
        }
        let key_of = |s: &Seen| std::sync::Arc::as_ptr(&s.hosted) as usize;
        let mut seen_index = MipsSeenIndex::new(mips_seen_index());
        let find = |seen: &mut Vec<Seen>, seen_index: &mut MipsSeenIndex, hosted: &std::sync::Arc<Hosted>| -> Option<usize> {
            let key = std::sync::Arc::as_ptr(hosted) as usize;
            if let Some(i) = seen_index.position(key, seen, key_of) {
                return Some(i);
            }
            let texture = hosted.texture(crate::texevents::Maker::Drain)?.clone();
            let state = if hosted.ready() { hosted.rest() } else { D3D12_RESOURCE_STATE_COPY_DEST };
            seen.push(Seen { hosted: hosted.clone(), texture, state });
            seen_index.note(seen.len() - 1, seen, key_of);
            Some(seen.len() - 1)
        };
        fn move_to(seen: &mut [Seen], i: usize, state: D3D12_RESOURCE_STATES, barriers: &mut Vec<D3D12_RESOURCE_BARRIER>) {
            if seen[i].state != state {
                barriers.push(transition(&seen[i].texture, seen[i].state, state));
                seen[i].state = state;
            }
        }
        self.graphics_send(crate::queues::SEND_MIP_HANDLES, |_| false);
        let Some((lease, list)) = self.small_list() else {
            fail(format_args!("no host list for the mip handles' copies"));
        };
        crate::cardzones::layer(&list, true, "layer: mip handles' copies");
        let mut seen: Vec<Seen> = Vec::new();
        let mut shows = Vec::new();
        let mut buffers = Vec::new();
        let mut gpu_holds = Vec::new();
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                let mut barriers = Vec::new();
                for op in &ops {
                    match op {
                        Op::Upload { into, buffer, copies } => {
                            buffers.push(buffer.clone());
                            let Some(i) = find(&mut seen, &mut seen_index, into) else { continue };
                            move_to(&mut seen, i, D3D12_RESOURCE_STATE_COPY_DEST, &mut barriers);
                            if !barriers.is_empty() {
                                list.ResourceBarrier(&std::mem::take(&mut barriers));
                            }
                            for &(subresource, footprint) in copies {
                                let to = D3D12_TEXTURE_COPY_LOCATION {
                                    pResource: std::mem::transmute_copy(&seen[i].texture),
                                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
                                };
                                let from = D3D12_TEXTURE_COPY_LOCATION {
                                    pResource: std::mem::transmute_copy(buffer),
                                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                                };
                                list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                            }
                        }
                        Op::GpuUpload { into, subresource, prepared } => {
                            buffers.push(prepared.raw.clone());
                            gpu_holds.push((prepared.output.clone(), prepared.scratch_hold()));
                            let Some(i) = find(&mut seen, &mut seen_index, into) else { continue };
                            move_to(&mut seen, i, D3D12_RESOURCE_STATE_COPY_DEST, &mut barriers);
                            if !barriers.is_empty() {
                                list.ResourceBarrier(&std::mem::take(&mut barriers));
                            }
                            crate::detile_gpu::record(&list, prepared);
                            let to = D3D12_TEXTURE_COPY_LOCATION {
                                pResource: std::mem::transmute_copy(&seen[i].texture),
                                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: *subresource },
                            };
                            let from = D3D12_TEXTURE_COPY_LOCATION {
                                pResource: std::mem::transmute_copy(&prepared.output),
                                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: prepared.footprint },
                            };
                            list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                            list.ResourceBarrier(&[transition(
                                &prepared.output,
                                D3D12_RESOURCE_STATE_COPY_SOURCE,
                                D3D12_RESOURCE_STATE_COMMON,
                            )]);
                        }
                        Op::Copy { from, into, subresources } => {
                            let (Some(f), Some(i)) = (find(&mut seen, &mut seen_index, from), find(&mut seen, &mut seen_index, into)) else {
                                continue;
                            };
                            if f == i {
                                static SAID: std::sync::atomic::AtomicBool =
                                    std::sync::atomic::AtomicBool::new(false);
                                if !SAID.swap(true, Ordering::Relaxed) {
                                    tracing::error!("mips_send: skipping invalid same-resource Op::Copy (said once)");
                                }
                                debug_assert_ne!(f, i, "mips_send: Op::Copy endpoints must be distinct textures");
                                continue;
                            }
                            move_to(&mut seen, f, D3D12_RESOURCE_STATE_COPY_SOURCE, &mut barriers);
                            move_to(&mut seen, i, D3D12_RESOURCE_STATE_COPY_DEST, &mut barriers);
                            if !barriers.is_empty() {
                                list.ResourceBarrier(&std::mem::take(&mut barriers));
                            }
                            for &(source, destination) in subresources {
                                let to = D3D12_TEXTURE_COPY_LOCATION {
                                    pResource: std::mem::transmute_copy(&seen[i].texture),
                                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: destination },
                                };
                                let from = D3D12_TEXTURE_COPY_LOCATION {
                                    pResource: std::mem::transmute_copy(&seen[f].texture),
                                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: source },
                                };
                                list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                            }
                        }
                        Op::Shows { handle, hosted } => {
                            let _ = find(&mut seen, &mut seen_index, hosted);
                            shows.push((*handle, hosted.clone()));
                        }
                    }
                }
                for i in 0..seen.len() {
                    let rest = seen[i].hosted.rest();
                    move_to(&mut seen, i, rest, &mut barriers);
                }
                if !barriers.is_empty() {
                    list.ResourceBarrier(&barriers);
                }
                crate::cardzones::layer_close(&list);
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    list.Close()?;
                    let cmd: ID3D12CommandList = list.cast()?;
                    if let Some(cmd) = gfx_batch.push(Some(cmd), crate::perf_flags::wddm_batch()) {
                        self.with_queue(crate::queues::GRAPHICS, |q| q.ExecuteCommandLists(&[cmd]));
                    }
                    Ok(())
                })?;
                Ok(())
            })()
        };
        if let Err(e) = sent {
            fail(format_args!("the mip handles' copies could not be sent ({e})"));
        }
        for s in &seen {
            s.hosted.drained();
        }
        for (handle, hosted) in &shows {
            hosted.set_sent(number);
            crate::texevents::handle_sent(*handle, hosted);
            crate::mips::sent(*handle);
        }
        keep_small(number, (lease, list), Vec::new());
        if !crate::perf_flags::wddm_batch() {
            self.card_sent(crate::queues::GRAPHICS);
        }
        retire_unique_upload_buffers(buffers);
        let (gpu_holds, _) = dedup_buffers_by_key(
            gpu_holds,
            |(buffer, _)| buffer.as_raw() as usize,
            |(buffer, _)| usize::try_from(unsafe { buffer.GetDesc() }.Width).unwrap_or(usize::MAX),
        );
        for hold in gpu_holds {
            retire(hold);
        }
        drop(seen);
        drop(ops);
        let handles: Vec<u64> = shows.into_iter().map(|(handle, _)| handle).collect();
        let slots = crate::texevents::slots_showing_batch(&handles);
        crate::mips::remade(slots.len() as u64);
        for slot in slots {
            crate::descriptor::remake(slot, crate::descriptor::host::By::Drain);
        }
    }

    fn object_send(
        &self,
        number: u64,
        gfx_batch: &mut PreludeBatch<Option<ID3D12CommandList>>,
        prefix: Option<(&mut Vec<Option<ID3D12CommandList>>, &mut scopes::Scopes)>,
    ) {
        let _zone = leila_tracy::zone!("object_send");
        let uploads = crate::texevents::take_objects();
        if uploads.is_empty() {
            objectstage::rest();
            return;
        }
        self.graphics_send(crate::queues::SEND_OBJECT_TEXTURES, |t| uploads.iter().any(|u| t.textures.contains_key(&(std::sync::Arc::as_ptr(&u.host) as usize))));
        let prefix = prefix.filter(|_| uploads.iter().all(|u| {
            u.host.layouts().iter().all(|&(_, layout)| upload_layout_can_join(layout))
        }));
        let joined = prefix.is_some();
        let mut seen = std::collections::BTreeSet::new();
        let mut to_copy = Vec::new();
        let mut back = Vec::new();
        for u in &uploads {
            if !seen.insert(std::sync::Arc::as_ptr(&u.host) as usize) {
                continue;
            }
            if joined {
                for (sub, layout) in u.host.layouts() {
                    let [enter, leave] = crate::barriers::around(
                        &u.host.texture, sub, layout, crate::barriers::ACCESS_COPY_DEST,
                    );
                    to_copy.push(enter);
                    back.push(leave);
                }
            } else {
                let (there, from) = crate::barriers::bracket(&u.host, crate::barriers::ACCESS_COPY_DEST);
                to_copy.extend(there);
                back.extend(from);
            }
        }
        let Some((lease, list)) = self.small_list() else {
            fail(format_args!("no host list for the texture events' uploads into texture objects"));
        };
        let staged = if joined { objectstage::send(self, number, &uploads) } else { None };
        crate::cardzones::layer(&list, !joined, "layer: uploads into texture objects");
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                crate::barriers::record_textures(&list, &to_copy);
                for (i, u) in uploads.iter().enumerate() {
                    let staged = staged.as_ref().filter(|_| u.lease.is_none());
                    let source = staged.map_or(&u.buffer, |s| &s.buffer);
                    for &(subresource, mut footprint) in &u.copies {
                        if let Some(staged) = staged {
                            footprint.Offset = staged.place(i, footprint.Offset, u.at);
                        }
                        let to = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(&u.host.texture),
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
                        };
                        let from = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(source),
                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                        };
                        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                    }
                }
                crate::barriers::record_textures(&list, &back);
                crate::cardzones::layer_close(&list);
                crate::submitzones::host(|| -> windows::core::Result<()> {
                    list.Close()?;
                    let cmd: ID3D12CommandList = list.cast()?;
                    if let Some((lists, scopes)) = prefix {
                        scopes.upload(seen.iter().copied());
                        lists.push(Some(cmd));
                    } else if let Some(cmd) = gfx_batch.push(Some(cmd), crate::perf_flags::wddm_batch()) {
                        self.with_queue(crate::queues::GRAPHICS, |q| q.ExecuteCommandLists(&[cmd]));
                    }
                    Ok(())
                })?;
                Ok(())
            })()
        };
        if let Err(e) = sent {
            fail(format_args!("the texture events' uploads into texture objects could not be sent ({e})"));
        }
        keep_small(number, (lease, list), Vec::new());
        if !joined && !crate::perf_flags::wddm_batch() {
            self.card_sent(crate::queues::GRAPHICS);
        }
        for u in uploads {
            retire(u.buffer);
            retire(u.host);
            if let Some(lease) = u.lease {
                retire(lease);
            }
        }
    }

    fn flush_prelude_batch(&self, batch: &mut PreludeBatch<Option<ID3D12CommandList>>) {
        if batch.is_empty() {
            return;
        }
        let lists = batch.take();
        let saved = prelude_batch_saved(lists.len());
        crate::submitzones::host(|| {
            self.with_queue(crate::queues::GRAPHICS, |q| {
                unsafe { q.ExecuteCommandLists(&lists) }
            });
        });
        if saved != 0 {
            WDDM_BATCH_SAVED.fetch_add(saved, Ordering::Relaxed);
        }
        self.card_sent(crate::queues::GRAPHICS);
    }

    fn card_sent(&self, queue: usize) {
        self.card_sent_at(queue, None, crate::feed::Sent::Around);
    }

    pub(crate) fn runs_dry(&self, left: u64) -> bool {
        let not_run: u64 = (0..2)
            .map(|q| {
                let sent = self.signalled[q].load(Ordering::Acquire);
                sent.saturating_sub(unsafe { self.fences[q].GetCompletedValue() })
            })
            .sum();
        not_run <= left
    }

    fn card_sent_at(&self, queue: usize, host_value: Option<u64>, what: crate::feed::Sent) {
        if what == crate::feed::Sent::Graphics {
            crate::cardpace::sent();
        }
        let Some(clock) = self.card_clock() else {
            return;
        };
        let _host = crate::submitzones::within(crate::submitzones::Kind::Host);
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(value) = state.sent[queue].advance(host_value.filter(|_| submit_tight())) {
            let _ = if queue == crate::queues::GRAPHICS {
                self.signal_graphics(&clock.fences[queue], value, false)
            } else {
                self.with_queue(queue, |q| unsafe { q.Signal(&clock.fences[queue], value) })
            };
        }
        if state.idle[queue].take().is_some() {
            if let Some((since, worked_then, waited_then)) = state.none.take() {
                let us = since.elapsed().as_micros() as u64;
                CARD_CLOCK_US[0].fetch_add(us, Ordering::Relaxed);
                crate::feed::idle_ended(what, us, crate::feed::waited().saturating_sub(waited_then));
                CARD_CLOCK_US[1].fetch_add(worked().saturating_sub(worked_then), Ordering::Relaxed);
            }
            clock_both(&mut state);
        }
        drop(state);
        clock.sent[queue].notify_one();
    }

    pub(crate) fn card_ready(&self) -> bool {
        static READY: OnceLock<bool> = OnceLock::new();
        *READY.get_or_init(|| match self.make_card_work() {
            Ok(work) => {
                *CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()) = Some(work);
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "copies in the card's memory: off; the compare pass could not be made");
                false
            }
        })
    }

    fn make_card_work(&self) -> windows::core::Result<CardWork> {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let source = CARD_COMPARE_WIDE;
        let compiled = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                windows::core::s!("card compare"),
                None,
                None,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        if let Err(e) = compiled {
            if let Some(errors) = errors {
                let text = unsafe {
                    std::slice::from_raw_parts(
                        errors.GetBufferPointer().cast::<u8>(),
                        errors.GetBufferSize(),
                    )
                };
                tracing::warn!("card compare: its shader did not compile: {}", String::from_utf8_lossy(text));
            }
            return Err(e);
        }
        let code = code.ok_or_else(windows::core::Error::empty)?;
        let list = || self.own_pair().ok_or_else(windows::core::Error::empty);
        const RESULTS: u64 = 1 << 20;
        let (differs, data) = self.shared_buffer(Pool::ReadBack, RESULTS).ok_or_else(windows::core::Error::empty)?;
        name(&differs, || "card compare results".into());
        let root = card_compare_root_signature(&self.device)?;
        unsafe {
            let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
            let pso: ID3D12PipelineState = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: bytes.as_ptr().cast(),
                    BytecodeLength: bytes.len(),
                },
                ..Default::default()
            })?;
            Ok(CardWork {
                sync: vec![list()?],
                check: vec![list()?],
                fetch: list()?,
                root,
                pso,
                differs: (differs, data as usize, RESULTS),
                fetched: None,
                taken: 0,
                out: 0,
                inflight: if inflight_fetch() { self.make_card_inflight(RESULTS) } else { None },
            })
        }
    }

    fn make_card_inflight(&self, results: u64) -> Option<CardInflight> {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        let made = (|| -> windows::core::Result<CardInflight> {
            let mut code: Option<ID3DBlob> = None;
            unsafe {
                D3DCompile(
                    CARD_FETCH.as_ptr().cast(),
                    CARD_FETCH.len(),
                    windows::core::s!("card fetch in flight"),
                    None,
                    None,
                    windows::core::s!("main"),
                    windows::core::s!("cs_5_1"),
                    0,
                    0,
                    &mut code,
                    None,
                )?;
            }
            let code = code.ok_or_else(windows::core::Error::empty)?;
            let slots = inflight_slots(INFLIGHT_FETCH_BYTES);
            let (table, table_data) =
                self.shared_buffer(Pool::ReadBack, 4 + results).ok_or_else(windows::core::Error::empty)?;
            name(&table, || "card fetch in flight: tickets".into());
            let fetched_bytes = u64::from(slots) * INFLIGHT_SLOT;
            let (fetched, fetched_data) =
                self.shared_buffer(Pool::ReadBack, fetched_bytes).ok_or_else(windows::core::Error::empty)?;
            name(&fetched, || "card fetch in flight: pieces".into());
            unsafe { table_data.cast::<u32>().write_volatile(0) };
            let root = card_fetch_root_signature(&self.device)?;
            unsafe {
                let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
                let pso: ID3D12PipelineState = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: bytes.as_ptr().cast(),
                        BytecodeLength: bytes.len(),
                    },
                    ..Default::default()
                })?;
                Ok(CardInflight {
                    root,
                    pso,
                    table: (table, table_data as usize, 4 + results),
                    fetched: (fetched, fetched_data as usize, slots),
                    landed: 0,
                    brought: Vec::new(),
                })
            }
        })();
        match made {
            Ok(inflight) => {
                tracing::debug!(
                    slots = inflight.fetched.2,
                    "card copies' pieces: flagged ones are fetched inside their flights"
                );
                Some(inflight)
            }
            Err(e) => {
                tracing::warn!(error = %e, "card copies' pieces: no fetch inside flights; they are fetched after their flight lands");
                None
            }
        }
    }

    fn card_before(&self, _runs: &[&HostList], back: &[Declared], flown: bool, compute: bool) -> Option<CardPlan> {
        let _zone = leila_tracy::zone!("card_before: copies in the card's memory up");
        use std::sync::Arc;
        let declared: Vec<Declared> = back.iter().filter(|(s, _)| s.carded()).map(|(s, r)| (s.clone(), r.clone())).collect();
        let air = self
            .flights(crate::queues::COMPUTE, 0, |flights, waited| {
                let live: Vec<_> = flights.iter().filter(|f| f.0 > waited).collect();
                let latest = live.last()?.0;
                let mut named: Option<FastSet<usize>> = Some(FastSet::default());
                for (_, t) in &live {
                    match (t, named.as_mut()) {
                        (Some(t), Some(n)) => n.extend(
                            t.held.iter().chain(t.reads.keys()).chain(t.writes.keys()).chain(t.steps.keys()).chain(t.card.iter()).copied(),
                        ),
                        _ => named = None,
                    }
                }
                Some((latest, named))
            })
            .flatten();
        let mut order = late().then(|| QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
        let sent_as = match order.as_mut() {
            Some(order) => {
                **order += 1;
                **order
            }
            None => 0,
        };
        let mut dirty = crate::shadow::card_dirty(sent_as);
        let copies = CARD_COPIES.with(|c| std::mem::take(&mut *c.borrow_mut()));
        if declared.is_empty() && dirty.is_empty() && copies.is_empty() {
            return None;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let work = work.as_mut()?;
        let mut whole: Vec<Arc<crate::shadow::Shadow>> = Vec::new();
        for (shadow, _) in &declared {
            if shadow.card_make_before(|size| {
                let before = self.uav_buffer(Pool::Copies, crate::shadow::card_hash_bytes(size))?;
                name(&before, || "title buffer on the card, hashes of its pieces".into());
                Some(before)
            }) {
                whole.push(shadow.clone());
                if !dirty.iter().any(|(s, _)| Arc::ptr_eq(s, shadow)) {
                    dirty.push((shadow.clone(), Vec::new()));
                }
            }
        }
        if !dirty.is_empty() || !copies.is_empty() {
            self.sends_made.store(true, Ordering::Relaxed);
        }
        if let Some((latest, named)) = &air
            && (!dirty.is_empty() || !copies.is_empty())
        {
            let key = |s: &Arc<crate::shadow::Shadow>| Arc::as_ptr(s) as usize;
            let touches = named.as_ref().is_none_or(|n| {
                dirty.iter().map(|(s, _)| key(s)).any(|k| n.contains(&k))
                    || copies.iter().any(|c| n.contains(&key(&c.src)) || n.contains(&key(&c.dst)))
            });
            let why = if touches { crate::queues::WHY_SEND } else { crate::queues::WHY_UNTOLD };
            if self.order(crate::queues::GRAPHICS, *latest, why) && !touches {
                crate::queues::untold_send(crate::queues::SEND_COPIES);
            }
        }
        if !copies.is_empty() {
            self.behind_copies(crate::queues::GRAPHICS);
        }
        let mut used: Vec<(bool, Prelude)> = Vec::new();
        let merge_copies = !dirty.is_empty()
            && !copies.is_empty()
            && copies.iter().all(|c| {
                !dirty.iter().any(|(s, _)| Arc::ptr_eq(s, &c.src) || Arc::ptr_eq(s, &c.dst))
            });
        if !dirty.is_empty() {
            let Some(sync) = work.sync.pop().or_else(|| self.own_pair()) else {
                fail(format_args!("no host list to bring host copies in the card's memory up to date"));
            };
            let (allocator, list) = &sync;
            let recorded = unsafe {
                (|| -> windows::core::Result<()> {
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        allocator.Reset()?;
                        list.Reset(allocator, None)
                    })?;
                    crate::cardzones::layer(list, true, "layer: card copies brought up to date");
                    let record_uploads = |shadow: &crate::shadow::Shadow, staging: &ID3D12Resource, ranges: &[(usize, usize)]| {
                        for &(a, b) in ranges {
                            list.CopyBufferRegion(&shadow.buffer, a as u64, staging, a as u64, (b - a) as u64);
                            crate::shadow::count_card_stat(0, (b - a) as u64);
                        }
                        crate::shadow::count_card_stat(1, ranges.len() as u64);
                    };
                    let mut barriers = Vec::new();
                    for (shadow, ranges) in &dirty {
                        let Some((staging, before, _)) = shadow.card_sides() else {
                            continue;
                        };
                        record_uploads(shadow, staging, ranges);
                        if before.is_some() && !ranges.is_empty() {
                            barriers.push(transition(
                                &shadow.buffer,
                                D3D12_RESOURCE_STATE_COPY_DEST,
                                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                            ));
                        }
                    }
                    if !barriers.is_empty() {
                        list.ResourceBarrier(&barriers);
                    }
                    let mut hash_bound = false;
                    for (shadow, ranges) in &dirty {
                        let Some((_, before, size)) = shadow.card_sides() else {
                            continue;
                        };
                        let Some(before) = before else {
                            continue;
                        };
                        let is_whole = whole.iter().any(|s| Arc::ptr_eq(s, shadow));
                        if !is_whole && ranges.is_empty() {
                            continue;
                        }
                        if !hash_bound {
                            list.SetComputeRootSignature(&work.root);
                            list.SetPipelineState(&work.pso);
                            list.SetComputeRootUnorderedAccessView(3, work.differs.0.GetGPUVirtualAddress());
                            hash_bound = true;
                        }
                        list.SetComputeRootShaderResourceView(1, shadow.buffer.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                        if is_whole {
                            let run = shadow.card_run(0, usize::MAX);
                            CARD_PASSES[0].fetch_add(1, Ordering::Relaxed);
                            CARD_PASSES[1].fetch_add(u64::from(run.pieces), Ordering::Relaxed);
                            let constants = [run.first, run.skew, size as u32, run.pieces, 0, 0];
                            list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
                            list.Dispatch(run.pieces, 1, 1);
                        } else {
                            let mut total_pieces = 0u64;
                            for &(a, b) in ranges {
                                let run = shadow.card_run(a, b);
                                total_pieces += u64::from(run.pieces);
                                let constants = [run.first, run.skew, size as u32, run.pieces, 0, 0];
                                list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
                                list.Dispatch(run.pieces, 1, 1);
                            }
                            CARD_PASSES[0].fetch_add(ranges.len() as u64, Ordering::Relaxed);
                            CARD_PASSES[1].fetch_add(total_pieces, Ordering::Relaxed);
                        }
                    }
                    if merge_copies {
                        for c in &copies {
                            list.CopyBufferRegion(&c.dst.buffer, c.to, &c.src.buffer, c.from, c.len);
                        }
                    }
                    crate::cardzones::layer_close(list);
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        list.Close()?;
                        let cmd: ID3D12CommandList = list.cast()?; self.with_queue(crate::queues::GRAPHICS, |q| q.ExecuteCommandLists(&[Some(cmd)]));
                        Ok(())
                    })?;
                    Ok(())
                })()
            };
            if let Err(e) = recorded {
                fail(format_args!("host copies in the card's memory could not be brought up to date ({e})"));
            }
            self.card_sent(crate::queues::GRAPHICS);
            used.push((false, sync));
        }
        if !copies.is_empty() && !merge_copies {
            let Some(sync) = work.sync.pop().or_else(|| self.own_pair()) else {
                fail(format_args!("no host list for copies between host copies on the card"));
            };
            let (allocator, list) = &sync;
            let recorded = unsafe {
                (|| -> windows::core::Result<()> {
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        allocator.Reset()?;
                        list.Reset(allocator, None)
                    })?;
                    crate::cardzones::layer(list, true, "layer: copies between card copies");
                    for c in &copies {
                        list.CopyBufferRegion(&c.dst.buffer, c.to, &c.src.buffer, c.from, c.len);
                    }
                    crate::cardzones::layer_close(list);
                    crate::submitzones::host(|| -> windows::core::Result<()> {
                        list.Close()?;
                        let cmd: ID3D12CommandList = list.cast()?; self.with_queue(crate::queues::GRAPHICS, |q| q.ExecuteCommandLists(&[Some(cmd)]));
                        Ok(())
                    })?;
                    Ok(())
                })()
            };
            if let Err(e) = recorded {
                fail(format_args!("copies between host copies on the card could not be sent ({e})"));
            }
            self.card_sent(crate::queues::GRAPHICS);
            used.push((false, sync));
        }
        let held: Vec<Arc<crate::shadow::Shadow>> = copies.into_iter().flat_map(|c| [c.src, c.dst]).collect();
        drop(order);
        let mut plan = CardPlan {
            ranges: Vec::new(),
            check: None,
            _synced: dirty.into_iter().map(|(shadow, _)| shadow).chain(held).collect(),
            lists: used,
            sent_as,
            inflight: false,
            inflight_landed: 0,
        };
        let mut at = work.taken;
        for (shadow, mut ranges) in declared {
            ranges.sort_unstable();
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for (from, to) in ranges {
                match spans.last_mut() {
                    Some(last) if from <= last.1 => last.1 = last.1.max(to),
                    _ => spans.push((from, to)),
                }
            }
            let twin = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            for (from, to) in spans {
                let Some(span) = shadow.card_span(from, to) else {
                    continue;
                };
                let compared = twin && u64::from(at + span.pieces) * 4 <= work.differs.2;
                plan.ranges.push(CardRange {
                    shadow: shadow.clone(),
                    declared: (from, to),
                    span,
                    at,
                    compared,
                });
                if compared {
                    at += span.pieces;
                }
            }
        }
        work.taken = at;
        if plan.ranges.iter().any(|r| r.compared) {
            let kind = if compute { D3D12_COMMAND_LIST_TYPE_COMPUTE } else { D3D12_COMMAND_LIST_TYPE_DIRECT };
            let found = work.check.iter().rposition(|(_, l)| unsafe { l.GetType() } == kind);
            let Some(check) = found.map(|at| work.check.swap_remove(at)).or_else(|| self.own_pair_of(kind)) else {
                fail(format_args!("no host list for the compare of host copies in the card's memory"));
            };
            let (allocator, list) = &check;
            let recorded = unsafe {
                (|| -> windows::core::Result<ID3D12CommandList> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    crate::cardzones::layer(list, false, "layer: compare of card copies");
                    scoped_uav_barriers(
                        list,
                        plan.ranges.iter().filter(|r| r.compared).map(|r| &r.shadow.buffer),
                    );
                    list.SetComputeRootSignature(&work.root);
                    list.SetPipelineState(&work.pso);
                    list.SetComputeRootUnorderedAccessView(3, work.differs.0.GetGPUVirtualAddress());
                    for r in plan.ranges.iter().filter(|r| r.compared) {
                        let Some((_, Some(before), size)) = r.shadow.card_sides() else {
                            continue;
                        };
                        let store = flown;
                        let constants = [r.span.first, r.span.skew, size as u32, r.span.pieces, r.at * 4, if store { 2 } else { 1 }];
                        list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
                        list.SetComputeRootShaderResourceView(1, r.shadow.buffer.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                        list.Dispatch(r.span.pieces, 1, 1);
                        CARD_PASSES[2].fetch_add(1, Ordering::Relaxed);
                    }
                    if flown && let Some(inflight) = &work.inflight {
                        scoped_uav_barriers(list, [&work.differs.0]);
                        list.SetComputeRootSignature(&inflight.root);
                        list.SetPipelineState(&inflight.pso);
                        list.SetComputeRootUnorderedAccessView(2, work.differs.0.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(3, inflight.table.0.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(4, inflight.fetched.0.GetGPUVirtualAddress());
                        let mut every = true;
                        for r in plan.ranges.iter().filter(|r| r.compared) {
                            let Some((_, Some(_), size)) = r.shadow.card_sides() else {
                                every = false;
                                continue;
                            };
                            let groups = r.span.pieces.clamp(1, 65535);
                            let constants =
                                [r.span.first, r.span.skew, size as u32, r.span.pieces, r.at * 4, inflight.landed, inflight.fetched.2, groups];
                            list.SetComputeRoot32BitConstants(0, 8, constants.as_ptr().cast(), 0);
                            list.SetComputeRootShaderResourceView(1, r.shadow.buffer.GetGPUVirtualAddress());
                            list.Dispatch(groups, 1, 1);
                        }
                        plan.inflight = every;
                        plan.inflight_landed = inflight.landed;
                    }
                    crate::cardzones::layer_close(list);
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
        work.out += 1;
        Some(plan)
    }

    fn card_results_low(&self) -> bool {
        CARD_WORK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|work| u64::from(work.taken) * 8 > work.differs.2)
    }

    fn card_done(&self, plan: CardPlan) {
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        for (check, list) in plan.lists {
            if check { work.check.push(list) } else { work.sync.push(list) }
        }
        work.out = work.out.saturating_sub(1);
        if !late() || work.out == 0 {
            work.taken = 0;
        }
    }

    fn make_relay_fetch(&self) -> Option<RelayFetch> {
        let list = self.own_pair()?;
        unsafe {
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
            let event = CreateEventW(None, false, false, None).ok()?;
            Some(RelayFetch {
                list,
                fence,
                event,
                sent: 0,
                buffer: None,
            })
        }
    }

    pub(crate) fn read_now(
        &self,
        texture: &ID3D12Resource,
        parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
        total: u64,
    ) -> Option<Vec<u8>> {
        struct Own {
            list: Prelude,
            fence: ID3D12Fence,
            event: HANDLE,
            sent: u64,
        }
        unsafe impl Send for Own {}
        static OWN: Mutex<Option<Own>> = Mutex::new(None);
        let _zone = leila_tracy::zone!("mips: a level read back");
        let mut own = OWN.lock().unwrap_or_else(|e| e.into_inner());
        if own.is_none() {
            let list = self.own_pair()?;
            *own = unsafe {
                let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                let event = CreateEventW(None, false, false, None).ok()?;
                Some(Own { list, fence, event, sent: 0 })
            };
        }
        let o = own.as_mut()?;
        let buffer = self.read_back_buffer(Pool::ReadBack, total)?;
        o.sent += 1;
        let ((allocator, list), fence, event, sent) = (&o.list, &o.fence, o.event, o.sent);
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                allocator.Reset()?;
                list.Reset(allocator, None)?;
                for (sub, footprint) in parts {
                    let to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&buffer),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
                    };
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(texture),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: *sub },
                    };
                    list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                }
                list.Close()?;
                self.with_queue(crate::queues::GRAPHICS, |graphics| -> windows::core::Result<()> {
                    graphics.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
                    graphics.Signal(fence, sent)
                })?;
                self.card_sent(crate::queues::GRAPHICS);
                fence.SetEventOnCompletion(sent, event)?;
                let _waiting = leila_tracy::zone!("wait: the card (a level read back)");
                wait_card(event, "a mip level read back");
                Ok(())
            })()
        };
        if let Err(e) = ran {
            tracing::warn!(error = %e, "mips: a level could not be read back from the card");
            return None;
        }
        let mut data = std::ptr::null_mut();
        let read = D3D12_RANGE { Begin: 0, End: total as usize };
        let written = D3D12_RANGE::default();
        unsafe {
            buffer.Map(0, Some(&raw const read), Some(&mut data)).ok()?;
            let bytes = std::slice::from_raw_parts(data.cast::<u8>(), total as usize).to_vec();
            buffer.Unmap(0, Some(&raw const written));
            Some(bytes)
        }
    }

    fn relay_card_back(&self, plans: &[&CardPlan], fetch: &mut Option<RelayFetch>) {
        let _zone = leila_tracy::zone!("relay: card copies back");
        if inflight_fetch() {
            let landed = self.relay_card_inflight(plans);
            inflight_tickets_landed(plans);
            if landed {
                return;
            }
        }
        let differs = {
            let work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
            work.as_ref().map(|work| (work.differs.1, (work.differs.2 / 4) as usize))
        };
        let mut pieces: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        if let Some((differs, dwords)) = differs {
            let differs = unsafe { std::slice::from_raw_parts(differs as *const u32, dwords) };
            let mut seen = std::collections::HashSet::new();
            for plan in plans {
                let flags: Vec<(usize, u32, bool)> = plan
                    .ranges
                    .iter()
                    .flat_map(|r| {
                        (0..r.span.pieces).map(move |p| {
                            let flagged = !r.compared || differs.get((r.at + p) as usize).is_none_or(|&d| d != 0);
                            (std::sync::Arc::as_ptr(&r.shadow) as usize, r.span.first + p, flagged)
                        })
                    })
                    .collect();
                let fetched = flagged_pieces(&flags);
                for r in &plan.ranges {
                    let copy = std::sync::Arc::as_ptr(&r.shadow) as usize;
                    for p in 0..r.span.pieces {
                        if !fetched.contains(&(copy, r.span.first + p)) {
                            continue;
                        }
                        let (lo, hi) = r.shadow.card_piece(&r.span, p);
                        if lo < hi && seen.insert((copy, lo, hi)) {
                            pieces.push((r.shadow.clone(), lo, hi, total));
                            total += (hi - lo) as u64;
                        }
                    }
                    crate::shadow::count_card_stat(2, u64::from(r.span.pieces));
                }
            }
        }
        if pieces.is_empty() {
            if inflight_fetch() {
                if let Some(last) = plans.iter().map(|p| p.sent_as).max() {
                    crate::shadow::relay_fetched(last);
                }
                return;
            }
            crate::shadow::relay_fetched(*QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
            return;
        }
        if inflight_fetch() {
            INFLIGHT_STATS[3].fetch_add(1, Ordering::Relaxed);
        }
        if fetch.is_none() {
            *fetch = self.make_relay_fetch();
        }
        let Some(f) = fetch.as_mut() else {
            fail(format_args!("no list, fence or event to fetch what shaders wrote to the card's memory"));
        };
        if f.buffer.as_ref().is_none_or(|b| b.2 < total) {
            let size = total.next_multiple_of(16 << 20);
            f.buffer = self.shared_buffer(Pool::ReadBack, size).map(|(buffer, data)| (buffer, data as usize, size));
        }
        let Some((buffer, data, _)) = f.buffer.clone() else {
            fail(format_args!("no memory to fetch what shaders wrote to the card's memory ({total} bytes)"));
        };
        f.sent += 1;
        let ((allocator, list), fence, event, sent) = (f.list.clone(), f.fence.clone(), f.event, f.sent);
        let waiting = std::time::Instant::now();
        let ran = unsafe {
            (|| -> windows::core::Result<u64> {
                allocator.Reset()?;
                list.Reset(&allocator, None)?;
                for (shadow, lo, hi, at) in &pieces {
                    list.CopyBufferRegion(&buffer, *at, &shadow.buffer, *lo as u64, (*hi - *lo) as u64);
                }
                list.Close()?;
                let lists = [Some(list.cast::<ID3D12CommandList>()?)];
                let order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                self.order(
                    crate::queues::GRAPHICS,
                    self.signalled[crate::queues::COMPUTE].load(Ordering::Acquire),
                    crate::queues::WHY_SEND,
                );
                self.with_queue(crate::queues::GRAPHICS, |graphics| -> windows::core::Result<()> {
                    graphics.ExecuteCommandLists(&lists);
                    graphics.Signal(&fence, sent)
                })?;
                {
                    let mut mark = RELAY_FETCH.lock().unwrap_or_else(|e| e.into_inner());
                    let told = mark.as_ref().map_or(0, |m| m.told);
                    *mark = Some(FetchMark { fence: fence.clone(), value: sent, told });
                }
                let after = *order;
                drop(order);
                self.card_sent(crate::queues::GRAPHICS);
                fence.SetEventOnCompletion(sent, event)?;
                let waiting = leila_tracy::zone!("wait: the card (card copies fetched)");
                wait_card(event, "the relay's fetch");
                drop(waiting);
                Ok(after)
            })()
        };
        let after = match ran {
            Ok(after) => after,
            Err(e) => fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e})")),
        };
        if inflight_fetch()
            && after > 1
            && let Some(inflight) = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|w| w.inflight.as_mut())
        {
            inflight.brought.extend(pieces.iter().map(|(shadow, lo, hi, _)| (shadow.clone(), *lo, *hi, after - 1)));
        }
        let us = waiting.elapsed().as_micros() as u64;
        RELAY_STATS[3].fetch_add(us, Ordering::Relaxed);
        {
            crate::shadow::count_card_stat(3, pieces.len() as u64);
            crate::shadow::count_card_stat(4, total);
            crate::shadow::count_card_stat(5, 1);
            crate::shadow::count_card_stat(6, us);
        }
        for chunk in pieces.chunk_by(|a, b| std::sync::Arc::ptr_eq(&a.0, &b.0)) {
            chunk[0].0.opening(chunk.iter().map(|(_, lo, hi, _)| (*lo, *hi - *lo)));
        }
        let mut title = Vec::new();
        let mut written = 0;
        for (shadow, lo, hi, at) in &pieces {
            let gpu = unsafe { std::slice::from_raw_parts((data + *at as usize) as *const u8, hi - lo) };
            let merged = shadow.card_merge_relay(*lo, gpu, after, &mut title);
            written += merged;
        }
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        let landed = plans.iter().map(|p| p.sent_as).max();
        crate::shadow::relay_fetched(fallback_fetched_mark(inflight_fetch(), after, landed));
    }

    fn relay_card_inflight(&self, plans: &[&CardPlan]) -> bool {
        let _zone = leila_tracy::zone!("relay: card copies fetched in flight");
        use std::sync::Arc;
        type Piece = (Arc<crate::shadow::Shadow>, usize, usize, usize, u64);
        let mut pieces: Vec<Piece> = Vec::new();
        {
            let work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
            let Some(work) = work.as_ref() else {
                return false;
            };
            let Some(inflight) = &work.inflight else {
                return false;
            };
            let dwords = (work.differs.2 / 4) as usize;
            let (differs, table) = unsafe {
                (
                    std::slice::from_raw_parts(work.differs.1 as *const u32, dwords),
                    std::slice::from_raw_parts((inflight.table.1 as *const u32).add(1), dwords),
                )
            };
            let slots = inflight.fetched.2;
            for plan in plans {
                if plan.ranges.is_empty() {
                    continue;
                }
                if !plan.inflight || plan.ranges.iter().any(|r| !r.compared) {
                    return false;
                }
                let mut tickets: std::collections::HashMap<(usize, u32), u32> = std::collections::HashMap::new();
                let mut flags: Vec<(usize, u32, bool)> = Vec::new();
                for r in &plan.ranges {
                    let copy = Arc::as_ptr(&r.shadow) as usize;
                    for p in 0..r.span.pieces {
                        let at = (r.at + p) as usize;
                        let (Some(&flag), Some(&entry)) = (differs.get(at), table.get(at)) else {
                            return false;
                        };
                        if flag != 0 {
                            if entry == INFLIGHT_NONE {
                                return false;
                            }
                            if !inflight_gets_slot(entry, plan.inflight_landed, slots) {
                                INFLIGHT_STATS[2].fetch_add(1, Ordering::Relaxed);
                                return false;
                            }
                            tickets.insert((copy, r.span.first + p), entry);
                        }
                        flags.push((copy, r.span.first + p, flag != 0));
                    }
                }
                let fetched = flagged_pieces(&flags);
                let mut seen = std::collections::HashSet::new();
                for r in &plan.ranges {
                    let copy = Arc::as_ptr(&r.shadow) as usize;
                    for p in 0..r.span.pieces {
                        let piece = r.span.first + p;
                        if !fetched.contains(&(copy, piece)) {
                            continue;
                        }
                        let (lo, hi) = r.shadow.card_piece(&r.span, p);
                        if lo >= hi || !seen.insert((copy, lo, hi)) {
                            continue;
                        }
                        let from = inflight_piece_from(&r.span, p);
                        let Some(&k) = tickets.get(&(copy, piece)) else {
                            return false;
                        };
                        if lo < from || (hi - from) as u64 > INFLIGHT_SLOT {
                            return false;
                        }
                        let slot = inflight.fetched.1 + (k % slots) as usize * INFLIGHT_SLOT as usize;
                        let newer: Vec<(usize, usize)> = inflight
                            .brought
                            .iter()
                            .filter(|b| b.3 >= plan.sent_as && Arc::ptr_eq(&b.0, &r.shadow) && b.1 < hi && b.2 > lo)
                            .map(|b| (b.1, b.2))
                            .collect();
                        for (a, b) in crate::shadow::outside(lo, hi, newer) {
                            pieces.push((r.shadow.clone(), a, b, slot + (a - from), plan.sent_as));
                        }
                    }
                }
            }
        }
        let mut title = Vec::new();
        let (mut written, mut bytes) = (0, 0u64);
        for (shadow, lo, hi, at, after) in &pieces {
            let gpu = unsafe { std::slice::from_raw_parts(*at as *const u8, hi - lo) };
            written += shadow.card_merge_relay(*lo, gpu, *after, &mut title);
            bytes += (hi - lo) as u64;
        }
        for plan in plans {
            for r in &plan.ranges {
                crate::shadow::count_card_stat(2, u64::from(r.span.pieces));
            }
        }
        COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
        INFLIGHT_STATS[0].fetch_add(pieces.len() as u64, Ordering::Relaxed);
        INFLIGHT_STATS[1].fetch_add(bytes, Ordering::Relaxed);
        if let Some(last) = plans.iter().map(|p| p.sent_as).max() {
            crate::shadow::relay_fetched(last);
        }
        true
    }

    fn relay_land(&self, items: Vec<Late>, fetch: &mut Option<RelayFetch>) {
        let _zone = leila_tracy::zone!("relay: land flights");
        let landing = std::time::Instant::now();
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayLand);
        {
            let flights: Vec<&Flight> = items
                .iter()
                .filter_map(|l| match l {
                    Late::Run(flight) => Some(flight),
                    _ => None,
                })
                .collect();
            if !flights.is_empty() {
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    say_flights(&flights, "landing at the removal", 3, true);
                    let runs: Vec<&HostList> = flights.iter().flat_map(|f| f.order.iter().map(|&i| f.lists[i].host())).collect();
                    fail(format_args!(
                        "host GPU device removed after {} submissions sent ahead of {} lists{}{}",
                        flights.len(),
                        runs.len(),
                        self.removal_data(&runs),
                        last_notes(&runs)
                    ));
                }
                for flight in &flights {
                    for list in &flight.lists {
                        list.host().bundles_done();
                    }
                }
                let plans: Vec<&CardPlan> = flights.iter().filter_map(|f| f.card.as_ref()).collect();
                self.relay_card_back(&plans, fetch);
                let mut back: Vec<Declared> = Vec::new();
                for flight in &flights {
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
                relay_hand_back(&back);
                for flight in &flights {
                    release(flight);
                }
                COPY_BACK[0].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
                RELAY_STATS[0].fetch_add(1, Ordering::Relaxed);
                RELAY_STATS[1].fetch_add(flights.len() as u64, Ordering::Relaxed);
            }
        }
        let mut last = 0;
        let mut landed = Vec::new();
        for item in items {
            match item {
                Late::Run(mut flight) => {
                    last = flight.number;
                    for (run, &i) in flight.order.iter().enumerate() {
                        crate::cardzones::layers_landed(&mut flight.layers, run, flight.sent_at);
                        read_backs(flight.lists[i].host());
                        crate::cardzones::landed(flight.queue, flight.lists[i].host(), flight.sent_at);
                        crate::drawstat::landed(flight.lists[i].host());
                    }
                    crate::cardzones::layers_landed(&mut flight.layers, usize::MAX, flight.sent_at);
                    if let Some(card) = flight.card {
                        self.card_done(card);
                    }
                    landed.push((flight.lists, flight.order));
                }
                Late::Write(at, what, bytes, _) => what.write(at as *mut u8, bytes),
                Late::Signal(fence, value) => settle_late_signal(fence, value),
            }
        }
        if last > 0 {
            FINISHED.store(last, Ordering::SeqCst);
            presents_landed(last);
        }
        self.log_messages();
        {
            let mut line = line();
            let Line {
                line: items,
                written,
                by_copy,
                lists,
                settling,
                poke,
                landed: kept,
                in_hand,
                ..
            } = &mut *line;
            if !landed.is_empty() {
                let at = std::time::Instant::now();
                kept.extend(landed.into_iter().map(|(lists, order)| (at, lists, order)));
                let waiting: usize = kept.iter().map(|(_, lists, _)| lists.len()).sum();
                LAND_STATS[0].fetch_max(waiting as u64, Ordering::Relaxed);
            }
            in_hand.clear();
            written.clear();
            by_copy.clear();
            *lists = 0;
            for item in items.iter() {
                if let Late::Run(flight) = item {
                    *lists += flight.order.len().max(1);
                    for (shadow, r) in &flight.back {
                        let owner = std::sync::Arc::as_ptr(shadow) as usize;
                        by_copy.extend(r.iter().map(|&(a, b)| (owner, a, b)));
                    }
                    by_copy.extend(flight.backs.iter().map(|&(a, b)| (0, a, b)));
                    by_copy.extend(closed_in_line(&flight.closed));
                }
            }
            by_copy.retain(|&(_, a, b)| a < b);
            join_ranges(written, by_copy.iter().map(|&(_, a, b)| (a, b)));
            compact_copy_ranges(by_copy);
            in_air_changed(written, by_copy);
            *settling = false;
            *poke = true;
        }
        LINE_MOVED.notify_all();
        LINE_LANDED.notify_all();
        if last > 0 {
            bury(last);
        }
        RELAY_STATS[4].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
    }

    fn card_back(
        &self,
        plan: &CardPlan,
        submitted: &mut [u64; 2],
        seen: &mut std::collections::HashSet<(usize, usize, usize)>,
    ) {
        let _zone = leila_tracy::zone!("card copies back");
        if plan.ranges.is_empty() {
            return;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        let differs = unsafe { std::slice::from_raw_parts(work.differs.1 as *const u32, (work.differs.2 / 4) as usize) };
        let mut pieces: Vec<(usize, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        for (i, r) in plan.ranges.iter().enumerate() {
            for p in 0..r.span.pieces {
                if r.compared && differs[(r.at + p) as usize] == 0 {
                    continue;
                }
                let (lo, hi) = r.shadow.card_piece(&r.span, p);
                if lo < hi && seen.insert((std::sync::Arc::as_ptr(&r.shadow) as usize, lo, hi)) {
                    pieces.push((i, lo, hi, total));
                    total += (hi - lo) as u64;
                }
            }
            crate::shadow::count_card_stat(2, u64::from(r.span.pieces));
        }
        let mut written = vec![0usize; plan.ranges.len()];
        if !pieces.is_empty() {
            if work.fetched.as_ref().is_none_or(|f| f.2 < total) {
                let size = total.next_multiple_of(16 << 20);
                work.fetched =
                    self.shared_buffer(Pool::ReadBack, size).map(|(buffer, data)| (buffer, data as usize, size));
            }
            let Some((fetched, data, _)) = &work.fetched else {
                fail(format_args!("no memory to fetch what shaders wrote to the card's memory ({total} bytes)"));
            };
            let waiting = std::time::Instant::now();
            let (allocator, list) = &work.fetch;
            let ran = unsafe {
                (|| -> windows::core::Result<()> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    for &(i, lo, hi, at) in &pieces {
                        list.CopyBufferRegion(fetched, at, &plan.ranges[i].shadow.buffer, lo as u64, (hi - lo) as u64);
                    }
                    list.Close()?;
                    let cmd: ID3D12CommandList = list.cast()?; self.with_queue(crate::queues::GRAPHICS, |q| q.ExecuteCommandLists(&[Some(cmd)]));
                    self.card_sent(crate::queues::GRAPHICS);
                    let value = self.signal(submitted, crate::queues::GRAPHICS)?;
                    self.fences[crate::queues::GRAPHICS].SetEventOnCompletion(value, self.event)?;
                    let was_working = working(false);
                    wait_card(self.event, "a submission waited for at once");
                    stood(waiting);
                    working(was_working);
                    Ok(())
                })()
            };
            if let Err(e) = ran {
                fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e})"));
            }
            {
                crate::shadow::count_card_stat(3, pieces.len() as u64);
                crate::shadow::count_card_stat(4, total);
                crate::shadow::count_card_stat(5, 1);
                crate::shadow::count_card_stat(6, waiting.elapsed().as_micros() as u64);
            }
            for chunk in pieces.chunk_by(|a, b| a.0 == b.0) {
                plan.ranges[chunk[0].0].shadow.opening(chunk.iter().map(|&(_, lo, hi, _)| (lo, hi - lo)));
            }
            let mut title = Vec::new();
            for &(i, lo, hi, at) in &pieces {
                let gpu = unsafe { std::slice::from_raw_parts((*data + at as usize) as *const u8, hi - lo) };
                let merged = plan.ranges[i].shadow.card_merge(lo, gpu, &mut title);
                written[i] += merged;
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
        let _ = self.submit(runs, false, false, crate::queues::GRAPHICS, [0; 2]);
    }

    fn order(&self, queue: usize, value: u64, why: usize) -> bool {
        let mut waited = self.waited.lock().unwrap_or_else(|e| e.into_inner());
        if value <= waited[queue] || unsafe { self.fences[crate::queues::other(queue)].GetCompletedValue() } >= value {
            return false;
        }
        self.send_joined();
        if let Err(e) = self.with_queue(queue, |q| unsafe { q.Wait(&self.fences[crate::queues::other(queue)], value) }) {
            fail(format_args!("a host queue could not be told to wait for the other ({e})"));
        }
        waited[queue] = value;
        crate::queues::waited(queue, why);
        crate::cardzones::behind(queue, crate::cardzones::WAIT_OTHER);
        if let Some(clock) = self.card_clock() {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            let before = state.sent[queue];
            state.waits[queue].push_back((before, HeldAt::Other, value));
            drop(state);
            clock.waits[queue].notify_one();
        }
        true
    }

    pub(crate) fn queue_clock(&self, queue: usize) -> Option<(u64, u64)> {
        let (mut card, mut ours) = (0, 0);
        unsafe {
            self.queues[queue].GetClockCalibration(&mut card, &mut ours).ok()?;
            Some((card, self.queues[queue].GetTimestampFrequency().ok()?))
        }
    }

    pub(crate) fn queue_pix_set_marker(&self, kind: u32, name: &str) {
        let queue = crate::queues::for_kind(kind);
        let _guard = self.pix_queue_events[queue]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::pix::with_utf16_nul(name, |wide| {
            unsafe {
                self.queues[queue].SetMarker(
                    crate::pix::METADATA_UNICODE,
                    Some(wide.as_ptr().cast()),
                    (wide.len() * 2) as u32,
                );
            }
        });
    }

    fn queue_begin_event_raw(host_queue: &ID3D12CommandQueue, name: &str) {
        crate::pix::with_utf16_nul(name, |wide| {
            unsafe {
                host_queue.BeginEvent(
                    crate::pix::METADATA_UNICODE,
                    Some(wide.as_ptr().cast()),
                    (wide.len() * 2) as u32,
                );
            }
        });
    }

    fn queue_end_event_raw(host_queue: &ID3D12CommandQueue) {
        unsafe { host_queue.EndEvent() };
    }

    pub(crate) fn queue_pix_begin_event(
        &self,
        kind: u32,
        owner: u64,
        name: &str,
    ) -> crate::pix::BeginOutcome {
        let queue = crate::queues::for_kind(kind);
        let host_queue = &self.queues[queue];
        let mut stack = self.pix_queue_events[queue]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        stack.begin(owner, name, |n| Self::queue_begin_event_raw(host_queue, n))
    }

    pub(crate) fn queue_pix_end_event(&self, kind: u32, owner: u64) {
        let queue = crate::queues::for_kind(kind);
        let host_queue = &self.queues[queue];
        let mut stack = self.pix_queue_events[queue]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        stack.end(
            owner,
            |n| Self::queue_begin_event_raw(host_queue, n),
            || Self::queue_end_event_raw(host_queue),
        );
    }

    pub(crate) fn queue_pix_drop_owner(&self, kind: u32, owner: u64) {
        let queue = crate::queues::for_kind(kind);
        let host_queue = &self.queues[queue];
        let mut stack = self.pix_queue_events[queue]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        stack.drop_owner(
            owner,
            |n| Self::queue_begin_event_raw(host_queue, n),
            || Self::queue_end_event_raw(host_queue),
        );
    }

    fn signal(&self, submitted: &mut [u64; 2], queue: usize) -> windows::core::Result<u64> {
        submitted[queue] += 1;
        let value = submitted[queue];
        if queue == crate::queues::GRAPHICS {
            self.signal_graphics(&self.fences[queue], value, true)?;
        } else {
            self.with_queue(queue, |q| unsafe { q.Signal(&self.fences[queue], value) })?;
        }
        self.signalled[queue].store(value, Ordering::Release);
        if queue == crate::queues::GRAPHICS && self.joined.any() && !self.may_keep() {
            self.send_joined();
        }
        Ok(value)
    }

    fn private_order(&self, queue: usize, own_fg: bool) -> Option<std::sync::MutexGuard<'_, PrivateOrder>> {
        if crate::queues::tracked_features() {
            return None;
        }
        let twin = self.compute_twin.as_ref()?;
        let mut order = twin.private.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(value) = order.enter(queue, own_fg || crate::queues::private_seen()) {
            let result = unsafe {
                self.with_queue(crate::queues::other(queue), |q| q.Signal(&twin.private_fence, value))
                    .and_then(|()| self.with_queue(queue, |q| q.Wait(&twin.private_fence, value)))
            };
            if let Err(e) = result {
                fail(format_args!("could not order private feature images ({e})"));
            }
        }
        Some(order)
    }

    fn execute_scoped(&self, queue: usize, lists: &[Option<ID3D12CommandList>], scopes: &scopes::Scopes, base: usize) {
        let _private = self.private_order(queue, false);
        if queue == crate::queues::GRAPHICS
            && let Some(number) = scopes.join
            && joined::on()
            && (self.compute_twin.is_none() || type_runs(lists).all(|(direct, _)| direct))
            && self.may_keep()
        {
            let wait = self.joined.any().then(|| self.sync_list(number, false)).flatten();
            let mut calls = Vec::new();
            scopes.execute(lists, base, |call| calls.push((call.as_ptr(), call.len())));
            let calls = calls
                .into_iter()
                .map(|(start, len)| unsafe { std::slice::from_raw_parts(start, len) })
                .collect();
            let (first, last) = scopes.sides();
            with_graphics_lock_for(self.graphics_lock(), queue, || {
                self.joined.keep(&self.queues[queue], &joined::Sending { calls, first, last }, wait);
            });
            return;
        }
        scopes.execute(lists, base, |call| {
            crate::waits::executed(call.len());
            if queue == crate::queues::COMPUTE && self.compute_twin.is_some() {
                for (direct, run) in type_runs(call) {
                    self.with_queue_of(queue, direct, |q| unsafe { q.ExecuteCommandLists(run) });
                }
                return;
            }
            if self.compute_twin.is_some() && type_runs(call).any(|(direct, _)| !direct) {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::error!(queue, "host queues: a compute list was sent to a direct queue; not run"));
                for (_, run) in type_runs(call).filter(|(direct, _)| *direct) {
                    self.with_queue(queue, |q| unsafe { q.ExecuteCommandLists(run) });
                }
                return;
            }
            self.with_queue(queue, |q| unsafe { q.ExecuteCommandLists(call) });
        });
    }

    fn send_lists(
        &self,
        submitted: &mut [u64; 2],
        queue: usize,
        lists: &[Option<ID3D12CommandList>],
        scopes: &scopes::Scopes,
        base: usize,
    ) -> windows::core::Result<u64> {
        if !lists.is_empty() {
            crate::cardzones::sending(self, queue);
            self.execute_scoped(queue, lists, scopes, base);
        }
        #[cfg(feature = "diagnostics")]
        {
            let other = crate::queues::other(queue);
            let waited = self.waited.lock().unwrap_or_else(|e| e.into_inner())[queue];
            let done = unsafe { self.fences[other].GetCompletedValue() };
            crate::queues::sent(queue, self.signalled[other].load(Ordering::Acquire) > waited.max(done));
        }
        #[cfg(not(feature = "diagnostics"))]
        crate::queues::sent(queue, false);
        self.signal(submitted, queue)
    }

    fn send_groups(
        &self,
        submitted: &mut [u64; 2],
        queue: usize,
        lists: &[Option<ID3D12CommandList>],
        ends: &[usize],
        scopes: &scopes::Scopes,
    ) -> windows::core::Result<(Vec<u64>, u64)> {
        scopes::fence_groups(lists, ends, |group, base, last| {
            if last {
                return self.send_lists(submitted, queue, group, scopes, base);
            }
            crate::cardzones::sending(self, queue);
            self.execute_scoped(queue, group, scopes, base);
            let mark = self.signal(submitted, queue)?;
            crate::queues::marked(queue);
            Ok(mark)
        })
    }

    fn has_flights(&self, of: usize, floor: u64) -> bool {
        let latest = self.signalled[of].load(Ordering::Acquire);
        if latest <= floor {
            return false;
        }
        let done = unsafe { self.fences[of].GetCompletedValue() };
        latest > floor.max(done)
    }

    fn flights<R>(&self, of: usize, floor: u64, f: impl FnOnce(&[(u64, Option<&Touch>)], u64) -> R) -> Option<R> {
        let latest = self.signalled[of].load(Ordering::Acquire);
        let waited = self.waited.lock().unwrap_or_else(|e| e.into_inner())[crate::queues::other(of)];
        let done = unsafe { self.fences[of].GetCompletedValue() };
        let floor = floor.max(done);
        if latest <= floor {
            return None;
        }
        let line = line();
        let flights: Vec<(u64, Option<&Touch>)> = line
            .line
            .iter()
            .filter_map(|item| match item {
                Late::Run(flight) if flight.queue == of && flight.fence > floor => Some((flight.fence, flight.touch_ref())),
                _ => None,
            })
            .collect();
        if flights.is_empty() {
            return None;
        }
        Some(f(&flights, waited))
    }

    fn graphics_send(&self, kind: usize, touches: impl Fn(&Touch) -> bool) {
        self.sends_made.store(true, Ordering::Relaxed);
        let decided = self.flights(crate::queues::COMPUTE, 0, |flights, waited| {
            let live: Vec<_> = flights.iter().filter(|f| f.0 > waited).collect();
            let latest = live.last()?.0;
            Some((latest, live.iter().any(|(_, t)| t.is_none_or(&touches))))
        });
        if let Some(Some((latest, named))) = decided {
            let why = if named { crate::queues::WHY_SEND } else { crate::queues::WHY_UNTOLD };
            if self.order(crate::queues::GRAPHICS, latest, why) && !named {
                crate::queues::untold_send(kind);
            }
        }
    }

    fn sends_signal(&self, submitted: &mut [u64; 2], late: bool) {
        if !self.sends_made.swap(false, Ordering::Relaxed) || !late {
            return;
        }
        match self.signal(submitted, crate::queues::GRAPHICS) {
            Ok(value) => self.sends_at.store(value, Ordering::Release),
            Err(e) => fail(format_args!("the sends to the graphics queue could not be followed by a signal ({e})")),
        }
    }

    pub(crate) fn tiles_send(&self, update: crate::sparse::TileUpdate, send: impl FnOnce(&ID3D12CommandQueue)) {
        Self::send_tile_mappings(
            update,
            crate::perf_flags::tile_order_sync(),
            || self.behind_copies(crate::queues::GRAPHICS),
            || self.graphics_send(crate::queues::SEND_TILES, |_| false),
            || self.sends_made.store(true, Ordering::Relaxed),
            || crate::submitzones::host(|| self.with_queue(crate::queues::GRAPHICS, send)),
        );
    }

    fn send_tile_mappings(
        update: crate::sparse::TileUpdate,
        sync: bool,
        wait_for_copies: impl FnOnce(),
        order_graphics_send: impl FnOnce(),
        mark_graphics_send: impl FnOnce(),
        send: impl FnOnce(),
    ) {
        use crate::sparse::TileUpdate;
        if sync {
            if matches!(update, TileUpdate::Unmap | TileUpdate::MapGeometry) {
                wait_for_copies();
            }
            if matches!(update, TileUpdate::Unmap) {
                order_graphics_send();
            } else {
                mark_graphics_send();
            }
        } else if matches!(update, TileUpdate::Unmap) {
            wait_for_copies();
            order_graphics_send();
        } else {
            mark_graphics_send();
        }
        send();
    }

    pub(crate) fn geometry_tiles_sent(&self) {
        let value = self.tiles_sent.load(Ordering::Relaxed) + 1;
        if let Err(e) = self.with_queue(crate::queues::GRAPHICS, |q| unsafe { q.Signal(&self.tiles_fence, value) }) {
            fail(format_args!("the tile mappings' fence could not be signalled on the graphics queue ({e})"));
        }
        self.tiles_sent.store(value, Ordering::Relaxed);
    }

    fn copies_behind_tiles(&self) {
        let value = self.tiles_sent.load(Ordering::Relaxed);
        if value <= self.tiles_waited.load(Ordering::Relaxed) {
            return;
        }
        self.tiles_waited.store(value, Ordering::Relaxed);
        if unsafe { self.tiles_fence.GetCompletedValue() } >= value {
            return;
        }
        if let Err(e) = unsafe { self.copy_queue.Wait(&self.tiles_fence, value) } {
            fail(format_args!("the copy queue could not be told to wait for the tile mappings ({e})"));
        }
        crate::pieces::copies_waited();
    }

    fn tiles_pending(&self) -> bool {
        let value = self.tiles_sent.load(Ordering::Relaxed);
        value > self.tiles_waited.load(Ordering::Relaxed)
            && unsafe { self.tiles_fence.GetCompletedValue() } < value
    }

    fn title_ordered(&self, queue: usize, after: [u64; 2]) -> u64 {
        let other = after[crate::queues::other(queue)];
        self.ordered[queue].fetch_max(other, Ordering::AcqRel).max(other)
    }

    fn graphics_lists(&self, g: &Touch, floor: u64) {
        use crate::queues::{COMPUTE, GRAPHICS};
        let Some((shared, untold)) =
            self.flights(COMPUTE, floor, |flights, waited| across(GRAPHICS, g, flights, waited, floor))
        else {
            return;
        };
        self.order(GRAPHICS, shared, crate::queues::WHY_SHARED);
        if let Some((latest, found)) = untold {
            let waited = self.order(GRAPHICS, latest, crate::queues::WHY_UNTOLD);
            crate::queues::untold_textures(GRAPHICS, found, waited);
        }
    }

    fn compute_lists(&self, c: &Touch, title: u64, floor: u64, setup: bool) {
        use crate::queues::{COMPUTE, GRAPHICS};
        let mut need = (title, crate::queues::WHY_TITLE);
        let mut raise = |value: u64, why: usize| {
            if value > need.0 {
                need = (value, why);
            }
        };
        if setup {
            raise(self.signalled[GRAPHICS].load(Ordering::Acquire), crate::queues::WHY_SETUP);
        }
        raise(self.sends_at.load(Ordering::Acquire), crate::queues::WHY_SEND);
        let mut found = [0; 2];
        if let Some((shared, untold)) = self.flights(GRAPHICS, floor, |flights, waited| across(COMPUTE, c, flights, waited, floor)) {
            raise(shared, crate::queues::WHY_SHARED);
            if let Some((latest, textures)) = untold {
                raise(latest, crate::queues::WHY_UNTOLD);
                found = textures;
            }
        }
        let (value, why) = need;
        let waited = self.order(COMPUTE, value, why) && why == crate::queues::WHY_UNTOLD;
        if found != [0; 2] {
            crate::queues::untold_textures(COMPUTE, found, waited);
        }
    }

    fn compute_lists_no_flights(&self, title: u64, setup: bool) {
        use crate::queues::{COMPUTE, GRAPHICS};
        let mut need = (title, crate::queues::WHY_TITLE);
        let mut raise = |value: u64, why: usize| {
            if value > need.0 {
                need = (value, why);
            }
        };
        if setup {
            raise(self.signalled[GRAPHICS].load(Ordering::Acquire), crate::queues::WHY_SETUP);
        }
        raise(self.sends_at.load(Ordering::Acquire), crate::queues::WHY_SEND);
        self.order(COMPUTE, need.0, need.1);
    }

    fn behind_fetch(&self) {
        let mark = {
            let mut mark = RELAY_FETCH.lock().unwrap_or_else(|e| e.into_inner());
            match mark.as_mut() {
                Some(m) if m.told < m.value => {
                    m.told = m.value;
                    Some((m.fence.clone(), m.value))
                }
                _ => None,
            }
        };
        let Some((fence, value)) = mark else { return };
        if unsafe { fence.GetCompletedValue() } >= value {
            return;
        }
        if let Err(e) = self.with_queue(crate::queues::COMPUTE, |q| unsafe { q.Wait(&fence, value) }) {
            fail(format_args!("the compute queue could not be told to wait for the relay's fetch ({e})"));
        }
        crate::queues::waited(crate::queues::COMPUTE, crate::queues::WHY_FETCH);
        crate::cardzones::behind(crate::queues::COMPUTE, crate::cardzones::WAIT_FETCH);
    }

    pub(crate) fn execute_late(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>, queue: usize, after: [u64; 2]) {
        if order.is_empty() {
            crate::list::recycle(lists, &order);
            return;
        }
        self.send_late(|submitted| self.execute_late_locked(submitted, lists, order, queue, after));
    }

    fn send_late(&self, send: impl FnOnce(&mut [u64; 2])) {
        self.sweep(true);
        let mut submitted = self.submitted.lock().unwrap_or_else(|e| e.into_inner());
        send(&mut submitted);
    }

    pub(super) fn execute_late_locked(
        &self,
        submitted: &mut [u64; 2],
        lists: Vec<crate::list::Detached>,
        order: Vec<usize>,
        queue: usize,
        after: [u64; 2],
    ) {
        if order.is_empty() {
            crate::list::recycle(lists, &order);
            return;
        }
        let _zones = crate::submitzones::enter(crate::submitzones::Place::Join);
        late_threads();
        let sent = {
            let runs: Vec<&HostList> = order.iter().map(|&i| lists[i].host()).collect();
            self.submit_locked(submitted, &runs, true, false, queue, after)
        };
        let Some(sent) = sent else {
            crate::list::recycle(lists, &order);
            return;
        };
        let most = {
            let mut line = line();
            let Line { line: items, written, by_copy, lists: flying, .. } = &mut *line;
            join_ranges(
                written,
                sent.back
                    .iter()
                    .flat_map(|(_, ranges)| ranges.iter().copied())
                    .chain(sent.backs.iter().copied())
                    .chain(closed_in_line(&sent.closed).map(|(_, a, b)| (a, b))),
            );
            join_copy_ranges(
                by_copy,
                sent.back
                    .iter()
                    .flat_map(|(shadow, ranges)| {
                        let owner = std::sync::Arc::as_ptr(shadow) as usize;
                        ranges.iter().map(move |&(a, b)| (owner, a, b))
                    })
                    .chain(sent.backs.iter().map(|&(a, b)| (0, a, b)))
                    .chain(closed_in_line(&sent.closed)),
            );
            in_air_changed(written, by_copy);
            *flying += order.len();
            items.push(Late::Run(Flight {
                number: sent.number,
                queue: sent.queue,
                fence: sent.fence,
                lists,
                order,
                card: sent.card,
                back: sent.back,
                closed: sent.closed,
                backs: sent.backs,
                touch: sent.touch,
                layers: sent.layers,
                sent_at: sent.sent_at,
            }));
            items.extend(sent.writes.into_iter().map(|(at, what, bytes, mark)| Late::Write(at, what, bytes, mark)));
            *flying >= LATE_MOST
        };
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        RELAY_MOVED.notify_one();
        crate::submitzones::to(crate::submitzones::Place::Most);
        if most {
            relay_wait(WHY_MOST, |line| line.lists < LATE_MOST);
        } else {
            LINE_MOVED.notify_one();
        }
    }

    #[inline]
    fn with_queue<R>(&self, queue: usize, f: impl FnOnce(&ID3D12CommandQueue) -> R) -> R {
        if queue == crate::queues::COMPUTE
            && let Some(twin) = &self.compute_twin
        {
            let at = twin.at.lock().unwrap_or_else(|e| e.into_inner());
            return f(if at.0 { &twin.queue } else { &self.queues[queue] });
        }
        with_graphics_lock_for(self.graphics_lock(), queue, || {
            if queue == crate::queues::GRAPHICS {
                self.joined.send(&self.queues[queue]);
            }
            f(&self.queues[queue])
        })
    }

    fn with_queue_ahead<R>(&self, queue: usize, f: impl FnOnce(&ID3D12CommandQueue) -> R) -> R {
        if queue != crate::queues::GRAPHICS || !self.joined.any() {
            return self.with_queue(queue, f);
        }
        with_graphics_lock_for(self.graphics_lock(), queue, || f(&self.queues[queue]))
    }

    fn signal_graphics(&self, fence: &ID3D12Fence, value: u64, own: bool) -> windows::core::Result<()> {
        with_graphics_lock_for(self.graphics_lock(), crate::queues::GRAPHICS, || {
            if self.joined.signal(fence, value, own) {
                return Ok(());
            }
            unsafe { self.queues[crate::queues::GRAPHICS].Signal(fence, value) }
        })
    }

    fn graphics_sent(&self) -> u64 {
        self.joined
            .first_value()
            .map_or_else(|| self.signalled[crate::queues::GRAPHICS].load(Ordering::Acquire), |first| first - 1)
    }

    fn may_keep(&self) -> bool {
        let done = unsafe { self.fences[crate::queues::GRAPHICS].GetCompletedValue() };
        self.graphics_sent().saturating_sub(done) > joined::LEAST || joined::always()
    }

    fn send_joined(&self) {
        if self.joined.any() {
            self.with_queue(crate::queues::GRAPHICS, |_| ());
        }
    }

    fn joined_if_short(&self) {
        if self.joined.any() && !self.may_keep() {
            self.send_joined();
        }
    }

    fn joined_before_wait(&self, queue: usize, target: u64) {
        if self.joined.any() && (queue != crate::queues::GRAPHICS || target > self.graphics_sent() || !self.may_keep()) {
            self.send_joined();
        }
    }

    fn with_queue_of<R>(&self, queue: usize, direct: bool, f: impl FnOnce(&ID3D12CommandQueue) -> R) -> R {
        if queue == crate::queues::COMPUTE
            && let Some(twin) = &self.compute_twin
        {
            let mut at = twin.at.lock().unwrap_or_else(|e| e.into_inner());
            if at.0 != direct {
                let (left, to) = if direct { (&self.queues[queue], &twin.queue) } else { (&twin.queue, &self.queues[queue]) };
                at.1 += 1;
                if let Err(e) = unsafe { left.Signal(&twin.fence, at.1).and_then(|()| to.Wait(&twin.fence, at.1)) } {
                    fail(format_args!("the compute host queue could not change D3D12 queue ({e})"));
                }
                at.0 = direct;
                TWIN_SWITCHES[usize::from(!direct)].fetch_add(1, Ordering::Relaxed);
            }
            return f(if at.0 { &twin.queue } else { &self.queues[queue] });
        }
        self.with_queue(queue, f)
    }

    fn graphics_lock(&self) -> Option<&Mutex<()>> {
        self.graphics_queue_locked.then_some(&self.graphics_queue_lock)
    }

    pub(crate) fn present_swap_chain(&self, swap_chain: &IDXGISwapChain3) -> windows::core::HRESULT {
        with_graphics_lock_for(self.graphics_lock(), crate::queues::GRAPHICS, || {
            self.joined.send(&self.queues[crate::queues::GRAPHICS]);
            unsafe { swap_chain.Present(0, present_flags()) }
        })
    }

    pub(crate) fn finish_all(&self) -> bool {
        settle_now(WHY_SYNC);
        self.drain_graphics()
    }

    pub(crate) fn drain_graphics(&self) -> bool {
        let Ok(fence) = (unsafe { self.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }) else {
            return false;
        };
        if self.with_queue(crate::queues::GRAPHICS, |queue| unsafe { queue.Signal(&fence, 1) }).is_err() {
            return false;
        }
        let since = std::time::Instant::now();
        while unsafe { fence.GetCompletedValue() } == 0 {
            if since.elapsed() > std::time::Duration::from_secs(5) {
                std::mem::forget(fence);
                tracing::warn!("host: the graphics queue did not finish within five seconds");
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        true
    }

    pub(crate) fn run_own(&self, list: &ID3D12GraphicsCommandList, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
        self.run_own_touch(list, fence, value, &OwnTouch::default())
    }

    pub(crate) fn run_own_touch(
        &self,
        list: &ID3D12GraphicsCommandList,
        fence: &ID3D12Fence,
        value: u64,
        own: &OwnTouch,
    ) -> windows::core::Result<()> {
        if crate::queues::tracked_features() {
            return self.run_own_tracked(list, fence, value, own);
        }
        let _private = self.private_order(crate::queues::GRAPHICS, true);
        self.with_queue(crate::queues::GRAPHICS, |queue| unsafe {
            queue.ExecuteCommandLists(&[Some(list.cast()?)]);
            queue.Signal(fence, value)
        })?;
        self.card_sent_at(crate::queues::GRAPHICS, None, crate::feed::Sent::Generated);
        Ok(())
    }

    fn run_own_tracked(
        &self,
        list: &ID3D12GraphicsCommandList,
        fence: &ID3D12Fence,
        value: u64,
        own: &OwnTouch,
    ) -> windows::core::Result<()> {
        late_threads();
        self.sweep(true);
        let active = enter_submit_guard();
        let mut submitted = self.submitted.lock().unwrap_or_else(|e| e.into_inner());
        let was_working = working(true);
        submitting(1, 1);
        let number = active.advance_started();
        crate::queues::submitted(crate::queues::GRAPHICS);
        let mut gfx_batch = PreludeBatch::default();
        self.object_send(number, &mut gfx_batch, None);
        self.flush_prelude_batch(&mut gfx_batch);
        let from = submitted[crate::queues::GRAPHICS];
        let mut touch = Touch { from, ..Touch::default() };
        for &(key, write) in &own.textures {
            let used = touch.textures.entry(key).or_insert(TexUse { write: false, bracket: false });
            used.write |= write;
            used.bracket = true;
        }
        for &(key, write) in &own.private {
            *touch.private.entry(key).or_insert(false) |= write;
        }
        if self.signalled[crate::queues::COMPUTE].load(Ordering::Acquire) > 0 {
            self.graphics_lists(&touch, 0);
        }
        self.behind_early(number);
        let host_value = from + 1;
        let sent = crate::submitzones::host(|| {
            self.with_queue(crate::queues::GRAPHICS, |queue| {
                unsafe {
                    queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                    queue.Signal(&self.fences[crate::queues::GRAPHICS], host_value)?;
                    queue.Signal(fence, value)
                }
            })
        });
        if let Err(e) = sent {
            submitting(0, 0);
            working(was_working);
            return Err(e);
        }
        submitted[crate::queues::GRAPHICS] = host_value;
        self.signalled[crate::queues::GRAPHICS].store(host_value, Ordering::Release);
        self.card_sent_at(crate::queues::GRAPHICS, Some(host_value), crate::feed::Sent::Generated);
        let layers = crate::cardzones::layers_sent(1, crate::queues::GRAPHICS);
        let sent_at = crate::cardzones::sent_at();
        submitting(0, 0);
        working(was_working);
        {
            let mut line = line();
            line.lists += 1;
            line.line.push(Late::Run(Flight {
                number,
                queue: crate::queues::GRAPHICS,
                fence: host_value,
                lists: Vec::new(),
                order: Vec::new(),
                card: None,
                back: Vec::new(),
                closed: Vec::new(),
                backs: Vec::new(),
                touch: Some(FlightTouch::Ready(Box::new(touch))),
                layers,
                sent_at,
            }));
        }
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        LINE_MOVED.notify_one();
        RELAY_MOVED.notify_one();
        drop(submitted);
        Ok(())
    }

    pub(crate) fn graphics_waits_for(&self, fence: &ID3D12Fence, value: u64) {
        let _ = crate::present_queue::Graphics::wait(self, fence, value);
    }

    fn execute_own(&self, list: &HostList, textures: impl IntoIterator<Item = usize>, own: &OwnTouch) -> u64 {
        late_threads();
        self.sweep(true);
        let active = enter_submit_guard();
        let mut submitted = self.submitted.lock().unwrap_or_else(|e| e.into_inner());
        let was_working = working(true);
        submitting(1, 1);
        let number = active.advance_started();
        crate::queues::submitted(crate::queues::GRAPHICS);
        let mut gfx_batch = PreludeBatch::default();
        self.object_send(number, &mut gfx_batch, None);
        self.flush_prelude_batch(&mut gfx_batch);
        let from = submitted[crate::queues::GRAPHICS];
        let mut touch = Touch { from, ..Touch::default() };
        if crate::queues::tracked_features() {
            for key in textures {
                touch.textures.insert(key, TexUse { write: false, bracket: true });
            }
            for &(key, write) in &own.private {
                *touch.private.entry(key).or_insert(false) |= write;
            }
            self.graphics_lists(&touch, 0);
        } else if self.signalled[crate::queues::COMPUTE].load(Ordering::Acquire) > 0 {
            for key in textures {
                touch.textures.insert(key, TexUse { write: false, bracket: true });
            }
            self.graphics_lists(&touch, 0);
        }
        self.behind_early(number);
        let fence = crate::submitzones::host(|| {
            self.send_lists(&mut submitted, crate::queues::GRAPHICS, &[list.list.cast().ok()], &scopes::Scopes::default(), 0)
        });
        self.card_sent_at(crate::queues::GRAPHICS, fence.as_ref().ok().copied(), crate::feed::Sent::Present);
        let fence = match fence {
            Ok(fence) => fence,
            Err(e) => fail(format_args!("the present's copy could not be sent and followed by a signal ({e})")),
        };
        let layers = crate::cardzones::layers_sent(1, crate::queues::GRAPHICS);
        let sent_at = crate::cardzones::sent_at();
        submitting(0, 0);
        working(was_working);
        {
            let mut line = line();
            line.lists += 1;
            line.line.push(Late::Run(Flight {
                number,
                queue: crate::queues::GRAPHICS,
                fence,
                lists: Vec::new(),
                order: Vec::new(),
                card: None,
                back: Vec::new(),
                closed: Vec::new(),
                backs: Vec::new(),
                touch: Some(FlightTouch::Ready(Box::new(touch))),
                layers,
                sent_at,
            }));
        }
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        LINE_MOVED.notify_one();
        RELAY_MOVED.notify_one();
        drop(submitted);
        number
    }

    fn sweep(&self, late: bool) {
        release_early(self);
        tick();
        let behind = late && flying();
        static SWEPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        static SWEEPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let now = now_ms();
        let swept = SWEPT.load(Ordering::Relaxed);
        if (should_sweep_before_submit(behind, now, swept) || crate::afterreset::sweep_due(now, swept))
            && let Some(_guard) = try_enter_sweep(&SWEEPING)
        {
            sweep();
            SWEPT.store(now_ms(), Ordering::Relaxed);
        }
    }

    fn settle(&self, _submitted: &mut [u64; 2], why: usize) {
        if !late() {
            return;
        }
        let _zone = leila_tracy::zone!("settle: every flight landed", "why {why}");
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayWait);
        relay_wait(why, |line| line.line.is_empty() && !line.settling);
    }

    pub(crate) fn completed_fence(&self, queue: usize) -> u64 {
        unsafe { self.fences[queue].GetCompletedValue() }
    }

    #[cfg(test)]
    pub(crate) fn wait_for_test(&self, runs: &[&HostList]) {
        let (submitted, sent) =
            self.submit(runs, true, false, crate::queues::GRAPHICS, [0; 2]).expect("test submission");
        drop(submitted);
        self.send_joined();
        let started = std::time::Instant::now();
        while self.completed_fence(sent.queue) < sent.fence {
            assert!(started.elapsed() < std::time::Duration::from_secs(10), "the card did not finish a test's lists");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn submit<'a>(
        &'a self,
        runs: &[&HostList],
        late: bool,
        own: bool,
        queue: usize,
        after: [u64; 2],
    ) -> Option<(std::sync::MutexGuard<'a, [u64; 2]>, Sent)> {
        let _zones = crate::submitzones::submission();
        crate::submitzones::to(crate::submitzones::Place::Sweep);
        self.sweep(late);
        crate::submitzones::to(crate::submitzones::Place::Lock);
        let mut submitted = self.submitted.lock().unwrap_or_else(|e| e.into_inner());
        let sent = self.submit_locked(&mut submitted, runs, late, own, queue, after)?;
        Some((submitted, sent))
    }

    fn quiet(&self, submitted: &mut [u64; 2]) -> bool {
        self.send_joined();
        self.settle(submitted, WHY_SYNC);
        self.signal_copies();
        let copies = self.copy_sent.load(Ordering::Acquire);
        let marks = [crate::queues::GRAPHICS, crate::queues::COMPUTE].map(|queue| unsafe {
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
            self.with_queue(queue, |q| q.Signal(&fence, 1)).ok()?;
            Some(fence)
        });
        let [Some(graphics), Some(compute)] = marks else { return false };
        let since = std::time::Instant::now();
        while unsafe {
            graphics.GetCompletedValue() < 1 || compute.GetCompletedValue() < 1 || self.copy_fence.GetCompletedValue() < copies
        } {
            if since.elapsed().as_secs() >= 2 {
                std::mem::forget((graphics, compute));
                return false;
            }
            std::thread::sleep(std::time::Duration::from_micros(100));
        }
        true
    }

    fn leave_window(&self, submitted: &mut [u64; 2]) {
        let Some(new) = crate::cardhome::taken() else { return };
        let began = std::time::Instant::now();
        let quiet = self.quiet(submitted);
        let waited = began.elapsed();
        let left = quiet && crate::heapfeed::leave_window(self, &new.heap);
        crate::cardwindow::left(left, new, waited, began.elapsed());
    }

    #[cfg(test)]
    pub(crate) fn quiet_for_test(&self) -> bool {
        self.quiet(&mut self.submitted.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn submit_locked(
        &self,
        mut submitted: &mut [u64; 2],
        runs: &[&HostList],
        late: bool,
        own: bool,
        queue: usize,
        after: [u64; 2],
    ) -> Option<Sent> {
        let queue = if late { queue } else { crate::queues::GRAPHICS };
        #[cfg(feature = "diagnostics")]
        let _fed = crate::heapfeed::Submitting::to(queue);
        let active = enter_submit_guard();
        #[cfg(feature = "diagnostics")]
        let called = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_begins();
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Begin);
        #[cfg(feature = "diagnostics")]
        let locked = std::time::Instant::now();
        crate::evict::sweep(&self.device);
        crate::submitzones::to(crate::submitzones::Place::Plan);
        let was_working = working(true);
        submitting(1, runs.len());
        if late {
            plan_card_order(runs);
        } else {
            PLANNED.with(|p| p.borrow_mut().clear());
        }
        crate::submitzones::to(crate::submitzones::Place::Blocked);
        if !late {
            self.settle(&mut submitted, WHY_SYNC);
        } else if let Some(why) = late_blocked(runs) {
            if why == WHY_READ {
                #[cfg(feature = "diagnostics")]
                let read_settle = ReadSettle::begin(runs);
                relay_wait(why, |line| blocked_by(&line.written, &line.by_copy, runs, false).is_none());
                #[cfg(feature = "diagnostics")]
                read_settle.end();
            } else {
                self.settle(&mut submitted, why);
            }
        }
        if !own && crate::cardhome::due() {
            self.leave_window(submitted);
        }
        crate::submitzones::to(crate::submitzones::Place::Begin);
        let behind = late && flying();
        crate::descriptor::make_waiting();
        crate::slotfree::send();
        let this_submission = active.advance_started();
        self.copies_first(this_submission);
        if queue == crate::queues::GRAPHICS {
            self.order(crate::queues::GRAPHICS, after[crate::queues::COMPUTE], crate::queues::WHY_TITLE);
        }
        let floor = self.title_ordered(queue, after);
        crate::queues::submitted(queue);
        let setup = runs.iter().any(|r| r.repeat().syncs);
        for r in runs {
            let repeat = r.repeat();
            if repeat.again {
                crate::queues::repeated(queue, repeat.syncs, repeat.worked);
            }
        }
        if setup && queue == crate::queues::GRAPHICS {
            self.order(crate::queues::GRAPHICS, submitted[crate::queues::COMPUTE], crate::queues::WHY_SETUP);
        }
        let mut gfx_batch = PreludeBatch::default();
        let mut lists: Vec<Option<ID3D12CommandList>> = Vec::with_capacity(2 * runs.len());
        let mut scopes = scopes::Scopes::default();
        let join = late && !own && queue == crate::queues::GRAPHICS && upload_overlap();
        let object_at = std::time::Instant::now();
        self.object_send(this_submission, &mut gfx_batch, join.then_some((&mut lists, &mut scopes)));
        crate::submitzones::count(13, object_at.elapsed().as_nanos() as u64);
        let joined_upload = !lists.is_empty();
        crate::shadow::preparing(this_submission);
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let (lock, before) = ((locked - called).as_micros() as u64, (started - locked).as_micros() as u64);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::Submissions, 1);
        let mut firsts = Vec::with_capacity(runs.len());
        thread_local! {
            static BATCH_POOL: std::cell::RefCell<Batch> = std::cell::RefCell::new(Batch::default());
        }
        let mut batch = BATCH_POOL.with(|b| std::mem::take(&mut *b.borrow_mut()));
        let mut settled = std::time::Duration::ZERO;
        crate::submitzones::to(crate::submitzones::Place::AskOnce);
        crate::vmcalls::set(crate::vmcalls::Phase::AskOnce);
        {
            thread_local! {
                static ASK_SCRATCH: std::cell::RefCell<(FastMap<usize, (usize, usize)>, Vec<(usize, usize)>)> =
                    std::cell::RefCell::new((FastMap::default(), Vec::new()));
            }
            ASK_SCRATCH.with(|cell| {
                let (spans, ranges) = &mut *cell.borrow_mut();
                spans.reuse();
                ranges.reuse();
                for list in runs {
                    for step in &list.deferred().copies {
                        if let Step::Refresh(shadow, address, len, _) = step
                            && !shadow.unwatched()
                        {
                            let span = spans
                                .entry(std::sync::Arc::as_ptr(shadow) as usize)
                                .or_insert((*address, *address + *len));
                            *span = (span.0.min(*address), span.1.max(*address + *len));
                        }
                    }
                }
                let mut add_span = |shadow: &std::sync::Arc<crate::shadow::Shadow>, a: usize, b: usize| {
                    if shadow.unwatched() {
                        return;
                    }
                    let span = spans.entry(std::sync::Arc::as_ptr(shadow) as usize).or_insert((a, b));
                    *span = (span.0.min(a), span.1.max(b));
                };
                PLANNED.with(|p| {
                    for planned in p.borrow().values() {
                        match planned {
                            Planned::Copy(source, _, src, len, _) => add_span(source, *src, *src + *len),
                            Planned::Refresh(pieces) => {
                                for (w, a, b) in pieces {
                                    add_span(w, *a, *b);
                                }
                            }
                            Planned::Fill(shadow, _, _, _, _, from, to) => add_span(shadow, *from, *to),
                            Planned::Wait(..) => {}
                        }
                    }
                });
                ranges.extend(spans.values().copied());
                crate::watch::ask_once(ranges);
                if late && recheck_plan() && late_blocked(runs) == Some(WHY_READ) {
                    let settling = std::time::Instant::now();
                    {
                        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayWait);
                        relay_wait(WHY_READ, |line| blocked_by(&line.written, &line.by_copy, runs, false).is_none());
                    }
                    let waited = settling.elapsed();
                    CARD_ORDER[7].fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
                    settled += waited;
                    crate::watch::ask_once(ranges);
                }
                if behind && stale_under_flights(runs) {
                    let settling = std::time::Instant::now();
                    self.settle(&mut submitted, WHY_STALE);
                    settled += settling.elapsed();
                    crate::watch::ask_once(ranges);
                }
            });
        }
        crate::vmcalls::set(crate::vmcalls::Phase::Refresh);
        let mut noted = PreludeNotes::default();
        let mut ends: Vec<usize> = Vec::new();
        let mut groups_of: Vec<usize> = Vec::with_capacity(runs.len());
        #[cfg(feature = "diagnostics")]
        let timed = !late && timing_on();
        let fill_waits = PLANNED.with(|p| fill_waits(p.borrow().values()));
        for (i, list) in runs.iter().enumerate() {
            #[cfg(feature = "diagnostics")]
            if timed {
                scopes.end();
            }
            crate::submitzones::to(crate::submitzones::Place::Steps);
            if let Some(waits) = fill_waits.get(i).filter(|w| !w.is_empty()) {
                let met = |line: &Line| waits.iter().any(|&(a, b)| touches(&line.written, a, b));
                if met(&line()) {
                    let waiting = std::time::Instant::now();
                    {
                        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RelayWait);
                        relay_wait(WHY_READ, |line| !met(line));
                    }
                    let waited = waiting.elapsed();
                    FILL_LATE[1].fetch_add(1, Ordering::Relaxed);
                    FILL_LATE[2].fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
                    settled += waited;
                }
            }
            let had_deferred = list.run_deferred(&mut batch);
            crate::submitzones::to(crate::submitzones::Place::Preludes);
            let first = lists.len();
            firsts.push(first);
            let repeat = list.repeat();
            if repeat.again
                && repeat.syncs
                && let Some(sync) = self.sync_list(this_submission, list.compute)
            {
                lists.push(Some(sync));
            }
            if let Some(prelude) = list.prelude(&mut noted) {
                lists.push(Some(prelude));
            }
            crate::cardzones::layers_before(i, queue);
            if list.released() {
                crate::allocators::skipped();
            } else if crate::perf_flags::opt_skip_untouched_lists()
                && !crate::pix::markers_need_lists_now()
                && !own
                && list.is_title()
                && !had_deferred
                && list.skippable_after_steps()
            {
                #[cfg(feature = "diagnostics")]
                crate::allocators::skipped_untouched();
                crate::cardzones::discard(list);
                list.drawstat.reset();
                crate::hudless::submitted(list.take_hudless());
            } else {
                {
                    let named = list.named.lock().unwrap_or_else(|e| e.into_inner());
                    scopes.title(first, named.iter().map(|(&key, n)| (key, n.none)));
                    if crate::evict::may() {
                        named.values().for_each(|n| n._copy.awake());
                        list.twins.lock().unwrap_or_else(|e| e.into_inner()).values().for_each(|t| t.awake());
                    }
                }
                list.layouts_submitted();
                lists.push(list.list.cast().ok());
                crate::hudless::submitted(list.take_hudless());
            }
            groups_of.push(ends.len());
            if late && list.ends_at_write() {
                ends.push(lists.len());
                scopes.end();
            }
        }
        if !own && let Some(behind) = crate::copyback::behind(self, runs, this_submission, &mut noted.moves) {
            scopes.copyback(&mut lists, Some(behind.list), &behind.sources);
        }
        crate::submitzones::to(crate::submitzones::Place::Flush);
        batch.flush();
        batch.refreshes.reuse();
        batch.index.reuse();
        BATCH_POOL.with(|b| *b.borrow_mut() = batch);
        crate::submitzones::to(crate::submitzones::Place::Snapshots);
        crate::submitzones::part(0, crate::watch::ask_once_end);
        crate::vmcalls::set(crate::vmcalls::Phase::Snapshot);
        {
            #[cfg(feature = "diagnostics")]
            let snapshots = std::time::Instant::now();
            crate::submitzones::part(1, crate::shadow::take_snapshots);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::SnapshotUs, snapshots.elapsed().as_micros() as u64);
        }
        crate::vmcalls::set(crate::vmcalls::Phase::CardBefore);
        let flown = late;
        if flown && self.card_results_low() {
            let settling = std::time::Instant::now();
            self.settle(&mut submitted, WHY_MOST);
            settled += settling.elapsed();
            crate::submitzones::count(2, settling.elapsed().as_nanos() as u64);
        }
        let open_uses = std::time::Instant::now();
        let mut sent_objects = SentObjects::new();
        for l in runs.iter() {
            #[cfg(feature = "diagnostics")]
            crate::barriers::submitted(l);
            let used = l.take_open_uses();
            if !used.is_empty() {
                for object in used.iter().filter(|o| o.in_class()) {
                    if !sent_objects.insert(std::sync::Arc::as_ptr(object) as usize) {
                        continue;
                    }
                    crate::bufobj::lock_event(object);
                    let (closed, queued_bytes) = crate::shadow::object_written_queued(object);
                    if matches!(closed, crate::bufobj::Closed::Sent) && queued_bytes > 0 {
                        crate::bufobj::sent_at_submission(queued_bytes);
                    }
                }
            }
            #[cfg(feature = "diagnostics")]
            if !used.is_empty() {
                crate::bufobj::submitting(used);
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::bufobj::check::sweep();
        crate::submitzones::count(3, open_uses.elapsed().as_nanos() as u64);
        crate::uploadretry::again();
        let readback_owned = if crate::perf_flags::opt_copy_batch() {
            crate::submitzones::to(crate::submitzones::Place::SmallSend);
            self.small_and_heap_send(this_submission)
        } else {
            crate::submitzones::to(crate::submitzones::Place::PiecesSend);
            self.pieces_send(this_submission);
            crate::submitzones::to(crate::submitzones::Place::SmallSend);
            let readback_owned =
                if crate::shadow::owned_sends_waiting() { self.small_send(this_submission) } else { Vec::new() };
            if crate::heapfeed::queued() {
                crate::heapfeed::send(self, this_submission);
            }
            readback_owned
        };
        let cut_at = std::time::Instant::now();
        crate::heapfeed::cut(this_submission);
        let mut cut_executed = crate::heapfeed::CutExecuted::executed(this_submission);
        self.signal_copies();
        crate::submitzones::count(8, cut_at.elapsed().as_nanos() as u64);
        crate::submitzones::to(crate::submitzones::Place::TextureSend);
        self.texture_send(this_submission, &mut gfx_batch);
        self.flush_prelude_batch(&mut gfx_batch);
        if !readback_owned.is_empty() {
            crate::submitzones::to(crate::submitzones::Place::SmallSend);
            self.send_readback_owned(this_submission, readback_owned);
        }
        crate::submitzones::part(14, || crate::sparse::send(self));
        if !own || queue == crate::queues::GRAPHICS {
            self.card_tables_send(this_submission, queue);
        }
        crate::submitzones::to(crate::submitzones::Place::CardBefore);
        let back = declared_writes(runs);
        let card = self.card_before(runs, &back, flown, queue == crate::queues::COMPUTE && crate::queues::async_compute());
        if let Some(check) = card.as_ref().and_then(|c| c.check.clone()) {
            lists.push(Some(check));
        }
        if joined_upload {
            self.sends_made.store(false, Ordering::Relaxed);
        } else {
            self.sends_signal(&mut submitted, late);
        }
        let prepared = std::time::Instant::now();
        let touch = if late {
            let from = submitted[queue];
            if own {
                let t = Box::new(Touch::of(runs, card.as_ref(), &noted, from));
                if queue == crate::queues::GRAPHICS {
                    self.graphics_lists(&t, floor);
                } else {
                    self.compute_lists(&t, after[crate::queues::GRAPHICS], floor, setup);
                }
                Some(FlightTouch::Ready(t))
            } else if queue == crate::queues::GRAPHICS {
                if self.has_flights(crate::queues::COMPUTE, floor) {
                    let t = Box::new(Touch::of(runs, card.as_ref(), &noted, from));
                    self.graphics_lists(&t, floor);
                    Some(FlightTouch::Ready(t))
                } else {
                    Some(FlightTouch::Pending {
                        noted,
                        from,
                        built: std::sync::OnceLock::new(),
                    })
                }
            } else if self.has_flights(crate::queues::GRAPHICS, floor) {
                let t = Box::new(Touch::of(runs, card.as_ref(), &noted, from));
                self.compute_lists(&t, after[crate::queues::GRAPHICS], floor, setup);
                Some(FlightTouch::Ready(t))
            } else {
                self.compute_lists_no_flights(after[crate::queues::GRAPHICS], setup);
                Some(FlightTouch::Pending {
                    noted,
                    from,
                    built: std::sync::OnceLock::new(),
                })
            }
        } else {
            None
        };
        if late {
            crate::submitzones::to(crate::submitzones::Place::Execute);
            let signalled = crate::submitzones::host(|| {
                let _order = (queue == crate::queues::COMPUTE).then(|| {
                    let order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                    self.behind_fetch();
                    order
                });
                ends.retain(|&end| end < lists.len());
                scopes.join = (!own && ends.is_empty()).then_some(this_submission);
                crate::submitzones::part(9, || self.behind_copies(queue));
                crate::submitzones::part(10, || self.send_groups(&mut submitted, queue, &lists, &ends, &scopes))
            });
            cut_executed.fire();
            let what = if own {
                crate::feed::Sent::Around
            } else if queue == crate::queues::COMPUTE {
                crate::feed::Sent::Compute
            } else {
                crate::feed::Sent::Graphics
            };
            self.card_sent_at(queue, signalled.as_ref().ok().map(|(_, fence)| *fence), what);
            crate::submitzones::to(crate::submitzones::Place::After);
            let (marks, fence) = match signalled {
                Ok(sent) => sent,
                Err(e) => fail(format_args!("a submission sent ahead could not be followed by a signal ({e})")),
            };
            if joined_upload {
                self.sends_at.store(marks.first().copied().unwrap_or(fence), Ordering::Release);
            }
            if cfg!(test) || crate::rrraw::armed() {
                for list in runs {
                    let work = std::mem::take(&mut list.deferred().after_signal);
                    for done in work {
                        done(QueueFence { queue, value: fence });
                    }
                }
            }
            let mut closed: Vec<Closed> = Vec::new();
            let mut backs: Vec<(usize, usize)> = Vec::new();
            let mut writes: Vec<(usize, crate::queue::Written, usize, u64)> = Vec::new();
            for (&list, &group) in runs.iter().zip(&groups_of) {
                for (copy, address, len, from) in list.card_closed.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                    let range = (*address, *address + *len);
                    match closed
                        .iter_mut()
                        .find(|(c, _, f)| std::sync::Arc::ptr_eq(c, copy) && std::sync::Arc::ptr_eq(f, from))
                    {
                        Some((_, ranges, _)) => {
                            if !ranges.contains(&range) {
                                ranges.push(range);
                            }
                        }
                        None => closed.push((copy.clone(), vec![range], from.clone())),
                    }
                }
                let mark = marks.get(group).copied().unwrap_or(fence);
                let deferred = list.deferred();
                for &(_, at, [row, rows, pitch]) in &deferred.backs {
                    if row > 0 && rows > 0 {
                        let span = rows.saturating_sub(1).saturating_mul(pitch).saturating_add(row);
                        backs.push((at, at.saturating_add(span)));
                    }
                }
                for &(at, what, bytes) in &deferred.writes {
                    writes.push((at, what, bytes, mark));
                }
            }
            SUBMISSION_US[0].fetch_add((prepared - started).saturating_sub(settled).as_micros() as u64, Ordering::Relaxed);
            submitting(0, 0);
            #[cfg(feature = "diagnostics")]
            crate::copystat::submission_ends(lock, before);
            let sent = Sent {
                number: this_submission,
                queue,
                fence,
                card,
                back,
                closed,
                backs,
                writes,
                touch,
                layers: crate::cardzones::layers_sent(runs.len(), queue),
                sent_at: crate::cardzones::sent_at(),
            };
            working(was_working);
            return Some(sent);
        }
        #[cfg(feature = "diagnostics")]
        let groups: Vec<&[Option<ID3D12CommandList>]> = if timed {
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
        crate::submitzones::to(crate::submitzones::Place::Sync);
        submitting(2, runs.len());
        crate::vmcalls::set(crate::vmcalls::Phase::Card);
        self.behind_copies(crate::queues::GRAPHICS);
        let mut base = 0;
        for (i, group) in groups.iter().enumerate() {
            let _zone = leila_tracy::zone!("synchronous submission: run and wait");
            let started = std::time::Instant::now();
            unsafe {
                let waited = self.send_lists(&mut submitted, crate::queues::GRAPHICS, group, &scopes, base).and_then(|value| {
                    self.card_sent_at(crate::queues::GRAPHICS, Some(value), crate::feed::Sent::Graphics);
                    self.fences[crate::queues::GRAPHICS].SetEventOnCompletion(value, self.event)
                });
                base += group.len();
                match waited {
                    Ok(()) => {
                        working(false);
                        #[cfg(feature = "diagnostics")]
                        let _waiting = crate::submitzones::within(crate::submitzones::Kind::Landings);
                        #[cfg(feature = "diagnostics")]
                        if WaitForSingleObject(self.event, 5000) == windows::Win32::Foundation::WAIT_TIMEOUT {
                            let held = if timing_on() { &runs[i..=i] } else { &runs[..] };
                            tracing::warn!(lists = held.len(), submission = this_submission, "host submission: not finished after 5 s; its lists follow");
                            for (n, run) in held.iter().enumerate() {
                                let pipelines = run.pipeline_names();
                                let notes = run.notes.lock().unwrap_or_else(|e| e.into_inner());
                                tracing::warn!("  unfinished list {n}: {} commands, pipelines {pipelines:?}", notes.len());
                                for note in notes.iter().take(400) {
                                    tracing::warn!("  unfinished list {n} command: {}", note.0.chars().take(6000).collect::<String>());
                                }
                            }
                            wait_long(self.event, "a host submission");
                            tracing::warn!(ms = started.elapsed().as_millis(), submission = this_submission, "host submission: finished after all");
                        }
                        #[cfg(not(feature = "diagnostics"))]
                        {
                            let _waiting = crate::submitzones::within(crate::submitzones::Kind::Landings);
                            WaitForSingleObject(self.event, INFINITE);
                        }
                        stood(started);
                        working(true);
                    }
                    Err(e) => fail(format_args!("a synchronous submission could not be sent and waited for ({e})")),
                }
            }
            #[cfg(feature = "diagnostics")]
            if timing_on() {
                let frequency = unsafe { self.queues[crate::queues::GRAPHICS].GetTimestampFrequency() }.unwrap_or(1);
                let mut timed = 0.0;
                for (ms, op) in runs[i].slowest(frequency, usize::MAX) {
                    timed += ms;
                    crate::copystat::command_took(&op, ms);
                }
                use crate::copystat::C;
                let outside = (started.elapsed().as_secs_f64() * 1e3 - timed).max(0.0);
                crate::copystat::add(C::TimedGroups, 1);
                crate::copystat::add(if i == 0 { C::TimedOutsideFirstUs } else { C::TimedOutsideUs }, (outside * 1e3) as u64);
                let notes = runs[i].notes.lock().unwrap_or_else(|e| e.into_inner()).len();
                crate::copystat::add(C::UntimedCommands, notes.saturating_sub(STAMPS as usize - 1) as u64);
            }
            #[cfg(feature = "diagnostics")]
            if timing_on() && started.elapsed() > std::time::Duration::from_millis(50) {
                let frequency = unsafe { self.queues[crate::queues::GRAPHICS].GetTimestampFrequency() }.unwrap_or(1);
                let commands = runs[i].notes.lock().unwrap_or_else(|e| e.into_inner()).len();
                tracing::debug!(ms = started.elapsed().as_millis(), commands, "host lists: a slow one (timing run)");
                for (ms, op) in runs[i].slowest(frequency, 6) {
                    tracing::debug!("  slow list command, {ms:.1} ms: {op}");
                }
            }
            let _ = (i, started);
        }
        cut_executed.fire();
        let _ = &firsts;
        crate::cardzones::layers_unread();
        FINISHED.store(this_submission, Ordering::SeqCst);
        let gpu = prepared.elapsed();
        SUBMISSION_US[0].fetch_add((prepared - started).as_micros() as u64, Ordering::Relaxed);
        SUBMISSION_US[1].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::card_waited(gpu.as_micros() as u64, || {
            let pipelines: std::collections::BTreeSet<String> = runs
                .iter()
                .flat_map(|l| l.pipeline_names())
                .collect();
            let text = format!("{} lists, pipelines {pipelines:?}", runs.len());
            text.chars().take(1200).collect()
        });
        if gpu > std::time::Duration::from_millis(250) {
            let pipelines: std::collections::BTreeSet<String> = runs
                .iter()
                .flat_map(|l| l.pipeline_names())
                .collect();
            tracing::warn!(ms = gpu.as_millis(), lists = runs.len(), ?pipelines, "host submission: slow, over 250 ms");
        }
        if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
            for (n, run) in runs.iter().enumerate() {
                let pipelines = run.pipeline_names();
                tracing::error!("the submission at the removal, list {n} of {}: pipelines {pipelines:?}", runs.len());
            }
            fail(format_args!(
                "host GPU device removed after a submission of {} lists{}{}",
                runs.len(),
                self.removal_data(runs),
                last_notes(runs)
            ));
        }
        submitting(3, runs.len());
        crate::vmcalls::set(crate::vmcalls::Phase::Back);
        let copying = std::time::Instant::now();
        if let Some(card) = &card {
            self.card_back(card, &mut submitted, &mut std::collections::HashSet::new());
        }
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
        crate::copystat::submission_ends(lock, before);
        if crate::host::late() {
            crate::shadow::relay_fetched(*QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
        }
        bury(this_submission);
        working(was_working);
        None
    }

    fn removal_data(&self, runs: &[&HostList]) -> String {
        let Ok(dred) = self.device.cast::<ID3D12DeviceRemovedExtendedData1>() else {
            return if dred_on() { "; no device-removed data from this D3D12".to_owned() } else { String::new() };
        };
        let mut text = String::new();
        let mut fault_va = None;
        unsafe {
            if let Ok(fault) = dred.GetPageFaultAllocationOutput1()
                && fault.PageFaultVA != 0
            {
                let raw = fault.PageFaultVA;
                let va = sign_extended_fault(raw).unwrap_or(raw);
                fault_va = Some(va);
                text.push_str(&format!("; page fault at {raw:#x}"));
                if va != raw {
                    text.push_str(&format!(
                        " (read as {va:#x}: the runtime gave the address without its sign-extended top 16 bits)"
                    ));
                }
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
            }
            let crumbs = match dred.GetAutoBreadcrumbsOutput() {
                Ok(crumbs) => crumbs,
                Err(_) if !dred_on() => {
                    text.push_str(
                        "; no breadcrumbs: device-removed data is off (LEILA_D3D12_DRED=1 records the command \
                         each list stopped at and the faulting address)",
                    );
                    return text;
                }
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
            if progress.is_empty() && fault_va.is_none() {
                text.push_str(
                    "; no list was in flight and no page fault: the device was removed outside our command \
                     lists (on NVIDIA check the shader heap: leila.exe nv-profile)",
                );
            }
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
                    let markers: Vec<(u32, String)> = run.map_or_else(Vec::new, |r| {
                        let notes = r.notes.lock().unwrap_or_else(|e| e.into_inner());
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
                    if done > 0 {
                        text.push_str(&in_flight(history, &markers, done as usize));
                    } else if let Some(r) = run {
                        let pipelines = r.pipeline_names();
                        text.push_str(&format!(", its pipelines {pipelines:?}"));
                    }
                }
                plain = p.pNext;
            }
        }
        text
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
                    tracing::warn!(id = m.ID.0, severity = m.Severity.0, "D3D12 debug layer: {text}");
                    if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 && first_error.is_none() {
                        first_error = Some(text.to_owned());
                    }
                }
            }
            queue.ClearStoredMessages();
        }
        first_error
    }

    #[inline]
    fn with_target_views<R>(&self, f: impl FnOnce(&mut TargetViews) -> R) -> R {
        TARGET_VIEWS.with(|cell| {
            let mut slot = cell.borrow_mut();
            let views = slot.get_or_insert_with(|| {
                let heap = |kind, count| {
                    unsafe {
                        self.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: kind,
                            NumDescriptors: count,
                            ..Default::default()
                        })
                    }
                    .unwrap_or_else(|e| fail(format_args!("no heap for a thread's target views ({e})")))
                };
                let rtvs = heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV, RTV_CACHE_SLOTS as u32 + TARGET_SLOTS);
                let dsvs = heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV, DSV_CACHE_SLOTS as u32 + 1);
                let (rtv_start, dsv_start) = unsafe {
                    (
                        rtvs.GetCPUDescriptorHandleForHeapStart().ptr,
                        dsvs.GetCPUDescriptorHandleForHeapStart().ptr,
                    )
                };
                TargetViews {
                    _rtvs: rtvs,
                    _dsvs: dsvs,
                    rtv_start,
                    dsv_start,
                    epoch: TARGET_VIEW_EPOCH.load(Ordering::Acquire),
                    rtv_cache: ViewSlotCache::new(),
                    dsv_cache: ViewSlotCache::new(),
                }
            });
            let current = TARGET_VIEW_EPOCH.load(Ordering::Acquire);
            if views.epoch != current {
                views.rtv_cache.clear();
                views.dsv_cache.clear();
                views.epoch = current;
            }
            f(views)
        })
    }

    pub(crate) fn rtv(
        &self,
        slot: u32,
        resource: Option<&ID3D12Resource>,
        desc: Option<&D3D12_RENDER_TARGET_VIEW_DESC>,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(slot < TARGET_SLOTS, "render target slot {slot}");
        let raw = resource.map_or(0usize, |r| r.as_raw() as usize);
        let desc_key = match desc {
            None => Some(None),
            Some(d) => rtv_desc_key(d).map(Some),
        };
        self.with_target_views(|views| {
            let (index, hit) = match desc_key {
                Some(dk) => views.rtv_cache.lookup_or_alloc((raw, dk)),
                None => (RTV_CACHE_SLOTS + (slot % TARGET_SLOTS) as usize, false),
            };
            let handle = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: views.rtv_start + index * self.rtv_size as usize,
            };
            if hit {
                return handle;
            }
            let resource = match (resource, desc) {
                (Some(texture), Some(d))
                    if !crate::descriptor::host::in_texture(
                        texture,
                        &crate::descriptor::host::view_words(d),
                        2,
                        true,
                    ) =>
                {
                    None
                }
                _ => resource,
            };
            unsafe {
                self.device
                    .CreateRenderTargetView(resource, desc.map(|d| d as *const _), handle);
            }
            handle
        })
    }

    pub(crate) fn dsv(
        &self,
        resource: &ID3D12Resource,
        desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let raw = resource.as_raw() as usize;
        let desc_key = match desc {
            None => Some(None),
            Some(d) => dsv_desc_key(d).map(Some),
        };
        self.with_target_views(|views| {
            let (index, hit) = match desc_key {
                Some(dk) => views.dsv_cache.lookup_or_alloc((raw, dk)),
                None => (DSV_CACHE_SLOTS, false),
            };
            let handle = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: views.dsv_start + index * self.dsv_size as usize,
            };
            if hit {
                return handle;
            }
            unsafe {
                self.device
                    .CreateDepthStencilView(resource, desc.map(|d| d as *const _), handle);
            }
            handle
        })
    }
}

const CARD_CONST_FIRST: u64 = 256 << 10;
const CARD_CONST_FULL: u64 = 1 << 20;
const CARD_CONST_SPARE_MOST: u64 = 32 << 20;

fn card_const_pool_switch(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

fn card_const_pool_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LEILA_CARD_CONST_POOL").ok();
        let on = card_const_pool_switch(raw.as_deref());
        if on {
            tracing::info!("list constants on the card: slabs shared from a 32 MiB spare pool (LEILA_CARD_CONST_POOL)");
        }
        on
    })
}

struct CardConstPool<T> {
    first: Vec<T>,
    full: Vec<T>,
    bytes: u64,
}

impl<T> CardConstPool<T> {
    fn new() -> Self {
        CardConstPool { first: Vec::new(), full: Vec::new(), bytes: 0 }
    }

    fn take(&mut self, size: u64) -> Option<T> {
        let slot = match size {
            CARD_CONST_FIRST => &mut self.first,
            CARD_CONST_FULL => &mut self.full,
            _ => return None,
        };
        let slab = slot.pop()?;
        self.bytes -= size;
        Some(slab)
    }

    fn give(&mut self, slabs: &mut Vec<(T, u64)>) {
        let mut i = 0;
        while i < slabs.len() {
            let size = slabs[i].1;
            let fits = (size == CARD_CONST_FIRST || size == CARD_CONST_FULL)
                && size <= CARD_CONST_SPARE_MOST.saturating_sub(self.bytes);
            if fits {
                self.bytes += size;
                let (slab, _) = slabs.swap_remove(i);
                if size == CARD_CONST_FIRST {
                    self.first.push(slab);
                } else {
                    self.full.push(slab);
                }
            } else {
                i += 1;
            }
        }
    }
}

static CARD_CONST_SPARE: OnceLock<Mutex<CardConstPool<ID3D12Resource>>> = OnceLock::new();

fn take_card_const_slab(host: &Host, size: u64) -> Option<ID3D12Resource> {
    if let Some(pool) = CARD_CONST_SPARE.get() {
        let mut pool = pool.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slab) = pool.take(size) {
            return Some(slab);
        }
    }
    let buffer = host.uav_buffer(Pool::Bind, size)?;
    name(&buffer, || "list constants on the card".into());
    Some(buffer)
}

fn return_card_const_slabs(mut slabs: Vec<(ID3D12Resource, u64)>) {
    if slabs.is_empty() {
        return;
    }
    {
        let pool = CARD_CONST_SPARE.get_or_init(|| Mutex::new(CardConstPool::new()));
        let mut pool = pool.lock().unwrap_or_else(|e| e.into_inner());
        pool.give(&mut slabs);
    }
    drop(slabs);
}

#[derive(Default)]
struct CardConstants {
    slabs: Vec<(ID3D12Resource, u64)>,
    used: u64,
    readable: bool,
}

fn card_const_slab_size(pool: bool, empty: bool, room: u64) -> Option<u64> {
    if !pool {
        return (room <= CARD_CONST_FULL).then_some(CARD_CONST_FULL);
    }
    if empty && room <= CARD_CONST_FIRST {
        Some(CARD_CONST_FIRST)
    } else if room <= CARD_CONST_FULL {
        Some(CARD_CONST_FULL)
    } else {
        None
    }
}

impl CardConstants {
    fn alloc(&mut self, host: &Host, room: u64, pool: bool) -> Option<(ID3D12Resource, u64, bool)> {
        if let Some((slab, cap)) = self.slabs.last() {
            if self.used + room <= *cap {
                let at = self.used;
                self.used += room;
                return Some((slab.clone(), at, self.readable));
            }
            if !pool {
                return None;
            }
        }
        let size = card_const_slab_size(pool, self.slabs.is_empty(), room)?;
        let slab = if pool {
            take_card_const_slab(host, size)?
        } else {
            let buffer = host.uav_buffer(Pool::Bind, size)?;
            name(&buffer, || "list constants on the card".into());
            buffer
        };
        self.slabs.push((slab.clone(), size));
        self.used = room;
        self.readable = false;
        Some((slab, 0, false))
    }

    fn reset(&mut self) {
        self.used = 0;
        self.readable = false;
    }

    fn take_slabs(&mut self) -> Vec<(ID3D12Resource, u64)> {
        self.used = 0;
        self.readable = false;
        std::mem::take(&mut self.slabs)
    }
}

#[cfg(test)]
mod card_const_pool_tests {
    use super::*;

    #[test]
    fn pooled_slabs_take_matching_sizes_and_cap_spare_bytes() {
        let mut pool: CardConstPool<u32> = CardConstPool::new();
        let mut slabs = vec![(1, CARD_CONST_FIRST), (2, CARD_CONST_FULL), (3, CARD_CONST_FIRST), (4, 1234)];
        pool.give(&mut slabs);
        assert_eq!(slabs, vec![(4, 1234)], "odd sizes are not pooled");
        assert_eq!(pool.bytes, 2 * CARD_CONST_FIRST + CARD_CONST_FULL);
        assert!(pool.take(CARD_CONST_FIRST).is_some());
        assert!(pool.take(CARD_CONST_FULL).is_some());
        assert_eq!(pool.bytes, CARD_CONST_FIRST);
        assert!(pool.take(CARD_CONST_FIRST).is_some());
        assert_eq!(pool.take(CARD_CONST_FIRST), None);
        assert_eq!(pool.take(CARD_CONST_FULL + 1), None);
        assert_eq!(pool.bytes, 0);

        let mut many: Vec<(u32, u64)> = (0..200).map(|i| (i, CARD_CONST_FIRST)).collect();
        pool.give(&mut many);
        let kept = (CARD_CONST_SPARE_MOST / CARD_CONST_FIRST) as usize;
        assert_eq!(pool.bytes, CARD_CONST_SPARE_MOST);
        assert_eq!(many.len(), 200 - kept);
        assert!(pool.take(CARD_CONST_FIRST).is_some());
        assert_eq!(pool.bytes, CARD_CONST_SPARE_MOST - CARD_CONST_FIRST);
    }

    #[test]
    fn new_slab_sizes_keep_the_old_allocation_off_and_pool_small_first_when_on() {
        assert_eq!(card_const_slab_size(false, true, 256), Some(CARD_CONST_FULL));
        assert_eq!(card_const_slab_size(false, true, CARD_CONST_FULL), Some(CARD_CONST_FULL));
        assert_eq!(card_const_slab_size(false, true, CARD_CONST_FULL + 1), None);
        assert_eq!(card_const_slab_size(true, true, 256), Some(CARD_CONST_FIRST));
        assert_eq!(card_const_slab_size(true, true, CARD_CONST_FIRST), Some(CARD_CONST_FIRST));
        assert_eq!(card_const_slab_size(true, true, CARD_CONST_FIRST + 1), Some(CARD_CONST_FULL));
        assert_eq!(card_const_slab_size(true, false, 256), Some(CARD_CONST_FULL));
        assert_eq!(card_const_slab_size(true, false, CARD_CONST_FULL + 1), None);
    }

    #[test]
    fn card_const_pool_switch_is_off_by_default() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("no"), Some("x")] {
            assert!(!card_const_pool_switch(off), "{off:?}");
        }
        for on in ["1", "on", "TRUE", " yes "] {
            assert!(card_const_pool_switch(Some(on)), "{on:?}");
        }
    }
}

impl Drop for HostList {
    fn drop(&mut self) {
        crate::arc_lists::dropping(&self.list);
        if !card_const_pool_on() {
            return;
        }
        let Ok(card_constants) = self.card_constants.get_mut() else {
            return;
        };
        if let Some(c) = card_constants.as_mut() {
            return_card_const_slabs(c.take_slabs());
        }
    }
}

impl HostList {
    #[cfg(feature = "diagnostics")]
    fn stamps(&self) -> Option<&(ID3D12QueryHeap, ID3D12Resource)> {
        if !timing_on() {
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
                crate::hostmem::committed(Pool::Diagnostics, &readback, back.as_ref()?);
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
                let full = &notes[i].0;
                let mut text: String = full.chars().take(300).collect();
                if text.len() < full.len()
                    && let Some(at) = full.rfind(" {mem ")
                {
                    text.push_str(&full[at..]);
                }
                (ticks as f64 * 1e3 / frequency.max(1) as f64, text)
            })
            .collect();
        times.sort_by(|a, b| b.0.total_cmp(&a.0));
        times.truncate(n);
        times
    }

    pub(crate) fn close(&self) {
        self.reads_owed();
        self.flush_pending_barriers();
        crate::query::close(self);
        self.card_budget_out();
        self.deferred().at_close.run(true);
        self.own_back();
        crate::drawstat::close(self);
        crate::cardzones::close(self);
        let open = self.pix_depth.swap(0, Ordering::Relaxed);
        for _ in 0..open {
            unsafe { self.list.EndEvent() };
        }
        #[cfg(feature = "diagnostics")]
        if let Some((heap, back)) = self.stamps() {
            let count = (self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32).min(STAMPS - 1);
            unsafe {
                self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, count);
                self.list.ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, count + 1, back, 0);
            }
        }
        if let Err(e) = unsafe { self.list.Close() } {
            fail(format_args!(
                "a host command list did not close ({e}): a command recorded into it was invalid"
            ));
        }
        self.closed_side(LEASE_LIST);
    }

    pub(crate) fn reset(&self) {
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        self._alive.used();
        if !crate::perf_flags::opt_list_reuse() || self.dirty.load(Ordering::Relaxed) {
            self.clear();
        }
        self.open();
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::ResetNs, started.elapsed().as_nanos() as u64);
    }

    pub(crate) fn open(&self) {
        if let Err(e) = self.open_side(LEASE_LIST, &self.list) {
            fail(format_args!("a host command list did not reset ({e})"));
        }
    }

    pub(crate) fn release(&self) {
        self.clear();
        *self.leases.lock().unwrap_or_else(|e| e.into_inner()) = [None, None, None];
    }

    pub(crate) fn released(&self) -> bool {
        self.leases.lock().unwrap_or_else(|e| e.into_inner())[LEASE_LIST].is_none()
    }

    fn open_side(&self, side: usize, list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
        let mut leases = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        leases[side] = None;
        let kind = crate::queues::allocator_kind(self.compute && side != LEASE_BEHIND);
        let lease = crate::submitzones::host(|| crate::allocators::open(kind, list))?;
        leases[side] = Some(lease);
        if side == LEASE_LIST {
            self.dirty.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    fn closed_side(&self, side: usize) {
        if let Some(lease) = &self.leases.lock().unwrap_or_else(|e| e.into_inner())[side] {
            lease.closed();
        }
    }

    pub(crate) fn bundles_done(&self) {
        if let Some(bundles) = self.bundles.get() {
            bundles.lock().unwrap_or_else(|e| e.into_inner()).retire();
        }
    }

    fn clear(&self) {
        self.bundles_done();
        self._alive.used();
        self.id.store(fresh_id(), Ordering::Relaxed);
        {
            let mut deferred = self.deferred();
            deferred.clear();
            for held in &self.held_lately {
                held.store(0, Ordering::Relaxed);
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::texlevels::reset(std::ptr::from_ref(self) as usize);
        crate::query::reset(self);
        self.zones.reset();
        self.drawstat.reset();
        self.named.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.private.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.away.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.has_away.store(false, Ordering::Relaxed);
        self.has_barrier.store(false, Ordering::Relaxed);
        self.own_work.store(false, Ordering::Relaxed);
        self.has_pending_barriers.store(false, Ordering::Relaxed);
        self.plain_run.store(0, Ordering::Relaxed);
        self.pending_barriers.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.has_reads.store(false, Ordering::Relaxed);
        self.reads.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.last.store(crate::waits::NOTHING, Ordering::Relaxed);
        self.has_twin_sync.store(false, Ordering::Relaxed);
        self.twin_sync.lock().unwrap_or_else(|e| e.into_inner()).entries.clear();
        self.cut_units.store(0, Ordering::Relaxed);
        self.dirty.store(false, Ordering::Relaxed);
        self.twins.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.pass_state.store(false, Ordering::Relaxed);
        self.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.shared_pipelines.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.card_reads.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.rt_read.store(false, Ordering::Relaxed);
        self.rt_write.store(false, Ordering::Relaxed);
        self.repeat.store(0, Ordering::Relaxed);
        self.hudless.store(0, Ordering::Relaxed);
        {
            let pooled = card_const_pool_on();
            let slabs = {
                let mut guard = self.card_constants.lock().unwrap_or_else(|e| e.into_inner());
                match guard.as_mut() {
                    Some(c) if pooled => Some(c.take_slabs()),
                    Some(c) => {
                        c.reset();
                        None
                    }
                    None => None,
                }
            };
            if let Some(slabs) = slabs {
                return_card_const_slabs(slabs);
            }
        }
        self.notes.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.pix_depth.store(0, Ordering::Relaxed);
        {
            let mut scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
            (scratch.current, scratch.used) = (0, 0);
            give_chunks(std::mem::take(&mut scratch.chunks));
        }
    }

    pub(crate) fn private_use(&self, resource: &ID3D12Resource, write: bool) {
        if !crate::queues::tracked_features() {
            return;
        }
        let key = resource.as_raw() as usize;
        let mut map = self.private.lock().unwrap_or_else(|e| e.into_inner());
        *map.entry(key).or_insert(false) |= write;
    }

    #[cfg_attr(feature = "diagnostics", track_caller)]
    pub(crate) fn uses(&self, resource: crate::object::This, copy: &std::sync::Arc<crate::resource::HostTexture>, wanted: u32) -> bool {
        let legal = legal_for(copy.flags(), wanted);
        if copy.rest().is_some() {
            self.own_use(copy, wanted);
        }
        if crate::copyback::writes(legal) {
            self.deferred().wrote.entry(resource as usize).or_insert_with(|| copy.clone());
            #[cfg(feature = "diagnostics")]
            copy.note_list_write();
        }
        let write = wanted & WRITE_STATES != 0;
        if write {
            self.invalidate_twin_for_raw(copy.texture.as_raw() as usize);
        }
        let class = use_class(wanted);
        let (before, _new) = {
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            let n = named.entry(std::sync::Arc::as_ptr(copy) as usize).or_insert_with(|| Named::of(copy));
            let before = std::mem::replace(&mut n.last, class);
            if before != class {
                n.seen = 0;
            }
            let new = n.seen & wanted != wanted || wanted == 0 && before != class;
            n.seen |= wanted;
            n.write |= write;
            (before, new)
        };
        #[cfg(feature = "diagnostics")]
        if _new && copy.rest().is_none() {
            const UNORDERED_ACCESS: u32 = 0x8;
            let needed = if wanted == UNORDERED_ACCESS { wanted } else { legal };
            crate::barriers::used(self, resource as usize, needed, std::panic::Location::caller());
        }
        if before == class {
            return false;
        }
        self.uses_changed.fetch_add(1, Ordering::Relaxed);
        if write && before != 0 {
            self.texture_writes.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    pub(crate) fn texture_writes(&self) -> u64 {
        self.texture_writes.load(Ordering::Relaxed)
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn last_use(&self, copy: &std::sync::Arc<crate::resource::HostTexture>) -> Option<u32> {
        let named = self.named.lock().unwrap_or_else(|e| e.into_inner());
        named.get(&(std::sync::Arc::as_ptr(copy) as usize)).map(|n| n.last).filter(|&last| last != 0)
    }

    pub(crate) fn uses_key(&self) -> (u64, u64) {
        (self.id(), self.uses_changed.load(Ordering::Relaxed))
    }

    pub(crate) fn stated(
        &self,
        copy: &std::sync::Arc<crate::resource::HostTexture>,
        barrier: &crate::barriers::Texture,
        written: bool,
        terminal: bool,
    ) {
        copy.note_recorded(barrier.sub, barrier.layout[1]);
        {
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            let n = named.entry(std::sync::Arc::as_ptr(copy) as usize).or_insert_with(|| Named::of(copy));
            n.write |= written;
            n.none[0] |= barrier.sync[0] == crate::barriers::SYNC_NONE;
            n.none[1] |= terminal;
        }
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).push((copy.clone(), barrier.sub, barrier.layout[1]));
    }

    fn layouts_submitted(&self) {
        for (copy, sub, layout) in self.entries.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            copy.stated(*sub, *layout);
        }
    }

    pub(crate) fn layout_now(&self, copy: &std::sync::Arc<crate::resource::HostTexture>) -> Option<u32> {
        if copy.shape() != [1, 1, 1] {
            return None;
        }
        self.layout_of_now(copy, 0)
    }

    pub(crate) fn layout_of_now(
        &self,
        copy: &std::sync::Arc<crate::resource::HostTexture>,
        subresource: u32,
    ) -> Option<u32> {
        let initial = copy.layout_of(subresource)?;
        let shape = copy.shape();
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let relevant = entries.iter().filter_map(|(held, sub, stated)| {
            std::sync::Arc::ptr_eq(held, copy).then_some((*sub, *stated))
        });
        crate::barriers::resolve_subresource_layout(shape, initial, relevant, subresource)
    }

    pub(crate) fn layout_stated_here(
        &self,
        copy: &std::sync::Arc<crate::resource::HostTexture>,
        subresource: u32,
    ) -> Option<u32> {
        let shape = copy.shape();
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries
            .iter()
            .rev()
            .find(|(held, sub, _)| {
                std::sync::Arc::ptr_eq(held, copy) && crate::barriers::subresource_in_range(shape, *sub, subresource)
            })
            .map(|(_, _, layout)| *layout)
    }

    pub(crate) fn layouts_for_read_copy(
        &self,
        copy: &std::sync::Arc<crate::resource::HostTexture>,
        fallback_layout: u32,
    ) -> Vec<([u32; 6], u32)> {
        let in_list: Vec<([u32; 6], u32)> = {
            let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            entries
                .iter()
                .filter(|(held, _, _)| std::sync::Arc::ptr_eq(held, copy))
                .map(|(_, sub, stated)| (*sub, *stated))
                .collect()
        };
        let starts_whole = in_list.first().is_some_and(|(sub, _)| sub[1] == 0 && sub[0] == u32::MAX);
        let submitted = if in_list.is_empty() || !starts_whole { copy.layouts() } else { Vec::new() };
        resolve_layouts_for_read_copy(copy.shape(), &submitted, &in_list, fallback_layout)
    }

    pub(crate) fn guide_layout_of_now(
        &self,
        copy: &std::sync::Arc<crate::resource::HostTexture>,
        subresource: u32,
    ) -> Option<u32> {
        if subresource == 0
            && self.layout_stated_here(copy, 0).is_none()
            && let Some(recorded) = copy.recorded_layout0()
        {
            return Some(recorded);
        }
        self.layout_of_now(copy, subresource)
    }

    pub(crate) fn after_signal(&self, work: impl FnOnce(QueueFence) + Send + 'static) {
        self.deferred().after_signal.push(Box::new(work));
    }

    #[inline]
    pub(crate) fn mark_work(&self) {
        self.own_work.store(true, Ordering::Relaxed);
        self.note_gpu_work();
    }

    fn own_use(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, wanted: u32) {
        let Some(rest) = copy.rest() else { return };
        let to = own_to(rest, use_on(self.compute, legal_for(copy.flags(), wanted)));
        let from = {
            let mut away = self.away.lock().unwrap_or_else(|e| e.into_inner());
            let at = away.iter().position(|(c, _)| std::sync::Arc::ptr_eq(c, copy));
            let from = at.map_or(rest, |at| away[at].1);
            if from == to {
                return;
            }
            if !takes_states(self.compute, from, to) {
                crate::queues::give_up(format_args!("a move of a texture of the layer's from state {from:#x} to {to:#x}"));
                return;
            }
            match at {
                Some(at) if to == rest => drop(away.swap_remove(at)),
                Some(at) => away[at].1 = to,
                None => {
                    away.push((copy.clone(), to));
                    self.has_away.store(true, Ordering::Relaxed);
                }
            }
            from
        };
        self.flush_pending_barriers();
        let barrier = transition(&copy.texture, D3D12_RESOURCE_STATES(from as i32), D3D12_RESOURCE_STATES(to as i32));
        crate::waits::noted(Some(self), crate::waits::By::Own);
        unsafe { self.list.ResourceBarrier(&[barrier]) };
    }

    fn own_back(&self) {
        if crate::perf_flags::opt_list_reuse() && !self.has_away.swap(false, Ordering::Relaxed) {
            return;
        }
        let away = std::mem::take(&mut *self.away.lock().unwrap_or_else(|e| e.into_inner()));
        let barriers: Vec<D3D12_RESOURCE_BARRIER> = away
            .iter()
            .filter_map(|(copy, state)| {
                let (from, rest) = (*state, copy.rest()?);
                (from != rest).then(|| {
                    transition(&copy.texture, D3D12_RESOURCE_STATES(from as i32), D3D12_RESOURCE_STATES(rest as i32))
                })
            })
            .collect();
        if !barriers.is_empty() {
            crate::waits::noted(Some(self), crate::waits::By::Own);
            unsafe { self.list.ResourceBarrier(&barriers) };
        }
    }

    pub(crate) fn holds_twin(&self, twin: &std::sync::Arc<crate::resource::Twin>) {
        self.twins.lock().unwrap_or_else(|e| e.into_inner()).entry(std::sync::Arc::as_ptr(twin) as usize).or_insert_with(|| twin.clone());
    }

    fn twin_copy(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
        colour: bool,
    ) -> bool {
        const UNORDERED_ACCESS: u32 = 0x8;
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        if twin.through.is_some() && sub != crate::barriers::WHOLE {
            #[cfg(feature = "diagnostics")]
            crate::barriers::stats::add(crate::barriers::stats::TWINS_NOT, 1);
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    ?sub,
                    "title barriers: one takes a range of a depth texture with a stencil plane into or out of \
                     unordered access; the planes' twins are copied whole, and this one is not (said once; counted)"
                );
            });
            return false;
        }
        let mut requested = sub;
        let mut known = None;
        if crate::perf_flags::twin_versioning() {
            let shape = depth.shape();
            if let Some(next) = TwinSync::for_copy(
                depth.texture.as_raw() as usize,
                twin.colour.texture.as_raw() as usize,
                sub,
                shape,
                twin.plane.is_some(),
            ) {
                if self.has_twin_sync.load(Ordering::Relaxed) {
                    let tracker = self.twin_sync.lock().unwrap_or_else(|e| e.into_inner());
                    if tracker.covers(next) {
                        return false;
                    }
                    if let Some((union, strip)) = tracker.extend(next) {
                        requested = strip;
                        known = Some(union);
                    } else {
                        known = Some(next);
                    }
                } else {
                    known = Some(next);
                }
            }
        }
        self.holds_twin(twin);
        if !colour {
            let mut named = self.named.lock().unwrap_or_else(|e| e.into_inner());
            named.entry(std::sync::Arc::as_ptr(depth) as usize).or_insert_with(|| Named::of(depth)).write = true;
        }
        crate::cardzones::own(self, "layer: depth textures and their twins");
        self.own_use(&twin.colour, if colour { COPY_DEST } else { COPY_SOURCE });
        let sub = if requested == sub && known.is_some_and(|range| range.is_whole(depth.shape())) {
            crate::barriers::WHOLE
        } else {
            requested
        };
        record_twin_copy(&self.list, depth, twin, sub, colour);
        self.note_work();
        self.own_use(&twin.colour, UNORDERED_ACCESS);
        if let Some(entry) = known {
            let mut tracker = self.twin_sync.lock().unwrap_or_else(|e| e.into_inner());
            tracker.record(entry);
            self.has_twin_sync.store(true, Ordering::Relaxed);
        }
        true
    }

    pub(crate) fn twin_in(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
    ) {
        if self.twin_copy(depth, twin, sub, true) {
            #[cfg(feature = "diagnostics")]
            crate::barriers::stats::add(crate::barriers::stats::TWINS_IN, 1);
        }
    }

    pub(crate) fn twin_out(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sub: [u32; 6],
    ) {
        const UNORDERED_ACCESS: u32 = 0x8;
        const PIXEL_SHADER_RESOURCE: u32 = 0x80;
        assert!(!self.compute, "depth twin requires DIRECT preflight");
        if !self.twin_copy(depth, twin, sub, false) {
            return;
        }
        #[cfg(feature = "diagnostics")]
        crate::barriers::stats::add(crate::barriers::stats::TWINS_OUT, 1);
        let Some(plane) = &twin.plane else { return };
        crate::query::outside(self, || {
            let [write, back] = crate::barriers::depth_written(depth);
            crate::barriers::record_textures(&self.list, &[write]);
            self.own_use(plane, PIXEL_SHADER_RESOURCE);
            record_plane_pass(&self.list, &depth.texture, &plane.texture);
            self.own_use(plane, UNORDERED_ACCESS);
            crate::barriers::record_textures(&self.list, &[back]);
        });
        self.pass_state.store(true, Ordering::Relaxed);
    }

    pub(crate) fn pass_state_left(&self) -> bool {
        self.pass_state.load(Ordering::Relaxed) && self.pass_state.swap(false, Ordering::Relaxed)
    }

    fn prelude(&self, noted: &mut PreludeNotes) -> Option<ID3D12CommandList> {
        let _zone = leila_tracy::zone!("list prelude");
        let fills = std::mem::take(&mut *self.card_fills.lock().unwrap_or_else(|e| e.into_inner()));
        noted.read.extend(fills.iter().map(|(_, _, shadow, _, _)| std::sync::Arc::as_ptr(shadow) as usize));
        if fills.is_empty() {
            return None;
        }
        let Some(list) = self.prelude.get_or_init(|| host().and_then(|h| h.prelude_list(self.compute))).as_ref() else {
            fail(format_args!("no host list for a prelude"));
        };
        let recorded = unsafe {
            self.open_side(LEASE_PRELUDE, list).and_then(|()| {
                crate::cardzones::layer(list, false, "layer: preludes");
                FILL_LATE[5].fetch_add(1, Ordering::Relaxed);
                scoped_uav_barriers(list, fills.iter().map(|(_, _, shadow, _, _)| &shadow.buffer));
                let mut chunks: Vec<&ID3D12Resource> = Vec::new();
                for (chunk, at, shadow, from, len) in &fills {
                    list.CopyBufferRegion(chunk, *at, &shadow.buffer, *from, *len);
                    if !chunks.iter().any(|c| c.as_raw() == chunk.as_raw()) {
                        chunks.push(chunk);
                    }
                }
                let read: Vec<D3D12_RESOURCE_BARRIER> = chunks
                    .iter()
                    .map(|c| {
                        let read = D3D12_RESOURCE_STATE_GENERIC_READ.0 as u32;
                        let read = if self.compute { read & COMPUTE_STATES } else { read };
                        transition(c, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATES(read as i32))
                    })
                    .collect();
                list.ResourceBarrier(&read);
                crate::cardzones::layer_close(list);
                list.Close()
            })
        };
        if let Err(e) = recorded {
            fail(format_args!("a host prelude did not record ({e})"));
        }
        self.closed_side(LEASE_PRELUDE);
        drop(fills);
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
        if !dred_on() {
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
            self.marker(what, range);
            crate::copystat::add(crate::copystat::C::NoteNs, started.elapsed().as_nanos() as u64);
        }
    }

    #[cfg(not(feature = "diagnostics"))]
    pub(crate) fn note_program(&self, what: impl FnOnce() -> String) {
        if dred_on() {
            self.marker(what(), None);
        }
    }

    fn marker(&self, what: String, range: Option<(u64, u64)>) {
        let text: Vec<u16> = what.encode_utf16().chain([0]).collect();
        const UNICODE: u32 = 0;
        unsafe {
            self.list.SetMarker(UNICODE, Some(text.as_ptr().cast()), 2 * text.len() as u32)
        };
        self.notes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((what, range));
    }

    pub(crate) fn pix_set_marker(&self, name: &str) {
        let notes = dred_on().then(|| self.notes.lock().unwrap_or_else(|e| e.into_inner()));
        let text = if let Some(_notes) = notes.as_ref() {
            #[cfg(feature = "diagnostics")]
            {
                let at = _notes.len() as u32;
                if let Some((heap, _)) = self.stamps() && at < STAMPS - 1 {
                    unsafe { self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, at) };
                }
            }
            std::borrow::Cow::Owned(format!("pix: {name}"))
        } else {
            std::borrow::Cow::Borrowed(name)
        };
        crate::pix::with_utf16_nul(&text, |wide| {
            unsafe {
                self.list.SetMarker(
                    crate::pix::METADATA_UNICODE,
                    Some(wide.as_ptr().cast()),
                    (wide.len() * 2) as u32,
                );
            }
        });
        if let Some(mut notes) = notes {
            notes.push((text.into_owned(), None));
        }
    }

    pub(crate) fn pix_begin_event(&self, name: &str) {
        crate::pix::with_utf16_nul(name, |wide| {
            unsafe {
                self.list.BeginEvent(
                    crate::pix::METADATA_UNICODE,
                    Some(wide.as_ptr().cast()),
                    (wide.len() * 2) as u32,
                );
            }
        });
        self.pix_depth.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn pix_end_event(&self) {
        if self
            .pix_depth
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |d| d.checked_sub(1))
            .is_ok()
        {
            unsafe { self.list.EndEvent() };
        }
    }

    #[cfg(test)]
    pub(crate) fn pix_depth(&self) -> u32 {
        self.pix_depth.load(Ordering::Relaxed)
    }

    pub(crate) fn mark(&self, repeat: Repeat) {
        let bits = u8::from(repeat.syncs) | (u8::from(repeat.again) << 1) | (u8::from(repeat.worked) << 2);
        self.repeat.store(bits, Ordering::Relaxed);
    }

    fn repeat(&self) -> Repeat {
        let bits = self.repeat.load(Ordering::Relaxed);
        Repeat { syncs: bits & 1 != 0, again: bits & 2 != 0, worked: bits & 4 != 0 }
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

    pub(crate) fn mark_title(&mut self) {
        self.title = true;
    }

    pub(crate) fn is_title(&self) -> bool {
        self.title
    }

    pub(crate) fn queue_barriers(&self, globals: &[crate::barriers::Global], textures: &[crate::barriers::Texture]) {
        let mut pending = self.pending_barriers.lock().unwrap_or_else(|e| e.into_inner());
        if !pending.try_merge(globals, textures) {
            if crate::waits::Fewer::Early.on() {
                let (mut globals, mut textures) = (globals.to_vec(), textures.to_vec());
                pending.take_early(&mut globals, &mut textures);
                self.replace_pending(&mut pending, &globals, &textures);
            } else {
                self.replace_pending(&mut pending, globals, textures);
            }
        }
        self.has_pending_barriers.store(true, Ordering::Relaxed);
    }

    fn replace_pending(
        &self,
        pending: &mut crate::barriers::Batch,
        globals: &[crate::barriers::Global],
        textures: &[crate::barriers::Texture],
    ) {
        if globals.is_empty() && textures.is_empty() {
            return;
        }
        self.record_pending(pending);
        let merged = pending.try_merge(globals, textures);
        debug_assert!(merged, "an empty pending batch takes any call");
    }

    fn record_pending(&self, pending: &mut crate::barriers::Batch) {
        if !pending.is_empty() {
            crate::waits::noted(Some(self), crate::waits::By::Title);
        }
        pending.record(&self.list7);
        pending.clear();
    }

    pub(crate) fn has_reads(&self) -> bool {
        self.has_reads.load(Ordering::Relaxed)
    }

    pub(crate) fn with_reads(&self, f: impl FnOnce(&mut crate::barriers::Reads)) {
        let mut reads = self.reads.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut reads);
        self.has_reads.store(!reads.is_empty(), Ordering::Relaxed);
    }

    fn reads_owed(&self) {
        if !self.has_reads.swap(false, Ordering::Relaxed) {
            return;
        }
        let owed = self.reads.lock().unwrap_or_else(|e| e.into_inner()).owed();
        if !owed.is_empty() {
            crate::waits::owed(owed.len());
            self.queue_barriers(&owed, &[]);
        }
    }

    #[inline]
    pub(crate) fn note_work(&self) {
        self.last.store(crate::waits::WORK, Ordering::Relaxed);
    }

    pub(crate) fn waited(&self) -> u8 {
        self.last.swap(crate::waits::WAIT, Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn flush_pending_barriers(&self) {
        if !self.has_pending_barriers.load(Ordering::Relaxed) {
            return;
        }
        self.flush_pending_barriers_slow();
    }

    #[cold]
    fn flush_pending_barriers_slow(&self) {
        if !self.has_pending_barriers.swap(false, Ordering::Relaxed) {
            return;
        }
        self.plain_run.store(0, Ordering::Relaxed);
        let mut pending = self.pending_barriers.lock().unwrap_or_else(|e| e.into_inner());
        self.record_pending(&mut pending);
    }

    #[inline]
    pub(crate) fn flush_before_dispatch(&self, p: &crate::pipeline::host::HostPipeline) {
        if crate::flip::on(crate::flip::DROP_UAV_WAITS) && crate::ablate::plain(p) {
            self.flush_before_plain();
        } else {
            self.flush_pending_barriers();
        }
    }

    pub(crate) fn in_plain_run(&self) -> bool {
        self.plain_run.load(Ordering::Relaxed) != 0
    }

    #[cold]
    fn flush_before_plain(&self) {
        let run = self.plain_run.load(Ordering::Relaxed);
        if run == 0 {
            self.flush_pending_barriers();
            self.plain_run.store(1, Ordering::Relaxed);
            self.has_pending_barriers.store(true, Ordering::Relaxed);
            return;
        }
        let mut pending = self.pending_barriers.lock().unwrap_or_else(|e| e.into_inner());
        if run == 2 {
            if let Some(dropped) = pending.owe(&self.list7) {
                crate::ablate::did(crate::flip::DROP_UAV_WAITS, dropped);
                return;
            }
        } else if pending.is_empty() {
            return;
        }
        pending.pay(&self.list7);
        self.plain_run.store(2, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn twin_sync_active(&self) -> bool {
        self.has_twin_sync.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn note_gpu_work(&self) {
        if self.has_twin_sync.load(Ordering::Relaxed) {
            self.clear_twin_sync();
        }
    }

    #[inline]
    pub(crate) fn note_gpu_work_preserving(&self, preserves: bool) {
        if !preserves {
            self.note_gpu_work();
        }
    }

    #[cold]
    fn clear_twin_sync(&self) {
        self.has_twin_sync.store(false, Ordering::Relaxed);
        self.twin_sync.lock().unwrap_or_else(|e| e.into_inner()).entries.clear();
    }

    fn invalidate_twin_for_raw(&self, raw: usize) {
        if !self.has_twin_sync.load(Ordering::Relaxed) {
            return;
        }
        let mut tracker = self.twin_sync.lock().unwrap_or_else(|e| e.into_inner());
        tracker.invalidate_resource(raw);
        if tracker.is_empty() {
            self.has_twin_sync.store(false, Ordering::Relaxed);
        }
    }

    pub(crate) fn noted_barrier(&self) {
        self.has_barrier.store(true, Ordering::Relaxed);
    }

    pub(crate) fn cut_units(&self) -> u64 {
        self.cut_units.load(Ordering::Relaxed)
    }

    pub(crate) fn add_cut_units(&self, units: u64) {
        self.cut_units.fetch_add(units, Ordering::Relaxed);
    }

    pub(crate) fn note_rt_read(&self) {
        self.rt_read.store(true, Ordering::Relaxed);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub(crate) fn note_rt_write(&self) {
        self.rt_write.store(true, Ordering::Relaxed);
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub(crate) fn untouched(&self) -> bool {
        if self.own_work.load(Ordering::Relaxed) {
            return false;
        }
        {
            let deferred = self.deferred();
            if !(deferred.copies.is_empty()
                && deferred.uploads.is_empty()
                && deferred.kept.is_empty()
                && deferred.copies_held.is_empty()
                && deferred.held.is_empty()
                && deferred.textures.is_empty()
                && deferred.writes.is_empty()
                && deferred.backs.is_empty()
                && deferred.at_close.is_empty())
            {
                return false;
            }
        }
        self.named.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    fn skippable_after_steps(&self) -> bool {
        !self.has_barrier.load(Ordering::Relaxed)
            && !self.own_work.load(Ordering::Relaxed)
            && !self.queries.has_work()
            && self.named.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    pub(crate) fn used_pipeline(&self, name: &str) {
        let mut pipelines = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        if !pipelines.contains(name) {
            pipelines.insert(name.to_owned());
        }
    }

    pub(crate) fn used_shared_pipeline(&self, name: &std::sync::Arc<str>) {
        self.shared_pipelines.lock().unwrap_or_else(|e| e.into_inner()).push(name.clone());
    }

    fn pipeline_names(&self) -> std::collections::BTreeSet<String> {
        let mut names = self.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let shared = self.shared_pipelines.lock().unwrap_or_else(|e| e.into_inner());
        names.extend(shared.iter().map(|name| name.to_string()));
        names
    }

    fn deferred(&self) -> std::sync::MutexGuard<'_, Deferred> {
        self.deferred.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn defer_copy(&self, dst: *mut u8, src: *const u8, len: usize, from: StepFrom) {
        let mut deferred = self.deferred();
        deferred
            .copies
            .push(Step::Copy(dst as usize, src as usize, len, from));
        deferred.refreshed.clear();
        deferred.table_constants.clear();
        self.refresh_epoch.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn table_constants_once(
        &self,
        src: *const u8,
        len: usize,
    ) -> Option<(windows::core::InterfaceRef<'_, ID3D12Resource>, u64, bool)> {
        static ONCE: OnceLock<bool> = OnceLock::new();
        let dedup = *ONCE.get_or_init(|| {
            let on = leila_core::switch::on("LEILA_CONSTANTS_ONCE");
            tracing::info!(on, "constants: per-list table constant fill dedup (LEILA_CONSTANTS_ONCE)");
            on
        });
        let key = (src as usize, len);
        if dedup
            && let Some((raw, offset)) = self.deferred().table_constants.get(key)
            && let Some(nn) = std::ptr::NonNull::new(raw as *mut std::ffi::c_void)
        {
            let borrowed = unsafe { windows::core::InterfaceRef::from_raw(nn) };
            return Some((borrowed, offset, true));
        }
        let (buffer, offset, _, to) = self.scratch_view(len as u64)?;
        self.defer_fill(to, src, len, StepFrom::FillTable);
        if dedup {
            self.deferred().table_constants.insert(key, buffer.as_raw() as usize, offset);
        }
        Some((buffer, offset, false))
    }

    pub(crate) fn card_constants(&self, shadow: &crate::shadow::Shadow, address: u64, len: u64) -> Option<u64> {
        let (buffer, at) = self.card_constants_at(shadow, address, len)?;
        Some(unsafe { buffer.GetGPUVirtualAddress() } + at)
    }

    pub(crate) fn card_constants_at(
        &self,
        shadow: &crate::shadow::Shadow,
        address: u64,
        len: u64,
    ) -> Option<(ID3D12Resource, u64)> {
        let host = host()?;
        let offset = shadow.offset_in(address)?;
        if len == 0 || shadow.left(address) < len {
            return None;
        }
        let room = len.next_multiple_of(256);
        let mut c = self.card_constants.lock().unwrap_or_else(|e| e.into_inner());
        let c = c.get_or_insert_with(CardConstants::default);
        let (buffer, at, needs_barrier) = c.alloc(host, room, card_const_pool_on())?;
        let constants = D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
            | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
            | if self.compute { D3D12_RESOURCE_STATES(0) } else { D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE };
        unsafe {
            if needs_barrier {
                self.list.ResourceBarrier(&[transition(&buffer, constants, D3D12_RESOURCE_STATE_COPY_DEST)]);
            }
            scoped_uav_barriers(&self.list, [&shadow.buffer]);
            crate::waits::noted(Some(self), crate::waits::By::Constants);
            self.list.CopyBufferRegion(&buffer, at, &shadow.buffer, offset, len);
            self.note_work();
            crate::waits::noted(Some(self), crate::waits::By::Constants);
            self.list.ResourceBarrier(&[transition(&buffer, D3D12_RESOURCE_STATE_COPY_DEST, constants)]);
            c.readable = true;
            self.card_reads.lock().unwrap_or_else(|e| e.into_inner()).push((
                std::ptr::from_ref(shadow) as usize,
                address as usize,
                (address + len) as usize,
            ));
            Some((buffer, at))
        }
    }

    fn copy_on_card(
        &self,
        source: &std::sync::Arc<crate::shadow::Shadow>,
        dest: &std::sync::Arc<crate::shadow::Shadow>,
        dst: usize,
        src: usize,
        len: usize,
        batch: &mut Batch,
    ) {
        let (Some(from), Some(to)) = (source.offset_in(src as u64), dest.offset_in(dst as u64)) else {
            return;
        };
        batch.add(source, src, len, Ask::sized(Who::Fill, len as u64));
        batch.add(dest, dst, len, Ask::sized(Who::Fill, len as u64));
        batch.flush_one(dest);
        {
            let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Declare);
            dest.writing(dst, len);
        }
        self.card_declared.lock().unwrap_or_else(|e| e.into_inner()).push((dest.clone(), dst, len));
        CARD_COPIES.with(|c| {
            c.borrow_mut().push(CardCopy {
                src: source.clone(),
                from,
                dst: dest.clone(),
                to,
                len: len as u64,
            })
        });
    }

    fn fill_chunk(&self, dst: usize, len: usize) -> Option<(ID3D12Resource, u64)> {
        let s = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        s.chunks
            .iter()
            .find(|(c, size)| c.card && c.data <= dst && dst + len <= c.data + *size as usize)
            .map(|(c, _)| (c.buffer.clone(), (dst - c.data) as u64))
    }

    pub(crate) fn defer_fill(&self, dst: *mut u8, src: *const u8, len: usize, from: StepFrom) {
        let src = crate::pieces::readable(src as u64, len as u64, crate::pieces::Reader::Fill) as *const u8;
        let mut deferred = self.deferred();
        if deferred.at_close.hold(dst as usize, src as usize, len, from) {
            return;
        }
        deferred.copies.push(Step::Fill(dst as usize, src as usize, len, from));
    }

    pub(crate) fn fill_now(&self, dst: *mut u8, src: *const u8, len: usize) {
        fill_at_recording(dst, src, len);
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn heap_constants(&self, address: u64, size: u32, pipeline: usize) {
        self.deferred().heap_constants.note(address, size, pipeline);
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn fed_read(&self, address: u64, len: u64, ask: crate::askwhy::Ask) {
        self.deferred().fed_reads.note(address, len, ask);
    }

    pub(crate) fn defer_refresh(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
        ask: Ask,
    ) {
        let mut deferred = self.deferred();
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len);
        if deferred.refreshed.insert(key) {
            deferred
                .copies
                .push(Step::Refresh(shadow.clone(), address, len, ask));
        }
    }

    pub(crate) fn defer_exact(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
        ask: Ask,
    ) {
        let mut deferred = self.deferred();
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len | 1 << 63);
        if deferred.refreshed.insert(key) {
            deferred.copies.push(Step::Exact(shadow.clone(), address, len, ask));
        }
    }

    pub(crate) fn defer_gpu_write(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
    ) {
        self.deferred()
            .copies
            .push(Step::GpuWrite(shadow.clone(), address, len));
    }

    pub(crate) fn defer_read_back(&self, buffer: ID3D12Resource, dst: *mut u8, [row, rows, pitch]: [usize; 3]) {
        self.deferred().backs.push((buffer, dst as usize, [row, rows, pitch]));
    }

    pub(crate) fn wrote(&self) -> Vec<(usize, std::sync::Arc<crate::resource::HostTexture>)> {
        self.deferred().wrote.iter().map(|(&k, c)| (k, c.clone())).collect()
    }

    pub(crate) fn record_behind(&self, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> Option<ID3D12CommandList> {
        let list = self.behind.get_or_init(|| host().and_then(|h| h.prelude_list(false))).as_ref()?;
        let recorded = unsafe {
            self.open_side(LEASE_BEHIND, list).and_then(|()| {
                crate::cardzones::layer(list, false, "layer: copies back behind the lists");
                record(list);
                crate::cardzones::layer_close(list);
                list.Close()
            })
        };
        if let Err(e) = recorded {
            fail(format_args!("a host list of texture copies back did not record ({e})"));
        }
        self.closed_side(LEASE_BEHIND);
        list.cast().ok()
    }

    pub(crate) fn defer_texture_backs(&self, backs: Vec<crate::copyback::Back>) {
        self.deferred().texture_backs.extend(backs);
    }

    pub(crate) fn note_readback(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize) {
        let end = address.saturating_add(len);
        if address == end {
            return;
        }
        let mut d = self.deferred();
        match d.readbacks.iter_mut().find(|writes| std::sync::Arc::ptr_eq(&writes.shadow, shadow)) {
            Some(writes) => writes.insert(address, end),
            None => {
                d.readbacks.push(crate::copyback::readbacks::Writes {
                    shadow: shadow.clone(),
                    ranges: vec![(address, end)],
                });
            }
        }
    }

    pub(crate) fn readback_writes(&self) -> Vec<crate::copyback::readbacks::Writes> {
        self.deferred().readbacks.clone()
    }

    pub(crate) fn defer_readback_backs(&self, backs: Vec<crate::copyback::readbacks::Back>) {
        self.deferred().readback_backs.extend(backs);
    }

    #[cfg(test)]
    pub(crate) fn land_readbacks_for_test(&self) {
        read_backs(self);
    }

    pub(crate) fn defer_write(&self, dst: *mut u8, what: crate::queue::Written, bytes: usize) {
        self.deferred().writes.push((dst as usize, what, bytes));
    }

    pub(crate) fn end_at_write(&self) {
        self.deferred().ends_at_write = true;
    }

    pub(crate) fn ends_at_write(&self) -> bool {
        self.deferred().ends_at_write
    }

    pub(crate) fn upload(&self, host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        let (buffer, data) = host.upload_buffer(Pool::Upload, size)?;
        name(&buffer, || format!("list upload {size:#x}"));
        self.deferred().hold_upload(buffer.clone(), size);
        Some((buffer, data))
    }

    pub(crate) fn scratch(&self, len: u64) -> Option<(u64, *mut u8)> {
        self.scratch_at::<256>(len, false).map(|(_, gpu, data)| (gpu, data))
    }

    #[allow(clippy::type_complexity)]
    pub(crate) fn scratch_view(&self, len: u64) -> Option<(windows::core::InterfaceRef<'_, ID3D12Resource>, u64, u64, *mut u8)> {
        let (place, gpu, data) = self.scratch_at::<256>(len, true)?;
        let (buffer, offset) = place?;
        Some((buffer, offset, gpu, data))
    }

    pub(crate) fn scratch_words(&self, words: usize) -> Option<(windows::core::InterfaceRef<'_, ID3D12Resource>, u64, *mut u32)> {
        if words == 0 {
            return None;
        }
        let (place, _, data) = self.scratch_at::<4>((words as u64).checked_mul(4)?, true)?;
        let (buffer, offset) = place?;
        Some((buffer, offset, data.cast()))
    }

    #[allow(clippy::type_complexity)]
    fn scratch_at<const ALIGN: u64>(&self, len: u64, place: bool) -> Option<(Option<(windows::core::InterfaceRef<'_, ID3D12Resource>, u64)>, u64, *mut u8)> {
        let lent = |buffer: &ID3D12Resource| unsafe {
            windows::core::InterfaceRef::from_raw(std::ptr::NonNull::new_unchecked(buffer.as_raw()))
        };
        let host = host()?;
        let mut s = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        let len = len.max(1).checked_next_multiple_of(ALIGN)?;
        if len > SCRATCH_CHUNK {
            let (buffer, data) = if host.card_maps_small() {
                host.upload_buffer(Pool::Bind, len)?
            } else {
                scratch_buffer(host, len).map(|(buffer, data, ..)| (buffer, data))?
            };
            name(&buffer, || format!("list scratch {len:#x}"));
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            let place = place.then(|| (lent(&buffer), 0));
            self.deferred().hold_upload(buffer, len);
            return Some((place, gpu, data));
        }
        let mut span = scratch_span::<ALIGN>(s.used, len);
        while s.current < s.chunks.len() && span.end > s.chunks[s.current].1 {
            (s.current, s.used) = (s.current + 1, 0);
            span = 0..len;
        }
        if s.current == s.chunks.len() {
            let size = scratch_chunk_size(scratch_mid_tier(), s.chunks.last().map(|(_, size)| *size), len);
            let chunk = take_chunk(host, size)?;
            s.chunks.push((chunk, size));
            s.used = 0;
            span = 0..len;
        }
        let (data, gpu) = (s.chunks[s.current].0.data, s.chunks[s.current].0.gpu);
        let at = span.start;
        s.used = span.end;
        let on_card = s.chunks[s.current].0.card || s.chunks[s.current].0.small;
        crate::traffic::add_scratch(on_card, len);
        let place = place.then(|| (lent(&s.chunks[s.current].0.buffer), at));
        Some((place, gpu + at, (data + at as usize) as *mut u8))
    }

    pub(crate) fn scratch_kept(&self) -> u64 {
        let scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        scratch.chunks.iter().map(|c| c.1).sum()
    }

    pub(crate) fn budget(&self) -> Option<u64> {
        let (buffer, data) = self
            .budget
            .get_or_init(|| {
                let (b, d) = host()?.shared_buffer(Pool::Bind, 256)?;
                Some((b, d as usize))
            })
            .as_ref()?;
        let card = self.card_budget.get_or_init(|| self.make_card_budget()).as_ref();
        let mut deferred = self.deferred();
        if !deferred.budget_zeroed {
            deferred.budget_zeroed = true;
            let at = *data;
            deferred.copies.push(Step::Host(Box::new(move || unsafe {
                let words = at as *mut u32;
                let (largest, all) = (words.add(1).read_volatile(), words.add(2).read_volatile());
                MESH_GROUPS[0].fetch_max(u64::from(largest), Ordering::Relaxed);
                MESH_GROUPS[1].fetch_add(u64::from(all), Ordering::Relaxed);
                let spent = u64::from(words.read_volatile());
                BUDGET_SPENT[0].fetch_max(spent, Ordering::Relaxed);
                if spent >= u64::from(crate::indirect::budget()) {
                    BUDGET_SPENT[1].fetch_add(1, Ordering::Relaxed);
                }
                for (k, note) in CLAMP_NOTES.iter().enumerate() {
                    note.fetch_add(u64::from(words.add(5 + k).read_volatile()), Ordering::Relaxed);
                }
                #[cfg(feature = "diagnostics")]
                {
                    let asked = &crate::indirect::EXEMPT_ASKED;
                    asked[0].fetch_add(u64::from(words.add(7).read_volatile()), Ordering::Relaxed);
                    asked[1].fetch_max(u64::from(words.add(8).read_volatile()), Ordering::Relaxed);
                    asked[2].fetch_max(u64::from(words.add(9).read_volatile()), Ordering::Relaxed);
                }
                for k in 0..10 {
                    words.add(k).write_volatile(0);
                }
            })));
            drop(deferred);
            if let Some(card) = card {
                self.zero_card_budget(card);
            }
        }
        Some(unsafe { card.unwrap_or(buffer).GetGPUVirtualAddress() })
    }

    fn make_card_budget(&self) -> Option<ID3D12Resource> {
        let buffer = host()?.uav_buffer(Pool::Bind, 256)?;
        name(&buffer, || "indirect budget".to_owned());
        Some(buffer)
    }

    fn zero_card_budget(&self, card: &ID3D12Resource) {
        let at = unsafe { card.GetGPUVirtualAddress() };
        let zeros = [0u64, 4, 8, 12, 16, 20, 24, 28, 32, 36].map(|offset| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
            Dest: at + offset,
            Value: 0,
        });
        unsafe {
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            self.list7.WriteBufferImmediate(zeros.len() as u32, zeros.as_ptr(), None);
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
    }

    fn card_budget_out(&self) {
        if !self.deferred().budget_zeroed {
            return;
        }
        let (Some(Some(card)), Some(Some((mapped, _)))) =
            (self.card_budget.get(), self.budget.get())
        else {
            return;
        };
        unsafe {
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            self.list.CopyBufferRegion(mapped, 0, card, 0, 40);
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
    }

    pub(crate) fn indirect_scratch(&self, size: u64) -> Option<ID3D12Resource> {
        let needed = size.max(64 << 10);
        let mut slot = self.indirect_args.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((buffer, cap)) = &*slot
            && *cap >= needed
        {
            return Some(buffer.clone());
        }
        let prev = slot.as_ref().map_or(0, |(_, cap)| *cap);
        let alloc = prev
            .saturating_mul(2)
            .max(needed)
            .next_multiple_of(64 << 10);
        let host = host()?;
        let buffer = crate::heaps::buffer(
            &host.device,
            crate::heaps::Kind::Card,
            Pool::Bind,
            alloc,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        )
        .or_else(|| host.uav_buffer(Pool::Bind, alloc))?;
        name(&buffer, || format!("indirect arguments {alloc:#x}"));
        let old = slot.replace((buffer.clone(), alloc));
        drop(slot);
        if let Some((old_buf, _)) = old {
            self.keep(&old_buf);
        }
        Some(buffer)
    }

    pub(crate) fn indirect_slot(&self, size: u64) -> Option<(ID3D12Resource, u64)> {
        let at = self.deferred().indirect_used;
        let buffer = self.indirect_scratch(at.checked_add(size)?)?;
        self.deferred().indirect_used = at + size;
        Some((buffer, at))
    }

    pub(crate) fn note_open_use(&self, object: &std::sync::Arc<crate::bufobj::Object>) -> bool {
        let mut d = self.deferred();
        if d.open_uses.iter().any(|o| std::sync::Arc::ptr_eq(o, object)) {
            return false;
        }
        d.open_uses.push(object.clone());
        drop(d);
        #[cfg(feature = "diagnostics")]
        crate::bufobj::used_open(object);
        true
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn noted_open_use(&self, object: &std::sync::Arc<crate::bufobj::Object>) -> bool {
        self.deferred().open_uses.iter().any(|o| std::sync::Arc::ptr_eq(o, object))
    }

    pub(crate) fn take_open_uses(&self) -> Vec<std::sync::Arc<crate::bufobj::Object>> {
        std::mem::take(&mut self.deferred().open_uses)
    }

    pub(crate) fn refresh_key(&self) -> (u64, u64) {
        (self.id(), self.refresh_epoch.load(Ordering::Relaxed))
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn refresh_asked(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize) -> bool {
        self.deferred().refreshed.contains(&(std::sync::Arc::as_ptr(shadow) as usize, address, len))
    }

    pub(crate) fn hold_copy(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> bool {
        let copy = std::sync::Arc::as_ptr(shadow) as usize;
        let lately = &self.held_lately[(copy >> 6) % HELD_LATELY];
        let first = if lately.load(Ordering::Relaxed) == copy {
            false
        } else {
            let mut deferred = self.deferred();
            let first = match deferred.copies_held.entry(copy) {
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(shadow.clone());
                    true
                }
                std::collections::hash_map::Entry::Occupied(_) => false,
            };
            lately.store(copy, Ordering::Relaxed);
            first
        };
        #[cfg(feature = "diagnostics")]
        {
            use crate::descriptor::host::drawstat;
            drawstat::add(if first { drawstat::COPIES_HELD } else { drawstat::COPIES_HELD_AGAIN }, 1);
        }
        first
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn holds_copy(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> bool {
        self.deferred().copies_held.contains_key(&(std::sync::Arc::as_ptr(shadow) as usize))
    }

    pub(crate) fn keep(&self, object: &impl Interface) {
        let mut deferred = self.deferred();
        if deferred.kept_ids.insert(object.as_raw() as usize)
            && let Ok(object) = object.cast::<windows::core::IUnknown>()
        {
            deferred.kept.push(object);
        }
    }

    pub(crate) fn keep_batch(&self, kept: &mut Vec<crate::draw::KeptUnk>) {
        if kept.is_empty() {
            return;
        }
        let mut deferred = self.deferred();
        deferred.kept.reserve(kept.len());
        for crate::draw::KeptUnk(id, obj) in kept.drain(..) {
            if deferred.kept_ids.insert(id) {
                deferred.kept.push(obj);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn kept_for_test(&self, object: &impl Interface) -> bool {
        self.deferred().kept_ids.contains(&(object.as_raw() as usize))
    }

    #[cfg(test)]
    pub(crate) fn held_count_for_test(&self) -> usize {
        self.deferred().held.len()
    }

    pub(crate) fn first(&self, id: usize) -> bool {
        self.deferred().kept_ids.insert(id)
    }

    pub(crate) fn hold(&self, thing: Box<dyn std::any::Any + Send>) {
        self.deferred().held.push(thing);
    }

    pub(crate) fn queries(&self) -> &crate::query::OnList {
        &self.queries
    }

    pub(crate) fn id(&self) -> u64 {
        self.id.load(Ordering::Relaxed)
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn barrier_marks(&self) -> std::sync::MutexGuard<'_, crate::barriers::Marks> {
        self.barrier_marks.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn first_use(&self, key: usize) -> bool {
        self.deferred().textures.insert(key)
    }

    pub(crate) fn defer(&self, work: impl Fn() + Send + 'static) {
        let mut deferred = self.deferred();
        deferred.copies.push(Step::Run(Box::new(work)));
        deferred.refreshed.clear();
        deferred.table_constants.clear();
        self.refresh_epoch.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn defer_host(&self, work: impl Fn() + Send + 'static) {
        self.deferred().copies.push(Step::Host(Box::new(work)));
    }

    pub(crate) fn defer_host_read(&self, src: *const u8, len: usize, work: impl Fn() + Send + 'static) {
        self.deferred()
            .copies
            .push(Step::HostRead(src as usize, len, Box::new(work)));
    }

    fn run_deferred(&self, batch: &mut Batch) -> bool {
        #[cfg(feature = "diagnostics")]
        use crate::copystat::{C, add};
        let _zone = leila_tracy::zone!("steps of a list");
        #[cfg(feature = "diagnostics")]
        crate::texlevels::submitted(std::ptr::from_ref(self) as usize, started());
        let had_deferred = {
            let mut deferred = self.deferred();
            let had_work = !(deferred.copies.is_empty()
                && deferred.uploads.is_empty()
                && deferred.kept.is_empty()
                && deferred.copies_held.is_empty()
                && deferred.held.is_empty()
                && deferred.textures.is_empty()
                && deferred.writes.is_empty()
                && deferred.backs.is_empty()
                && deferred.at_close.is_empty());
            deferred.at_close.run(false);
            #[cfg(feature = "diagnostics")]
            deferred.at_close.check();
            #[cfg(feature = "diagnostics")]
            deferred.heap_constants.take();
            #[cfg(feature = "diagnostics")]
            deferred.fed_reads.check();
            had_work
        };
        #[cfg(feature = "diagnostics")]
        crate::passrec::submitted(self);
        self.card_declared.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.card_closed.lock().unwrap_or_else(|e| e.into_inner()).clear();
        if !had_deferred {
            return false;
        }
        for step in &self.deferred().copies {
            let _zone = if leila_tracy::fine() {
                use leila_tracy::location as at;
                leila_tracy::Zone::at(match step {
                    Step::Copy(..) => at!("step: title buffer copy"),
                    Step::Fill(..) => at!("step: fill of upload memory"),
                    Step::Refresh(..) => at!("step: refresh"),
                    Step::Exact(..) => at!("step: exact refresh"),
                    Step::Run(_) => at!("step: work that may write title memory"),
                    Step::Host(_) | Step::HostRead(..) => at!("step: host work"),
                    Step::GpuWrite(..) => at!("step: shader writes declared"),
                })
            } else {
                leila_tracy::Zone::off()
            };
            let started = matches!(step, Step::Copy(..) | Step::Fill(..) | Step::Run(_) | Step::Host(_) | Step::HostRead(..))
                .then(std::time::Instant::now);
            let since = || started.map_or(0, |s| s.elapsed().as_micros() as u64);
            let copied = match step {
                &Step::Copy(dst, src, len, made) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Copies, 1);
                        add(C::CopyBytes, len as u64);
                    }
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = made;
                    if let Some((source, dest, extra)) = PLANNED.with(|p| match p.borrow().get(&(step as *const Step as usize)) {
                        Some(Planned::Copy(a, b, _, _, extra)) => Some((a.clone(), b.clone(), extra.clone())),
                        _ => None,
                    }) {
                        self.copy_on_card(&source, &dest, dst, src, len, batch);
                        CARD_ORDER[0].fetch_add(1, Ordering::Relaxed);
                        CARD_ORDER[1].fetch_add(len as u64, Ordering::Relaxed);
                        for (other, a, b) in &extra {
                            self.copy_on_card(&source, other, *a, src + (a - dst), b - a, batch);
                            CARD_ORDER[8].fetch_add(1, Ordering::Relaxed);
                        }
                        #[cfg(feature = "diagnostics")]
                        crate::safecopy::count_step(made, crate::safecopy::how::CARD, len);
                        continue;
                    }
                    batch.title_written();
                    let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Steps);
                    let read = crate::safecopy::step();
                    copy_mapped(dst as *mut u8, src as *const u8, len, true);
                    #[cfg(feature = "diagnostics")]
                    crate::safecopy::count_step(made, read.how(), len);
                    drop(read);
                    crate::watch::wrote(dst, len);
                    len
                }
                &Step::Fill(dst, src, len, made) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Copies, 1);
                        add(C::CopyBytes, len as u64);
                    }
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = made;
                    if let Some((shadow, chunk, at, from)) = PLANNED.with(|p| match p.borrow().get(&(step as *const Step as usize)) {
                        Some(Planned::Fill(shadow, chunk, at, from, ..)) => Some((shadow.clone(), chunk.clone(), *at, *from)),
                        _ => None,
                    }) {
                        batch.add(&shadow, src, len, Ask::sized(Who::Fill, len as u64));
                        self.card_fills.lock().unwrap_or_else(|e| e.into_inner()).push((chunk, at, shadow, from, len as u64));
                        FILL_LATE[0].fetch_add(1, Ordering::Relaxed);
                        FILL_LATE[4].fetch_add(len as u64, Ordering::Relaxed);
                        #[cfg(feature = "diagnostics")]
                        crate::safecopy::count_step(made, crate::safecopy::how::CARD, len);
                        continue;
                    }
                    let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Steps);
                    let read = crate::safecopy::step();
                    crate::uploadcopy::copy_mapped_upload(dst as *mut u8, src as *const u8, len);
                    #[cfg(feature = "diagnostics")]
                    crate::safecopy::count_step(made, read.how(), len);
                    drop(read);
                    len
                }
                Step::Refresh(shadow, address, len, ask) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Refreshes, 1);
                        add(C::RefreshBytes, *len as u64);
                    }
                    PLANNED.with(|p| {
                        if let Some(Planned::Refresh(pieces)) = p.borrow().get(&(step as *const Step as usize)) {
                            for (source, a, b) in pieces {
                                if let (Some(from), Some(to)) = (source.offset_in(*a as u64), shadow.offset_in(*a as u64)) {
                                    {
                                        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Declare);
                                        shadow.closing(*a, b - a);
                                    }
                                    self.card_closed.lock().unwrap_or_else(|e| e.into_inner()).push((
                                        shadow.clone(),
                                        *a,
                                        b - a,
                                        source.clone(),
                                    ));
                                    CARD_COPIES.with(|c| {
                                        c.borrow_mut().push(CardCopy {
                                            src: source.clone(),
                                            from,
                                            dst: shadow.clone(),
                                            to,
                                            len: (b - a) as u64,
                                        })
                                    });
                                    CARD_ORDER[4].fetch_add((b - a) as u64, Ordering::Relaxed);
                                }
                            }
                            CARD_ORDER[3].fetch_add(1, Ordering::Relaxed);
                            if !shadow.carded() {
                                CARD_ORDER[9].fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    });
                    batch.add(shadow, *address, *len, *ask);
                    continue;
                }
                Step::Exact(shadow, address, len, ask) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Refreshes, 1);
                        add(C::RefreshBytes, *len as u64);
                    }
                    batch.add_exact(shadow, *address, *len, *ask);
                    continue;
                }
                Step::Run(work) | Step::Host(work) | Step::HostRead(_, _, work) => {
                    if matches!(step, Step::Run(_)) {
                        batch.title_written();
                    }
                    let phase = crate::vmcalls::enter(crate::vmcalls::Phase::Steps);
                    work();
                    drop(phase);
                    if matches!(step, Step::Run(_)) {
                        crate::watch::ask_once_end();
                    }
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Runs, 1);
                        add(C::RunUs, since());
                    }
                    continue;
                }
                Step::GpuWrite(shadow, address, len) => {
                    if batch.has(shadow) {
                        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::RefreshOne);
                        batch.flush_one(shadow);
                    }
                    #[cfg(feature = "diagnostics")]
                    let snapshot = std::time::Instant::now();
                    let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Declare);
                    shadow.writing(*address, *len);
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::GpuWrites, 1);
                        add(C::SnapshotUs, snapshot.elapsed().as_micros() as u64);
                    }
                    continue;
                }
            };
            PREPARING[0].fetch_add(since(), Ordering::Relaxed);
            PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
        }
        had_deferred
    }
}

const WIDE_FROM: usize = 4;

static WIDE_REFRESH: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

#[derive(Default)]
struct Batch {
    refreshes: Vec<Gathered>,
    index: FastMap<usize, usize>,
}

struct Gathered {
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    from: usize,
    to: usize,
    exact: Vec<(usize, usize)>,
    #[cfg(feature = "diagnostics")]
    members: Vec<(usize, usize, Ask)>,
    #[cfg(feature = "diagnostics")]
    exact_members: Vec<(usize, usize, Ask)>,
}

impl Batch {
    fn entry(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> &mut Gathered {
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        let at = match self.index.get(&key) {
            Some(&at) => at,
            None => {
                self.index.insert(key, self.refreshes.len());
                self.refreshes.push(Gathered {
                    shadow: shadow.clone(),
                    from: usize::MAX,
                    to: 0,
                    exact: Vec::new(),
                    #[cfg(feature = "diagnostics")]
                    members: Vec::new(),
                    #[cfg(feature = "diagnostics")]
                    exact_members: Vec::new(),
                });
                self.refreshes.len() - 1
            }
        };
        &mut self.refreshes[at]
    }

    fn add(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize, ask: Ask) {
        let end = address + len;
        let r = self.entry(shadow);
        (r.from, r.to) = (r.from.min(address), r.to.max(end));
        #[cfg(feature = "diagnostics")]
        if crate::askwhy::on() {
            r.members.push((address, len, ask));
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = ask;
    }

    fn add_exact(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize, ask: Ask) {
        let r = self.entry(shadow);
        r.exact.push((address, address + len));
        #[cfg(feature = "diagnostics")]
        if crate::askwhy::on() {
            r.exact_members.push((address, len, ask));
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = ask;
    }

    fn has(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>) -> bool {
        self.index.contains_key(&(std::sync::Arc::as_ptr(shadow) as usize))
    }

    fn flush_one(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>) {
        let Some(at) = self.index.remove(&(std::sync::Arc::as_ptr(shadow) as usize)) else {
            return;
        };
        let gathered = self.refreshes.swap_remove(at);
        if let Some(moved) = self.refreshes.get(at) {
            self.index.insert(std::sync::Arc::as_ptr(&moved.shadow) as usize, at);
        }
        Self::update(gathered);
    }

    fn update(gathered: Gathered) {
        let Gathered { shadow, from, to, .. } = &gathered;
        if from <= to {
            #[cfg(feature = "diagnostics")]
            let why = !gathered.members.is_empty();
            #[cfg(feature = "diagnostics")]
            if why {
                crate::askwhy::begin();
            }
            let started = std::time::Instant::now();
            let copied = shadow.update(*from, to - from);
            let us = started.elapsed().as_micros() as u64;
            #[cfg(feature = "diagnostics")]
            if why {
                crate::askwhy::end(shadow, *from, *to, &gathered.members, crate::askwhy::Unit::Update);
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::range(*from, to - from, us, 0);
            PREPARING[0].fetch_add(us, Ordering::Relaxed);
            PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
        }
        if !gathered.exact.is_empty() {
            let started = std::time::Instant::now();
            let (ranges, copied, busy) = shadow.take_exact(&gathered.exact);
            let us = started.elapsed().as_micros() as u64;
            #[cfg(feature = "diagnostics")]
            crate::rootsize::taken_exact(ranges, copied as u64, busy as u64, us);
            #[cfg(not(feature = "diagnostics"))]
            let _ = (ranges, busy);
            #[cfg(feature = "diagnostics")]
            if !gathered.exact_members.is_empty() {
                let low = gathered.exact.iter().map(|r| r.0).min().unwrap_or(0);
                let high = gathered.exact.iter().map(|r| r.1).max().unwrap_or(0);
                crate::askwhy::end(shadow, low, high, &gathered.exact_members, crate::askwhy::Unit::Exact);
            }
            PREPARING[0].fetch_add(us, Ordering::Relaxed);
            PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
        }
    }

    fn title_written(&mut self) {
        self.flush();
    }

    fn flush(&mut self) {
        let _zone = leila_tracy::zone!("flush: refreshes");
        self.index.clear();
        let _phase = crate::vmcalls::enter(if self.refreshes.len() >= WIDE_FROM {
            crate::vmcalls::Phase::RefreshWide
        } else {
            crate::vmcalls::Phase::RefreshSmall
        });
        let ahead = self.refreshes.len() > 1 && !crate::watch::kept();
        if ahead {
            let started = std::time::Instant::now();
            let ranges: Vec<(usize, usize)> = self
                .refreshes
                .iter()
                .filter(|r| r.from <= r.to && !r.shadow.unwatched())
                .map(|r| (r.from, r.to))
                .collect();
            crate::watch::ask_ahead(&ranges);
            PREPARING[0].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        if self.refreshes.len() >= WIDE_FROM {
            let started = std::time::Instant::now();
            let before = PREPARING[0].load(Ordering::Relaxed);
            let me = std::thread::current().id();
            let times = std::sync::Arc::new([const { std::sync::atomic::AtomicU64::new(0) }; 3]);
            let n = self.refreshes.len() as u64;
            let bytes = self
                .refreshes
                .iter()
                .map(|r| {
                    (if r.from <= r.to { r.to - r.from } else { 0 })
                        + r.exact.iter().map(|e| e.1.saturating_sub(e.0)).sum::<usize>()
                })
                .sum();
            let work = crate::shadow::Work::refreshes(self.refreshes.len(), bytes);
            let jobs: Vec<Box<dyn FnOnce() + Send>> = self
                .refreshes
                .drain(..)
                .map(|gathered| {
                    let times = times.clone();
                    Box::new(move || {
                        let at = std::time::Instant::now();
                        Self::update(gathered);
                        let us = at.elapsed().as_micros() as u64;
                        times[0].fetch_add(us, Ordering::Relaxed);
                        times[1].fetch_max(us, Ordering::Relaxed);
                        if std::thread::current().id() == me {
                            times[2].fetch_add(us, Ordering::Relaxed);
                        }
                    }) as Box<dyn FnOnce() + Send>
                })
                .collect();
            crate::shadow::wide_run(work, jobs);
            let wall = started.elapsed().as_micros() as u64;
            for (i, v) in [1, wall, n, times[0].load(Ordering::Relaxed), times[1].load(Ordering::Relaxed), times[2].load(Ordering::Relaxed)]
                .into_iter()
                .enumerate()
            {
                WIDE_REFRESH[i].fetch_add(v, Ordering::Relaxed);
            }
            let summed = PREPARING[0].load(Ordering::Relaxed).saturating_sub(before);
            PREPARING[0].fetch_sub(summed.saturating_sub(started.elapsed().as_micros() as u64), Ordering::Relaxed);
        } else {
            for gathered in self.refreshes.drain(..) {
                Self::update(gathered);
            }
        }
        if ahead {
            crate::watch::ask_ahead_done();
        }
    }
}

pub(crate) fn fill_at_recording(dst: *mut u8, src: *const u8, len: usize) {
    let src = crate::pieces::readable(src as u64, len as u64, crate::pieces::Reader::Fill) as *const u8;
    let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::Steps);
    let read = crate::safecopy::step();
    copy_mapped(dst, src, len, false);
    #[cfg(feature = "diagnostics")]
    crate::safecopy::count_step(StepFrom::FillFootprint, read.how(), len);
    drop(read);
}

#[track_caller]
pub(crate) fn copy_mapped(dst: *mut u8, src: *const u8, len: usize, title_dst: bool) {
    copy_mapped_inner(dst, src, len, title_dst, false);
}

#[track_caller]
pub(crate) fn copy_mapped_unowned(dst: *mut u8, src: *const u8, len: usize) {
    copy_mapped_inner(dst, src, len, false, true);
}

#[track_caller]
fn copy_mapped_inner(
    dst: *mut u8,
    src: *const u8,
    len: usize,
    title_dst: bool,
    source_is_unowned: bool,
) {
    let _zone = leila_tracy::zone_fine!("copy of title memory");
    if title_dst && (crate::pieces::holds(dst as u64, len as u64) || crate::pieces::holds(src as u64, len as u64)) {
        crate::pieces::refused(crate::pieces::Refused::TitleCopy, dst as u64, len as u64);
        return;
    }
    #[cfg(feature = "diagnostics")]
    if title_dst {
        crate::pieces::ours(dst as usize, len, crate::pieces::Ours::TitleCopy);
    }
    if !source_is_unowned && crate::regions::touches_taken(src as usize, len) {
        crate::regions::stale_read(src as usize, len, std::panic::Location::caller());
    }
    if len == 0 {
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::regions::read_any(src as usize, len);
    #[cfg(feature = "diagnostics")]
    if title_dst {
        crate::regions::into(dst as usize, len);
    }
    let _written = title_dst.then(|| {
        crate::bufobj::layer_writes(dst as usize, len);
        crate::watch::writing(dst as usize, len)
    });
    #[cfg(feature = "diagnostics")]
    let moved = std::time::Instant::now();
    let whole = read_to(src, dst, len, !title_dst);
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::MoveUs, moved.elapsed().as_micros() as u64);
    if whole {
        return;
    }
    if title_dst && !crate::texture::committed(dst, len) {
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::Fallbacks, 1);
    #[cfg(feature = "diagnostics")]
    let sparse = std::time::Instant::now();
    if !title_dst && len >= 64 << 10 {
        read_sparse(src, dst, len);
    } else {
        read_pieces(src, dst, len, !title_dst);
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::SparseUs, sparse.elapsed().as_micros() as u64);
}

fn read_sparse(src: *const u8, dst: *mut u8, len: usize) {
    let _zone = leila_tracy::zone!("read around unmapped pages");
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, VirtualQuery,
    };
    let mut offset = 0;
    while offset < len {
        let at = src.wrapping_add(offset);
        let to = dst.wrapping_add(offset);
        let remaining = len - offset;
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let size = unsafe { VirtualQuery(at.cast(), &mut info, size_of_val(&info)) };
        let n = (info.BaseAddress as usize).saturating_add(info.RegionSize)
            .saturating_sub(at as usize).min(remaining);
        if size != size_of_val(&info) || n == 0 {
            read_pieces(at, to, remaining, true);
            break;
        }
        #[cfg(feature = "diagnostics")]
        if info.State == MEM_COMMIT && info.Protect & windows_sys::Win32::System::Memory::PAGE_GUARD != 0 {
            static SAID: Mutex<Vec<usize>> = Mutex::new(Vec::new());
            let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
            if said.len() < 64 && !said.contains(&(info.AllocationBase as usize)) {
                said.push(info.AllocationBase as usize);
                tracing::debug!(
                    copy = format_args!("{:#x}+{:#x}", src as usize, len),
                    region = format_args!("{:#x}+{:#x}", info.BaseAddress as usize, info.RegionSize),
                    allocation = format_args!("{:#x}", info.AllocationBase as usize),
                    "title memory copies: a copy spans a guard page, read as zeros (said once per region, the first 64)"
                );
            }
        }
        let guard = info.Protect & windows_sys::Win32::System::Memory::PAGE_GUARD != 0;
        if info.State != MEM_COMMIT || info.Protect == PAGE_NOACCESS || guard {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
            unsafe { to.write_bytes(0, n) };
        } else if !read(at, to, n) {
            read_pieces(at, to, n, true);
        }
        offset += n;
    }
}

fn read_pieces(src: *const u8, dst: *mut u8, len: usize, in_place: bool) {
    for_pieces(src as usize, len, 64 << 10, |at, n| {
        let to = dst.wrapping_add(at - src as usize);
        if !read_to(at as *const u8, to, n, in_place) {
            for_pieces(at, n, 4 << 10, |at, n| {
                let to = dst.wrapping_add(at - src as usize);
                if !read_to(at as *const u8, to, n, in_place) {
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
                    unsafe { to.write_bytes(0, n) };
                }
            });
        }
    });
}

fn flights_of(line: &Line) -> Vec<&Flight> {
    line.line
        .iter()
        .filter_map(|l| match l {
            Late::Run(flight) => Some(flight),
            _ => None,
        })
        .collect()
}

fn say_flights(flights: &[&Flight], what: &str, noted: usize, error: bool) {
    macro_rules! say {
        ($($t:tt)*) => {
            if error { tracing::error!($($t)*) } else { tracing::warn!($($t)*) }
        };
    }
    let numbers: Vec<u64> = flights.iter().map(|f| f.number).collect();
    say!("{what}: {} flights, oldest first (the order they land in): submissions {numbers:?}", flights.len());
    for (i, f) in flights.iter().enumerate() {
        #[cfg(not(feature = "diagnostics"))]
        let _ = (i, noted);
        for (k, &n) in f.order.iter().enumerate() {
            let Some(list) = f.lists.get(n).map(crate::list::Detached::host) else { continue };
            let pipelines = list.pipeline_names();
            #[cfg(feature = "diagnostics")]
            let notes = list.notes.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "diagnostics")]
            let count = format!("{} commands noted, ", notes.len());
            #[cfg(not(feature = "diagnostics"))]
            let count = "";
            say!(
                "{what}, submission {} ({} queue, fence {}), list {n} ({} of {} as they run): {count}pipelines {pipelines:?}",
                f.number,
                crate::queues::name(f.queue),
                f.fence,
                k + 1,
                f.order.len()
            );
            #[cfg(feature = "diagnostics")]
            if i < noted {
                for note in notes.iter().take(400) {
                    say!("{what}, submission {}, list {n} command: {}", f.number, note.0.chars().take(6000).collect::<String>());
                }
            }
        }
    }
}

#[cfg(feature = "diagnostics")]
fn unfinished_flights() {
    let line = line();
    let flights = flights_of(&line);
    if flights.is_empty() {
        tracing::warn!("unfinished: no flight in the line");
        return;
    }
    say_flights(&flights, "unfinished", 1, false);
}

#[cfg(feature = "diagnostics")]
fn wait_long(event: HANDLE, what: &str) {
    loop {
        if unsafe { WaitForSingleObject(event, 1000) } != windows::Win32::Foundation::WAIT_TIMEOUT {
            return;
        }
        if let Some(host) = host()
            && unsafe { host.device.GetDeviceRemovedReason() }.is_err()
        {
            fail(format_args!("host GPU device removed while {what} waited for the card"));
        }
    }
}

fn wait_card(event: HANDLE, what: &'static str) {
    let _noted = crate::stall::doing(crate::stall::Doing::CardWait, 0);
    #[cfg(feature = "diagnostics")]
    {
        let started = std::time::Instant::now();
        if unsafe { WaitForSingleObject(event, 10_000) } != windows::Win32::Foundation::WAIT_TIMEOUT {
            return;
        }
        tracing::warn!(what, "card wait: not ended after 10 s");
        unfinished_flights();
        wait_long(event, what);
        tracing::warn!(what, ms = started.elapsed().as_millis() as u64, "card wait: ended after all");
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = what;
        unsafe { WaitForSingleObject(event, INFINITE) };
    }
}

#[track_caller]
pub(crate) fn read_into(src: *const u8, dst: &mut [u8]) -> bool {
    if crate::regions::touches_taken(src as usize, dst.len()) {
        crate::regions::stale_read(src as usize, dst.len(), std::panic::Location::caller());
    }
    read_title(src, dst)
}

pub(crate) fn read_title(src: *const u8, dst: &mut [u8]) -> bool {
    #[cfg(feature = "diagnostics")]
    crate::regions::read_any(src as usize, dst.len());
    read(src, dst.as_mut_ptr(), dst.len())
}

fn read(src: *const u8, dst: *mut u8, len: usize) -> bool {
    read_to(src, dst, len, true)
}

fn read_to(src: *const u8, dst: *mut u8, len: usize, in_place: bool) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if crate::pager::gone(src as usize, len) || !in_place && crate::pager::gone(dst as usize, len) {
        return false;
    }
    if in_place && crate::safecopy::read(src, dst, len) {
        return true;
    }
    if !in_place {
        crate::safecopy::not_in_place(0, len);
        crate::safecopy::step_read(crate::safecopy::how::TITLE_DST);
    }
    crate::faultlog::kernel_read(src as usize, len);
    let mut done = 0;
    crate::vmcalls::timed(
        || unsafe { ReadProcessMemory(GetCurrentProcess(), src.cast(), dst.cast(), len, &mut done) },
        |_| crate::vmcalls::Vm::Read,
    ) != 0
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

pub(crate) fn on_wine() -> bool {
    static WINE: OnceLock<bool> = OnceLock::new();
    *WINE.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    })
}

fn inplace_writeback() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_INPLACE_WRITEBACK"))
}

fn write_in_place(dst: *mut u8, src: *const u8, len: usize) -> bool {
    crate::vmcalls::timed(
        || crate::safecopy::copy_known(src, dst, len),
        |_| crate::vmcalls::Vm::Write,
    )
}

pub(crate) fn write_mapped(dst: *mut u8, src: *const u8, len: usize) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let wine = on_wine();
    let write = |at: usize, n: usize| {
        let from = src.wrapping_add(at - dst as usize);
        let mut done = 0;
        if wine {
            return unsafe {
                ReadProcessMemory(GetCurrentProcess(), from.cast(), at as _, n, &mut done) != 0
            };
        }
        unsafe { NtWriteVirtualMemory(GetCurrentProcess(), at as _, from.cast(), n, &mut done) >= 0 }
    };
    let write = |at: usize, n: usize| {
        !crate::pager::gone(at, n) && crate::vmcalls::timed(|| write(at, n), |_| crate::vmcalls::Vm::Write)
    };
    if len == 0 {
        return true;
    }
    if inplace_writeback() && write_in_place(dst, src, len) {
        return true;
    }
    if write(dst as usize, len) {
        return true;
    }
    let mut all = true;
    for_pieces(dst as usize, len, 64 << 10, |at, n| {
        if !write(at, n) {
            for_pieces(at, n, 4 << 10, |at, n| {
                if !write(at, n) {
                    all = false;
                    crate::shadow::race(7, || format!("our write into title memory at {at:#x}+{n:#x} failed"));
                }
            });
        }
    });
    all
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

#[cfg(test)]
mod inplace_writeback_tests {
    use super::write_in_place;

    #[test]
    fn write_in_place_copies_the_bytes_and_falls_back_on_an_unmapped_page() {
        let src = [0x5Au8; 64];
        let mut dst = [0u8; 64];
        assert!(write_in_place(dst.as_mut_ptr(), src.as_ptr(), src.len()));
        assert_eq!(dst, src);

        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc, VirtualFree};
        let reserved = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!reserved.is_null(), "VirtualAlloc reserve failed");
        let copied = write_in_place(reserved.cast(), src.as_ptr(), 8);
        unsafe { VirtualFree(reserved, 0, MEM_RELEASE) };
        assert!(!copied, "a write into an uncommitted page must report a fault");
    }
}

impl Host {
    #[track_caller]
    pub(crate) fn read_back_buffer(&self, pool: Pool, size: u64) -> Option<ID3D12Resource> {
        if let Some(buffer) = crate::heaps::buffer(
            &self.device,
            crate::heaps::Kind::ReadBack,
            pool,
            size,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_FLAG_NONE,
        ) {
            note_buffer("read-back", &buffer, size);
            return Some(buffer);
        }
        crate::made::at("read-back buffer", size);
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
        let made = unsafe {
            self.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
        };
        match made {
            Ok(()) => buffer.inspect(|b| {
                crate::hostmem::committed(pool, &heap, b);
                crate::residency::set_resource(&self.device, b, crate::residency::Priority::Low);
                note_buffer("read-back", b, size);
            }),
            Err(e) => {
                tracing::warn!(error = %e, size, "host buffers: no read-back buffer");
                None
            }
        }
    }

    #[track_caller]
    pub(crate) fn upload_buffer(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        MADE[0].fetch_add(1, Ordering::Relaxed);
        MADE[1].fetch_add(size, Ordering::Relaxed);
        if let Some(buffer) = crate::heaps::buffer(
            &self.device,
            crate::heaps::Kind::Upload,
            pool,
            size,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            D3D12_RESOURCE_FLAG_NONE,
        ) {
            let mut data = std::ptr::null_mut();
            if unsafe { buffer.Map(0, None, Some(&mut data)) }.is_ok() {
                note_buffer("upload", &buffer, size);
                return Some((buffer, data.cast()));
            }
        }
        crate::made::at("upload buffer", size);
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
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        match made {
            Ok(()) => Some((
                buffer.inspect(|b| {
                    crate::hostmem::committed(pool, &heap, b);
                    crate::residency::set_resource(&self.device, b, crate::residency::Priority::Low);
                    note_buffer("upload", b, size);
                })?,
                data.cast(),
            )),
            Err(e) => {
                tracing::warn!(error = %e, size, "host buffers: no upload buffer");
                None
            }
        }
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

const BUFFERS: u32 = 2;

fn asked_buffers(text: Option<&str>) -> Option<u32> {
    let text = text.map(str::trim).filter(|t| !t.is_empty())?;
    match text.parse::<u32>() {
        Ok(n) if (2..=4).contains(&n) => Some(n),
        Ok(n) => {
            let n = n.clamp(2, 4);
            tracing::warn!("LEILA_SWAP_BUFFERS: {text:?} is outside 2 to 4; {n} back buffers are used");
            Some(n)
        }
        Err(_) => {
            tracing::warn!("LEILA_SWAP_BUFFERS: {text:?} is not a number of back buffers from 2 to 4; ignored");
            None
        }
    }
}

fn buffers() -> u32 {
    if crate::slfg::ready() {
        return crate::slfg::buffers();
    }
    static ASKED: OnceLock<Option<u32>> = OnceLock::new();
    let least = if crate::xefg::holds() { crate::xefg::BUFFERS } else { 0 };
    ASKED
        .get_or_init(|| asked_buffers(std::env::var("LEILA_SWAP_BUFFERS").ok().as_deref()))
        .unwrap_or(BUFFERS)
        .max(least)
}

#[cfg(test)]
mod swap_buffer_tests {
    use super::asked_buffers;

    #[test]
    fn swap_buffers_reads_two_to_four_and_clamps_the_rest() {
        for text in [None, Some(""), Some("  "), Some("abc"), Some("2.5"), Some("-3")] {
            assert_eq!(asked_buffers(text), None, "{text:?}");
        }
        assert_eq!(asked_buffers(Some("2")), Some(2));
        assert_eq!(asked_buffers(Some(" 3 ")), Some(3));
        assert_eq!(asked_buffers(Some("4")), Some(4));
        assert_eq!(asked_buffers(Some("1")), Some(2));
        assert_eq!(asked_buffers(Some("0")), Some(2));
        assert_eq!(asked_buffers(Some("5")), Some(4));
        assert_eq!(asked_buffers(Some("100")), Some(4));
    }
}

pub(crate) fn swap_chain_buffers() -> u32 {
    buffers()
}

static TEARING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static OVERSIZED_SWAPCHAIN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn variable_refresh() -> bool {
    static VRR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *VRR.get_or_init(|| {
        let off = std::env::var("LEILA_NO_TEARING")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"));
        if off {
            return false;
        }
        let mut tearing = windows::core::BOOL(0);
        let asked = unsafe {
            CreateDXGIFactory2::<IDXGIFactory5>(DXGI_CREATE_FACTORY_FLAGS(0)).and_then(|f| {
                f.CheckFeatureSupport(
                    DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                    std::ptr::from_mut(&mut tearing).cast(),
                    std::mem::size_of::<windows::core::BOOL>() as u32,
                )
            })
        };
        let on = asked.is_ok() && tearing.as_bool();
        tracing::info!(on, "variable refresh: presents with tearing allowed are offered (G-SYNC/FreeSync can follow each frame)");
        on
    })
}

static PRESENT_WINDOW: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

static OUTPUT_SIZE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn output_size() -> (u32, u32) {
    let size = OUTPUT_SIZE.load(Ordering::Relaxed);
    ((size >> 32) as u32, size as u32)
}

fn downscaled(output: (u32, u32), client: (u32, u32)) -> Option<(f64, f64, f64)> {
    let (ow, oh) = output;
    let (cw, ch) = client;
    if ow == 0 || oh == 0 || cw == 0 || ch == 0 || (ow <= cw && oh <= ch) {
        return None;
    }
    let kept = |c: u32, o: u32| (f64::from(c) / f64::from(o)).min(1.0);
    let (kw, kh) = (kept(cw, ow), kept(ch, oh));
    Some((kw, kh, 1.0 - kw * kh))
}

fn oversized_generation_warning(output: (u32, u32), client: (u32, u32)) -> Option<String> {
    let (kw, kh, surplus) = downscaled(output, client)?;
    Some(format!(
        "frame generation is making {}x{} frames shown in a {}x{} window, which scales them down (to {:.0}% of their width and {:.0}% of their height): {:.0}% of each generated frame's pixels are made beyond what the window shows, and generating them can lower the frame rate instead of raising it. Set the output to the window's size: LEILA_RESOLUTION={}x{} or the F1 Resolution row",
        output.0,
        output.1,
        client.0,
        client.1,
        kw * 100.0,
        kh * 100.0,
        surplus * 100.0,
        client.0,
        client.1
    ))
}

fn client_size(hwnd: isize) -> Option<(u32, u32)> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetThreadDpiAwarenessContext(context: isize) -> isize;
    }
    const PER_MONITOR: isize = -4;
    let mut rect = RECT::default();
    let read = unsafe {
        let was = SetThreadDpiAwarenessContext(PER_MONITOR);
        let read = GetClientRect(HWND(hwnd as *mut std::ffi::c_void), &mut rect).is_ok();
        if was != 0 {
            SetThreadDpiAwarenessContext(was);
        }
        read
    };
    read.then(|| {
        (
            (rect.right - rect.left).max(0) as u32,
            (rect.bottom - rect.top).max(0) as u32,
        )
    })
}

pub(crate) fn frames_generated() {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if SAID.load(Ordering::Relaxed) || !CALLS.fetch_add(1, Ordering::Relaxed).is_multiple_of(256) {
        return;
    }
    let (hwnd, size) = (
        PRESENT_WINDOW.load(Ordering::Relaxed),
        OUTPUT_SIZE.load(Ordering::Relaxed),
    );
    if hwnd == 0 || size == 0 {
        return;
    }
    let output = ((size >> 32) as u32, size as u32);
    if let Some(warning) =
        client_size(hwnd).and_then(|client| oversized_generation_warning(output, client))
        && !SAID.swap(true, Ordering::Relaxed)
    {
        tracing::warn!("{warning}");
    }
}

fn swap_chain_flags() -> DXGI_SWAP_CHAIN_FLAG {
    let base = if TEARING.load(Ordering::Relaxed) { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING } else { DXGI_SWAP_CHAIN_FLAG(0) };
    crate::present_latency::with_waitable(base, crate::present_latency::enabled())
}

pub(crate) fn present_flags() -> DXGI_PRESENT {
    if TEARING.load(Ordering::Relaxed) { DXGI_PRESENT_ALLOW_TEARING } else { DXGI_PRESENT(0) }
}

struct Presenter {
    swap_chain: IDXGISwapChain3,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    copy: HostList,
    ahead: Vec<(HostList, u64)>,
    prev_present_flown: u64,
    refused: Option<(u32, u32, DXGI_FORMAT)>,
    hwnd: HWND,
    meter: Meter,
}

fn resize_again<T: PartialEq>(now: T, asked: T, refused: Option<T>) -> bool {
    now != asked && refused.as_ref() != Some(&asked)
}

struct Plots {
    at: Option<std::time::Instant>,
    last: [u64; PLOTTED],
}

const PLOTTED: usize = 17;
const TAKEN_EACH_SECOND: [usize; 7] = [2, 4, 5, 6, 7, 8, 9];
#[cfg(feature = "diagnostics")]
const TAKEN_BY_LINES: [usize; 7] = [10, 11, 12, 13, 14, 15, 16];

impl Plots {
    fn new() -> Plots {
        Plots { at: None, last: Plots::read() }
    }

    fn read() -> [u64; PLOTTED] {
        let mut v = [0; PLOTTED];
        if !leila_tracy::ON {
            return v;
        }
        v[0] = crate::draw::drawn();
        v[1] = crate::draw::dispatched();
        v[2] = crate::draw::dropped_now();
        v[3] = STARTED.load(Ordering::Relaxed);
        v[4] = SUBMISSION_US[0].load(Ordering::Relaxed);
        v[5] = SUBMISSION_US[1].load(Ordering::Relaxed);
        for i in 0..2 {
            v[6 + i] = PREPARING[i].load(Ordering::Relaxed);
        }
        v[8] = COPY_BACK[0].load(Ordering::Relaxed);
        v[9] = COPY_BACK[1].load(Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, count};
            for (i, c) in [C::Copies, C::CopyBytes, C::Refreshes, C::RefreshBytes, C::RecordCalls, C::RecordNs, C::WatchUs]
                .into_iter()
                .enumerate()
            {
                v[10 + i] = count(c);
            }
        }
        v
    }

    fn frame(&mut self) {
        if !leila_tracy::ON {
            return;
        }
        let now = Plots::read();
        let d: [f64; PLOTTED] = std::array::from_fn(|i| now[i].saturating_sub(self.last[i]) as f64);
        self.last = now;
        let at = std::time::Instant::now();
        if let Some(before) = self.at.replace(at) {
            leila_tracy::plot!("frame ms", (at - before).as_secs_f64() * 1e3);
        }
        leila_tracy::plot!("draws", d[0]);
        leila_tracy::plot!("dispatches", d[1]);
        leila_tracy::plot!("draws dropped", d[2]);
        leila_tracy::plot!("pipelines being made", crate::pipeline::making() as f64);
        leila_tracy::plot!("submissions", d[3]);
        leila_tracy::plot!("submissions: preparing ms", d[4] / 1e3);
        leila_tracy::plot!("submissions: waiting for the card ms", d[5] / 1e3);
        leila_tracy::plot!("copies ms", d[6] / 1e3);
        leila_tracy::plot!("copies MB", d[7] / 1e6);
        leila_tracy::plot!("copying back ms", d[8] / 1e3);
        leila_tracy::plot!("copying back MB", d[9] / 1e6);
        #[cfg(feature = "diagnostics")]
        {
            leila_tracy::plot!("title copies", d[10]);
            leila_tracy::plot!("title copies MB", d[11] / 1e6);
            leila_tracy::plot!("refreshes", d[12]);
            leila_tracy::plot!("refreshes MB", d[13] / 1e6);
            leila_tracy::plot!("list calls", d[14]);
            leila_tracy::plot!("list calls ms", d[15] / 1e6);
            leila_tracy::plot!("write-watch askings ms", d[16] / 1e3);
        }
    }

    fn taken(&mut self, which: &[usize]) {
        for &i in which {
            self.last[i] = 0;
        }
    }
}

static DRAWS_PER_FRAME: AtomicU32 = AtomicU32::new(0);

pub fn draws_per_frame() -> u32 {
    DRAWS_PER_FRAME.load(Ordering::Relaxed)
}

#[derive(Default, Clone, Copy, Debug, PartialEq)]
struct Headline {
    secs: f64,
    frames: f64,
    sums: [f64; HEADLINE_FIGURES],
    busy: f64,
    busy_secs: f64,
}

const HEADLINE_FIGURES: usize = 9;

impl Headline {
    fn add(&mut self, secs: f64, frames: f64, per_frame: [f64; HEADLINE_FIGURES], busy: Option<f64>) {
        self.secs += secs;
        self.frames += frames;
        for (sum, figure) in self.sums.iter_mut().zip(per_frame) {
            *sum += figure * frames;
        }
        if let Some(busy) = busy {
            self.busy += busy * secs;
            self.busy_secs += secs;
        }
    }

    fn figures(&self) -> (f64, f64, [f64; HEADLINE_FIGURES], Option<f64>) {
        let frames = self.frames.max(1.0);
        let fps = if self.secs > 0.0 { self.frames / self.secs } else { 0.0 };
        let ms = self.secs * 1000.0 / frames;
        let busy = (self.busy_secs > 0.0).then(|| self.busy / self.busy_secs);
        (fps, ms, self.sums.map(|sum| sum / frames), busy)
    }
}

fn frame_lows_logged() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_FRAME_LOWS"))
}

fn frame_samples_logged() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_FRAME_SAMPLES"))
}

fn interval_low(times: &[u32], scale: usize) -> Option<(f64, usize, u64)> {
    let n = times.len();
    if scale == 0 || n < scale {
        return None;
    }
    let slowest = n.div_ceil(scale);
    let total: u64 = times[n - slowest..].iter().map(|&t| u64::from(t)).sum();
    if total == 0 {
        return None;
    }
    Some((1_000_000.0 * slowest as f64 / total as f64, slowest, total))
}

fn interval_low_line(times: &[u32], scale: usize, name: &str) -> Option<String> {
    let (low, slowest, total) = interval_low(times, scale)?;
    Some(format!(
        "interval {name} low: {low:.3} fps over {} frames, slowest {slowest} total {total} us",
        times.len()
    ))
}

fn sorted_samples_line(times: &[u32]) -> Option<String> {
    if times.is_empty() || times.iter().any(|&t| t == 0) {
        return None;
    }
    let list: Vec<String> = times.iter().map(u32::to_string).collect();
    Some(format!("benchmark sorted us: [{}]", list.join(", ")))
}

fn cpu_counters() -> Option<(u64, u64, u64)> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes};
    fn units(f: FILETIME) -> u64 {
        (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)
    }
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut idle, mut kernel, mut user) = (zero, zero, zero);
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let (mut created, mut exited, mut process_kernel, mut process_user) = (zero, zero, zero, zero);
    if unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut process_kernel, &mut process_user) } == 0 {
        return None;
    }
    Some((units(kernel) + units(user), units(idle), units(process_user) + units(process_kernel)))
}

fn cpu_shares(prev: (u64, u64, u64), now: (u64, u64, u64)) -> Option<(f64, f64)> {
    let total = now.0.saturating_sub(prev.0);
    if total == 0 {
        return None;
    }
    let idle = now.1.saturating_sub(prev.1).min(total);
    let process = now.2.saturating_sub(prev.2);
    Some((
        100.0 * process as f64 / total as f64,
        100.0 * (total - idle) as f64 / total as f64,
    ))
}

fn cpu_logged() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_CPU_LOG"))
}

struct Meter {
    since: std::time::Instant,
    frames: u32,
    line_frames: u64,
    headline: Headline,
    drawn: u64,
    logged: std::time::Instant,
    presented: Option<std::time::Instant>,
    intervals: Vec<u32>,
    cpu: Option<(u64, u64, u64)>,
    caption: Option<Vec<u16>>,
    plots: Plots,
}

impl Meter {
    fn new() -> Self {
        let now = std::time::Instant::now();
        Meter {
            since: now,
            frames: 0,
            line_frames: 0,
            headline: Headline::default(),
            drawn: crate::draw::drawn(),
            logged: now,
            presented: None,
            intervals: Vec::new(),
            cpu: None,
            caption: None,
            plots: Plots::new(),
        }
    }

    fn intervals_line(&mut self) {
        let mut times = std::mem::take(&mut self.intervals);
        if times.len() >= 2 {
            let mut steps: Vec<u32> = times.windows(2).map(|w| w[0].abs_diff(w[1])).collect();
            times.sort_unstable();
            steps.sort_unstable();
            let at = |sorted: &[u32], share: f64| {
                f64::from(sorted[((sorted.len() - 1) as f64 * share).round() as usize]) / 1e3
            };
            tracing::info!(
                "times between presents over {} frames: shortest {:.1} ms, median {:.1}, 95th percentile {:.1}, 99th \
                 {:.1}, longest {:.1}; change from one to the next: median {:.1} ms, 95th percentile {:.1}, largest {:.1}",
                times.len(),
                at(&times, 0.0),
                at(&times, 0.5),
                at(&times, 0.95),
                at(&times, 0.99),
                at(&times, 1.0),
                at(&steps, 0.5),
                at(&steps, 0.95),
                at(&steps, 1.0),
            );
            if frame_lows_logged() {
                for (scale, name) in [(100, "1%"), (1000, "0.1%")] {
                    if let Some(line) = interval_low_line(&times, scale, name) {
                        tracing::info!("{line}");
                    }
                }
            }
            if frame_samples_logged() {
                if let Some(line) = sorted_samples_line(&times) {
                    tracing::info!("{line}");
                }
            }
        }
        times.clear();
        self.intervals = times;
    }

    fn cpu_line(&mut self) -> Option<String> {
        let now = cpu_counters()?;
        let prev = self.cpu.replace(now)?;
        let (process, system) = cpu_shares(prev, now)?;
        Some(format!(
            "  cpu: the process {process:.1}% of total logical CPU capacity, the system {system:.1}% busy"
        ))
    }

    fn frame(&mut self, hwnd: HWND) {
        self.frame_at(hwnd, std::time::Instant::now());
    }

    fn frame_at(&mut self, hwnd: HWND, now: std::time::Instant) {
        if let Some(before) = self.presented.replace(now) {
            let us = (now - before).as_micros().min(u128::from(u32::MAX)) as u32;
            self.intervals.push(us);
            crate::flip::presented(us);
            crate::cardslow::frame(us);
            crate::hitch::presented(now, now - before);
        }
        #[cfg(feature = "diagnostics")]
        tracing::trace!(target: "leila_gpu::frame", token = crate::frame::current(), "present: counted");
        #[cfg(feature = "diagnostics")]
        crate::copystat::presented();
        self.frames += 1;
        self.line_frames += 1;
        self.plots.frame();
        crate::list::thin_frame(now);
        crate::overlay::perf::frame();
        crate::cardzones::frame();
        crate::drawstat::frame();
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed < std::time::Duration::from_secs(1) {
            return;
        }
        let drawn = crate::draw::drawn();
        let frames = f64::from(self.frames);
        let fps = frames / elapsed.as_secs_f64();
        let ms = elapsed.as_secs_f64() * 1000.0 / frames;
        let draws = (drawn - self.drawn) as f64 / frames;
        (self.since, self.frames, self.drawn) = (now, 0, drawn);
        let [cpu, gpu] = [0, 1].map(|i| {
            SUBMISSION_US[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames
        });
        let [copy_ms, copy_mb] = [0, 1].map(|i| {
            let scale = if i % 2 == 0 { 1e3 } else { 1e6 };
            PREPARING[i].swap(0, Ordering::Relaxed) as f64 / scale / frames
        });
        let [back_ms, back_mb] = [0, 1].map(|i| {
            COPY_BACK[i].swap(0, Ordering::Relaxed) as f64 / [1e3, 1e6][i] / frames
        });
        let dropped = crate::draw::take_dropped() as f64 / frames;
        if crate::framewaits::waits_only() {
            crate::framewaits::report(frames);
        }
        crate::faultlog::frames(frames);
        self.plots.taken(&TAKEN_EACH_SECOND);
        let indirect = crate::list::take_indirect() as f64 / frames;
        let mesh_largest = MESH_GROUPS[0].swap(0, Ordering::Relaxed);
        let mesh_groups = MESH_GROUPS[1].swap(0, Ordering::Relaxed) as f64 / frames;
        let [spent, full] = [0, 1].map(|i| BUDGET_SPENT[i].swap(0, Ordering::Relaxed));
        tracing::debug!(
            "indirect mesh dispatches: the largest group count asked for {mesh_largest} (run: at most 65535), {mesh_groups:.0} groups asked per frame \
             by records clamped for their own draw (alone or replayed); the most of a list's indirect budget one run spent {:.2}%, \
             {full} runs spent all of it (their later records ran empty)",
            spent as f64 * 100.0 / f64::from(crate::indirect::budget()),
        );
        {
            let n = CLAMP_NOTES.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
            tracing::debug!(
                "indirect records the clamp bounded per frame: for their own execution {:.1}, the counts of {:.2} of them \
                 changed (bounds or budget)",
                n[1],
                n[0],
            );
        }
        {
            let m = |i: usize| crate::shadow::MAPPED[i].load(Ordering::Relaxed);
            let c = |i: usize| SCRATCH_ON_CARD[i].load(Ordering::Relaxed);
            tracing::debug!(
                "buffers in the card's memory that the CPU maps (GPU upload heaps), since the start: windows outside buffers \
                 {} MB alive ({} made, {} left in the PC's memory for room), {} declarations of \
                 shader writes to them (the CPU reads those over the bus); list scratch {} chunks {} MB",
                m(0) >> 20,
                m(1),
                m(2),
                m(3),
                c(0),
                c(1) >> 20
            );
            let r = crate::shadow::MAPPED_READ.each_ref().map(|r| r.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames);
            tracing::debug!(
                "  read by the CPU from copies mapped in the card's memory (write-combined, over the bus; each megabyte \
                 costs some tens of milliseconds), MB per frame: snapshots of declared ranges {:.3}, the compare after \
                 the card {:.3}, the landing's merges {:.3}, diagnostics {:.3}",
                r[0],
                r[1],
                r[3],
                r[4],
            );
        }
        {
            let r = crate::shadow::RACE.each_ref().map(|r| r.swap(0, Ordering::Relaxed));
            tracing::debug!(
                "  shader-written bytes at risk since the last line (each kind warned the first 8 times): declared ranges \
                 released while a flight in the air still declared them {} (diagnostics builds), released twice by one \
                 landing {}, snapshots given back with parts not yet taken {}, compares or merges that \
                 found no snapshot {}, merges left with title memory not there {}; snapshot parts taken {}; \
                 4 KiB pieces of our writes into title memory that failed {}",
                r[0],
                r[1],
                r[2],
                r[4],
                r[5],
                r[6],
                r[7],
            );
        }
        late_line(frames);
        #[cfg(feature = "diagnostics")]
        crate::queues::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::safecopy::steps_line(frames);
        #[cfg(feature = "diagnostics")]
        crate::fillclose::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::constcheck::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::passrec::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::descriptor::host::drawstat::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::descriptor::stage::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::list::dispatch_x_line(frames);
        #[cfg(feature = "diagnostics")]
        crate::skinstat::line(frames);
        #[cfg(feature = "diagnostics")]
        crate::nullviews::line(frames);
        let busy = card_clock_line(frames, ms);
        self.headline.add(
            elapsed.as_secs_f64(),
            frames,
            [cpu, gpu, copy_ms, copy_mb, back_ms, back_mb, draws, dropped, indirect],
            busy,
        );
        crate::overlay::perf::second(busy, copy_mb);
        crate::cardhome::drew(draws);
        crate::cardslow::second(draws, busy);
        crate::traffic::add(crate::traffic::REFRESHED, (copy_mb * 1e6 * frames) as u64);
        crate::traffic::add(crate::traffic::BACK, (back_mb * 1e6 * frames) as u64);
        crate::hostmem::second();
        crate::cardroom::second();
        crate::placedrt::second();
        crate::evict::second();
        crate::mips::compact::second();
        crate::heapfeed::line(frames);
        crate::shadow::object_direct_line(frames);
        crate::inplace::line(frames);
        copy_line(frames);
        presents_ahead_line();
        crate::shadow::back_line(frames);
        {
            let [passes, pieces, compares] = [0, 1, 2].map(|i| CARD_PASSES[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if passes + compares > 0.0 {
                tracing::debug!(
                    "our passes over copies in the card's memory per frame: {passes:.0} hash passes over {pieces:.0} pieces after \
                     ranges were sent up, {compares:.0} compare passes"
                );
            }
        }
        {
            #[cfg(feature = "diagnostics")]
            crate::texture::unfed_line(frames);
            let [changes, waiting, under_way] = [0, 1, 2].map(|i| {
                crate::watch::REMAPS[i].swap(0, Ordering::Relaxed) as f64 / [1.0, 1e3, 1e3][i] / frames
            });
            if changes > 0.0 {
                let [maps, mapped, unmaps, unmapped, cuts, again, faults, late, section, place, singly, joined] =
                    crate::watch::VIEW_CALLS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
                tracing::debug!(
                    "changes of title memory's mapping per frame: {changes:.0}, {waiting:.1} ms of them waiting for reads in place, \
                     {under_way:.1} ms under way (each holds the bytes it changes); views mapped {maps:.1} showing {mapped:.1} \
                     pages, taken away {unmaps:.1} showing {unmapped:.1} pages, of them {cuts:.1} for a part only ({again:.1} \
                     pages mapped again) and {joined:.1} to be mapped again as part of a longer view; views that \
                     ended short of the pages asked for: {section:.1} at a page of another section, {place:.1} at a page not at the next place of the section, {singly:.1} pages \
                     mapped one by one over placeholders that would not join; title threads' faults in such a gap: \
                     {faults:.2} waited out, {late:.2} that found the address mapped again; views alive now {}",
                    crate::watch::VIEWS_ALIVE.load(Ordering::Relaxed)
                );
            }
            crate::pager::line(frames);
            crate::mips::line(frames);
            crate::slotfree::line(frames);
            #[cfg(feature = "diagnostics")]
            crate::shows::line();
            #[cfg(feature = "diagnostics")]
            crate::tableslots::line(frames);
        }
        let picked = crate::draw::HEAP_BUFFER_PASSES.swap(0, Ordering::Relaxed) as f64 / frames;
        let picked_ms =
            crate::draw::HEAP_BUFFER_MICROS.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames;
        let [picked_views, picked_copies] =
            [0, 1].map(|i| crate::draw::HEAP_PASS_VIEWS[i].swap(0, Ordering::Relaxed) as f64 / frames);
        let [twin_to_depth, twin_to_colour] =
            [2, 3].map(|i| crate::resource::TWINS[i].swap(0, Ordering::Relaxed) as f64 / frames);
        let planes = crate::resource::PLANES[0].swap(0, Ordering::Relaxed) as f64 / frames;
        let card = crate::shadow::card_stats();
        crate::drivercache::second();
        #[cfg(feature = "diagnostics")]
        let slow = crate::watch::slow_asks();
        #[cfg(feature = "diagnostics")]
        let drops = crate::pipeline::take_drops();
        if now.saturating_duration_since(self.logged) >= std::time::Duration::from_secs(5) {
            self.logged = now;
            let line_frames = std::mem::take(&mut self.line_frames) as f64;
            self.intervals_line();
            crate::submitahead::line(line_frames);
            card_clock_logged(line_frames);
            crate::feed::line(line_frames);
            #[cfg(feature = "diagnostics")]
            crate::descriptor::makings_line();
            #[cfg(feature = "diagnostics")]
            tracing::debug!(
                "write-watch askings of a millisecond or more: {:.1} a frame, {:.1} ms a frame; the longest asking {:.1} ms",
                slow[0] as f64 / frames,
                slow[1] as f64 / 1e3 / frames,
                slow[2] as f64 / 1e3
            );
            {
                use crate::shadow::SMALL;
                let taken: [f64; 2] = std::array::from_fn(|i| {
                    SMALL[1 + i].swap(0, Ordering::Relaxed) as f64 / line_frames
                });
                let merge: [f64; 4] = std::array::from_fn(|i| {
                    crate::shadow::MERGE_SETTLES[i].swap(0, Ordering::Relaxed) as f64 / line_frames
                });
                tracing::debug!(
                    "small title buffers' copies (under the least size of a copy in the card's memory) alive: {} in the \
                     PC's memory; per frame: {:.0} asked for in the card's memory, {:.0} in the PC's memory only; \
                     settles asked by the merge of title bytes under flights' writes, per frame, by why: not \
                     write-watched {:.2}, the journal could not say {:.2}, no snapshot {:.2}, too many changed runs for \
                     copies in the card's memory {:.2}",
                    SMALL[0].load(Ordering::Relaxed),
                    taken[0],
                    taken[1],
                    merge[0],
                    merge[1],
                    merge[2],
                    merge[3],
                );
            }
            {
                let per_frame = |i: usize| card[i] as f64 / frames;
                tracing::debug!(
                    "host copies in the card's memory: {} copies {} MB, their bytes from before {} MB; per frame: \
                     {:.1} MB sent up in {:.0} ranges, {:.0} pieces compared on the card, {:.0} of them fetched \
                     ({:.1} MB) with {:.1} more waits for the card ({:.1} ms)",
                    card[7],
                    card[8] >> 20,
                    card[9] >> 20,
                    per_frame(0) / 1e6,
                    per_frame(1),
                    per_frame(2),
                    per_frame(3),
                    per_frame(4) / 1e6,
                    per_frame(5),
                    per_frame(6) / 1e3
                );
            }
            crate::made::log(line_frames);
            crate::allocators::log(line_frames);
            {
                let why = [0, 1, 2, 3, 4].map(|i| {
                    crate::draw::HEAP_PASS_WHY[i].swap(0, Ordering::Relaxed) as f64 / line_frames
                });
                let freed = [0, 1].map(|i| {
                    crate::descriptor::host::FREED_SLOTS[i].swap(0, Ordering::Relaxed) as f64
                        / line_frames
                });
                #[cfg(feature = "diagnostics")]
                let sweep = {
                    let found = [0, 1, 2, 3, 4].map(|i| crate::draw::HEAP_SWEEP_FOUND[i].load(Ordering::Relaxed));
                    format!(
                        "{:.0} as the sweep's share; slots the sweep found changed that none of those had named, so far: {} \
                         whose view had ended, {} whose memory has no copy any more, {} with a copy where there was none, {} \
                         with another copy, {} reading another range of the same copy",
                        why[4], found[0], found[1], found[2], found[3], found[4],
                    )
                };
                #[cfg(not(feature = "diagnostics"))]
                let sweep = "no sweep in this build";
                tracing::debug!(
                    "buffer views picked by index, looked at per frame by what named them: {:.0} written, {:.0} whose \
                     view a release ended, {:.0} whose memory's host copies changed, {:.0} in a pass over all of them, \
                     {sweep}; view slots the title freed per frame: {:.0}, {:.0} of them holding a buffer view (named as \
                     written)",
                    why[0],
                    why[1],
                    why[2],
                    why[3],
                    freed[0],
                    freed[1],
                );
            }
            tracing::debug!(
                "heap buffer views picked by index per frame: {picked:.1} passes, {picked_ms:.1} ms, {picked_views:.0} \
                 buffer views looked at, {picked_copies:.0} host copies refreshed; texture slots written so far: {placed} \
                 placed, {objects} of objects; buffer views left null as the host would refuse them, so far: {refused}",
                placed = crate::descriptor::host::PLACED_TEXTURE_SLOTS.load(Ordering::Relaxed),
                objects = crate::descriptor::host::OBJECT_TEXTURE_SLOTS.load(Ordering::Relaxed),
                refused = crate::descriptor::host::REFUSED_VIEWS.load(Ordering::Relaxed),
            );
            tracing::debug!(
                "depth textures with unordered access, so far: {du0} made, bound as depth {du1} times, cleared as depth \
                 {du2} times, unordered views refused {du3} times; depth twins: {} alive, {} depth textures left without \
                 one; per frame: twin copies {twin_to_depth:.1} into depth textures and {twin_to_colour:.1} into twins, \
                 depth planes drawn from their twins {planes:.1}; depth planes not given back to a twin, so far: {}",
                crate::resource::TWINS[0].load(Ordering::Relaxed),
                crate::resource::TWINS[1].load(Ordering::Relaxed),
                crate::resource::PLANES[1].load(Ordering::Relaxed),
                du0 = crate::resource::DEPTH_UNORDERED[0].load(Ordering::Relaxed),
                du1 = crate::resource::DEPTH_UNORDERED[1].load(Ordering::Relaxed),
                du2 = crate::resource::DEPTH_UNORDERED[2].load(Ordering::Relaxed),
                du3 = crate::resource::DEPTH_UNORDERED[3].load(Ordering::Relaxed),
            );
            let (fps, ms, [cpu, gpu, copy_ms, copy_mb, back_ms, back_mb, draws, dropped, indirect], busy) =
                std::mem::take(&mut self.headline).figures();
            DRAWS_PER_FRAME.store(draws.max(0.0) as u32, Ordering::Relaxed);
            tracing::info!(
                "{fps:.1} fps, {ms:.1} ms/frame ({cpu:.1} ms preparing: copies {copy_ms:.1} ms {copy_mb:.1} MB; {gpu:.1} ms \
                 on the GPU; {back_ms:.1} ms copying back {back_mb:.1} MB), {draws:.0} draws/frame; dropped per frame: \
                 {dropped:.0} without a host pipeline ({making} being made), {indirect:.0} indirect executions; {busy}",
                making = crate::pipeline::making(),
                busy = busy_text(busy),
            );
            if crate::pipeline::play_wait_log_on() {
                let [waits, us, longest_us] = crate::pipeline::take_play_waits();
                tracing::info!(
                    wait_ms = format_args!("{:.2}", us as f64 / 1e3),
                    waits,
                    longest_ms = format_args!("{:.2}", longest_us as f64 / 1e3),
                    "pipelines: title threads' waits in play since the last frame line"
                );
            }
            if cpu_logged() {
                if let Some(line) = self.cpu_line() {
                    tracing::info!("{line}");
                }
            }
            crate::list::record_priority_line();
            crate::lightwaits::line();
            crate::flip::line(line_frames, draws);
            crate::nativedraws::line(line_frames);
            crate::nativerecord::line(line_frames);
            if let Some(line) = ON_PLACEMENT_LINE.get() {
                line();
            }
            if let Some(groups) = host_if_initialized().and_then(|h| h.video_memory_groups()) {
                let line = card_memory_line(groups);
                leila_core::runinfo::set("card memory", line.trim_start());
                tracing::info!("{line}");
                crate::hostmem::detail(groups[0][1]);
            }
            crate::reflex::line();
            crate::rt::line();
            crate::cardzones::report();
            crate::drawstat::report();
            crate::shadow::memory_line();
            crate::descriptor::fill_line();
            if let Some(report) = ON_EVERY_REPORT.get() {
                report();
            }
            #[cfg(feature = "diagnostics")]
            {
                crate::copystat::log(line_frames);
                let reports = ON_REPORT.lock().unwrap_or_else(|e| e.into_inner()).clone();
                for report in reports {
                    report();
                }
                self.plots.taken(&TAKEN_BY_LINES);
                for (why, n) in drops.iter().take(40) {
                    tracing::debug!(
                        "draws dropped without a host pipeline: {:.1} a frame, {why}",
                        *n as f64 / frames
                    );
                }
            }
        }
        if self.caption.is_none() {
            let mut buffer = vec![0u16; 512];
            let n = unsafe { InternalGetWindowText(hwnd, &mut buffer) };
            buffer.truncate(n.max(0) as usize);
            self.caption = Some(buffer);
        }
        if self.caption.is_none() {
            return;
        }
        let _ = draws;
        let text = format!("Leila | {fps:.0} fps {ms:.1} ms");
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
                                static ICONED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                                if ICONED.swap(hwnd, Ordering::Relaxed) != hwnd {
                                    for (kind, size) in [(ICON_BIG, 32), (ICON_SMALL, 16)] {
                                        let icon = own_icon(size);
                                        if !icon.is_invalid() {
                                            SendMessageW(HWND(hwnd as *mut _), WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon.0 as isize)));
                                        }
                                    }
                                }
                                let _ = SetWindowTextW(HWND(hwnd as *mut _), PCWSTR(text.as_ptr()));
                            },
                            None => std::thread::sleep(std::time::Duration::from_millis(100)),
                        }
                    }
                });
        });
    }
}

pub fn build_name() -> &'static str {
    match option_env!("LEILA_BUILD") {
        Some(name) if !name.trim().is_empty() => name.trim(),
        _ => "dev",
    }
}

#[cfg(test)]
mod headline_tests {
    use super::*;

    #[test]
    fn the_build_name_is_never_empty() {
        let name = super::build_name();
        assert!(!name.is_empty());
        assert_eq!(name, name.trim());
    }

    #[test]
    fn the_logged_line_is_of_every_second_since_the_last_and_not_the_last_alone() {
        let mut h = Headline::default();
        for _ in 0..4 {
            h.add(1.0, 32.0, [5.0, 0.0, 0.0, 0.2, 0.0, 0.0, 8000.0, 0.0, 0.0], Some(98.0));
        }
        h.add(1.0, 59.0, [3.0, 0.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0], Some(10.0));
        let (fps, ms, figures, busy) = h.figures();
        assert!((fps - 187.0 / 5.0).abs() < 1e-9);
        assert!((ms - 5000.0 / 187.0).abs() < 1e-9);
        assert!((figures[6] - (4.0 * 32.0 * 8000.0 + 59.0 * 2.0) / 187.0).abs() < 1e-9);
        assert!((figures[0] - (4.0 * 32.0 * 5.0 + 59.0 * 3.0) / 187.0).abs() < 1e-9);
        assert!((busy.unwrap() - (4.0 * 98.0 + 10.0) / 5.0).abs() < 1e-9);
    }

    #[test]
    fn seconds_without_the_cards_count_leave_busy_unsaid_and_nothing_divides_by_zero() {
        let mut h = Headline::default();
        assert_eq!(h.figures().0, 0.0);
        h.add(1.0, 60.0, [0.0; HEADLINE_FIGURES], None);
        assert_eq!(h.figures().3, None);
        assert!((h.figures().0 - 60.0).abs() < 1e-9);
    }
}

#[cfg(test)]
pub(crate) mod alone_in_process {
    const MARKER: &str = "TEST_ALONE_OF";

    pub(crate) fn alone(module: &str, name: &str, envs: &[(&str, &str)], body: impl FnOnce()) {
        match std::env::var(MARKER) {
            Ok(of) if of == name => body(),
            Ok(of) => panic!("{MARKER} is {of:?} in the process of test {name:?}"),
            Err(_) => start(module, name, envs),
        }
    }

    pub(super) fn start(module: &str, name: &str, envs: &[(&str, &str)]) {
        let path = module.split_once("::").map_or(module, |(_, rest)| rest);
        let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args(["--exact", &format!("{path}::{name}"), "--test-threads=1", "--include-ignored", "--nocapture"])
            .env(MARKER, name)
            .envs(envs.iter().copied())
            .output()
            .expect("the test binary started again");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success() && said.contains("1 passed;"), "{said}");
        println!("{said}");
    }
}

#[cfg(test)]
mod meter_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use tracing::span::{Attributes, Id, Record};

    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Logged {
        level: tracing::Level,
        text: String,
    }

    fn texts(logged: &[Logged]) -> Vec<String> {
        logged.iter().map(|l| l.text.clone()).collect()
    }

    fn texts_at(logged: &[Logged], level: tracing::Level) -> Vec<String> {
        logged
            .iter()
            .filter(|l| l.level == level)
            .map(|l| l.text.clone())
            .collect()
    }

    struct Lines(Arc<Mutex<Vec<Logged>>>, tracing::Level);

    impl tracing::Subscriber for Lines {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= self.1
        }

        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }

        fn record(&self, _: &Id, _: &Record<'_>) {}

        fn record_follows_from(&self, _: &Id, _: &Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            struct Text(String);
            impl tracing::field::Visit for Text {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }
            let mut text = Text(String::new());
            event.record(&mut text);
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(Logged {
                    level: *event.metadata().level(),
                    text: text.0,
                });
        }

        fn enter(&self, _: &Id) {}

        fn exit(&self, _: &Id) {}
    }

    #[test]
    fn a_capture_has_its_threads_lines_and_texts_at_reads_one_level() {
        let lines = Arc::new(Mutex::new(Vec::new()));
        tracing::subscriber::with_default(Lines(lines.clone(), tracing::Level::INFO), || {
            tracing::info!("first");
            std::thread::spawn(|| tracing::info!("another thread's"))
                .join()
                .expect("a thread that logged");
            tracing::error!("an error on this thread");
            tracing::info!("second");
        });
        let logged = lines.lock().unwrap();
        assert_eq!(
            texts(&logged),
            ["first", "an error on this thread", "second"]
        );
        assert_eq!(texts_at(&logged, tracing::Level::INFO), ["first", "second"]);
        assert_eq!(
            texts_at(&logged, tracing::Level::ERROR),
            ["an error on this thread"]
        );
    }

    fn window() -> HWND {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows::core::w!("STATIC"),
                windows::core::w!("leila meter test"),
                WINDOW_STYLE(0),
                0,
                0,
                1,
                1,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("a message-only window")
    }

    fn second(meter: &mut Meter, hwnd: HWND, frames: u32, since_logged: Duration) {
        let start = meter.since;
        for frame in 1..frames {
            let elapsed =
                Duration::from_nanos(1_000_000_000 * u64::from(frame) / u64::from(frames));
            meter.frame_at(hwnd, start + elapsed);
        }
        let now = start + Duration::from_secs(1);
        meter.logged = now
            .checked_sub(since_logged)
            .expect("a clock past the time between logged lines");
        meter.frame_at(hwnd, now);
    }

    fn alone(name: &str, body: impl FnOnce()) {
        super::alone_in_process::alone(module_path!(), name, &[], body);
    }

    fn start_alone(name: &str) {
        super::alone_in_process::start(module_path!(), name, &[]);
    }

    struct Neighbour(
        Arc<std::sync::atomic::AtomicBool>,
        Option<std::thread::JoinHandle<()>>,
    );

    impl Neighbour {
        fn new() -> Self {
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let thread = std::thread::spawn({
                let (stop, started) = (stop.clone(), started.clone());
                move || {
                    while !stop.load(Ordering::Relaxed) {
                        crate::allocators::skipped();
                        crate::made::at("neighbour", 0);
                        CARD_PASSES[0].fetch_add(1, Ordering::Relaxed);
                        CARD_CLOCK_US[0].fetch_add(1, Ordering::Relaxed);
                        started.store(true, Ordering::Relaxed);
                        std::thread::sleep(Duration::from_micros(100));
                    }
                }
            });
            while !started.load(Ordering::Relaxed) {
                std::thread::yield_now();
            }
            Neighbour(stop, Some(thread))
        }
    }

    impl Drop for Neighbour {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
            if let Some(thread) = self.1.take() {
                let _ = thread.join();
            }
        }
    }

    #[test]
    fn a_neighbour_bumping_the_counters_reaches_a_meter_driven_in_this_process() {
        alone(
            "a_neighbour_bumping_the_counters_reaches_a_meter_driven_in_this_process",
            || {
                let _neighbour = Neighbour::new();
                let reached = std::panic::catch_unwind(counters_taken_by_logged_lines_body);
                assert!(
                    reached.is_err(),
                    "a neighbour's counts were not in the lines"
                );
            },
        );
    }

    #[test]
    fn a_neighbour_bumping_the_counters_does_not_reach_a_meter_driven_alone() {
        let _serial = serial();
        let _neighbour = Neighbour::new();
        start_alone("counters_taken_by_logged_lines_are_per_frame_since_the_last_line");
    }

    fn line(lines: &[String], prefix: &str) -> String {
        lines
            .iter()
            .find(|l| l.starts_with(prefix))
            .cloned()
            .unwrap_or_else(|| panic!("no line {prefix:?} in {lines:#?}"))
    }

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static SERIAL: Mutex<()> = Mutex::new(());
        let held = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _ = host();
        held
    }

    struct Watched([bool; 2]);

    impl Watched {
        fn new(queues: [bool; 2]) -> Self {
            Watched([0, 1].map(|q| CARD_CLOCK_WATCHED[q].swap(queues[q], Ordering::Relaxed)))
        }
    }

    impl Drop for Watched {
        fn drop(&mut self) {
            for (q, was) in self.0.into_iter().enumerate() {
                CARD_CLOCK_WATCHED[q].store(was, Ordering::Relaxed);
            }
        }
    }

    #[test]
    fn the_frame_line_says_how_busy_the_card_was() {
        alone(
            "the_frame_line_says_how_busy_the_card_was",
            the_frame_line_body,
        );
    }

    fn the_frame_line_body() {
        let _serial = serial();
        let lines = Arc::new(Mutex::new(Vec::new()));
        tracing::subscriber::with_default(Lines(lines.clone(), tracing::Level::INFO), || {
            let hwnd = window();
            let mut meter = Meter::new();
            for queues in [[false, false], [true, false], [false, true], [true, true]] {
                let _watched = Watched::new(queues);
                CARD_CLOCK_US[0].fetch_add(250_000, Ordering::Relaxed);
                second(&mut meter, hwnd, 10, Duration::from_secs(5));
            }
        });
        let lines = texts(&lines.lock().unwrap());
        let frames: Vec<&String> = lines
            .iter()
            .filter(|l| l.starts_with("10.0 fps, "))
            .collect();
        let [unknown @ .., counted] = &frames[..] else {
            panic!("no frame lines in {lines:#?}")
        };
        assert_eq!(unknown.len(), 3, "{lines:#?}");
        for frame in &frames {
            assert!(
                frame.contains(" draws/frame; dropped per frame: "),
                "{frame}"
            );
        }
        let tail = " indirect executions; the card's busy share unknown (no card clock)";
        for frame in unknown {
            assert!(frame.ends_with(tail), "{lines:#?}");
        }
        let tail = " indirect executions; the card about 75% busy";
        assert!(counted.ends_with(tail), "{counted}");
    }

    #[test]
    fn the_busy_share_is_said_unknown_without_the_cards_clock() {
        assert_eq!(busy_text(Some(96.6)), "the card about 97% busy");
        assert_eq!(
            busy_text(None),
            "the card's busy share unknown (no card clock)"
        );
    }

    const UNCREATED_CHILD: &str = "LEILA_METER_TEST_UNCREATED_CHILD";

    #[test]
    fn a_debug_second_leaves_the_host_uncreated() {
        if std::env::var_os(UNCREATED_CHILD).is_some() {
            let lines = Arc::new(Mutex::new(Vec::new()));
            let capture = Lines(lines.clone(), tracing::Level::DEBUG);
            let budget = tracing::subscriber::with_default(capture, || {
                let hwnd = window();
                let mut meter = Meter::new();
                second(&mut meter, hwnd, 10, Duration::from_secs(5));
                crate::cardmem::line(&crate::hostmem::now(), 0)
            });
            let lines = texts(&lines.lock().unwrap());
            line(&lines, "indirect mesh dispatches: ");
            line(&lines, "the card's time by what ran (LEILA_CARD_TIMES), ");
            assert!(budget.starts_with("; the card's budget: "), "{budget}");
            assert!(
                HOST.get().is_none(),
                "the logged second created the host device"
            );
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args([
                "--exact",
                "host::meter_tests::a_debug_second_leaves_the_host_uncreated",
                "--test-threads=1",
            ])
            .env(UNCREATED_CHILD, "1")
            .env("LEILA_CARD_TIMES", "1")
            .output()
            .expect("the test binary started again");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success() && said.contains("1 passed;"), "{said}");
    }

    fn from_the_frame_line(lines: &[String]) -> &[String] {
        let at = lines.iter().position(|l| l.starts_with("10.0 fps, "));
        &lines[at.unwrap_or_else(|| panic!("no frame line in {lines:#?}"))..]
    }

    #[test]
    fn reflex_sleeps_follow_the_frame_line_at_info_while_there_are_any() {
        alone(
            "reflex_sleeps_follow_the_frame_line_at_info_while_there_are_any",
            reflex_follow_body,
        );
    }

    fn reflex_follow_body() {
        let _serial = serial();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let reports =
            tracing::subscriber::with_default(Lines(lines.clone(), tracing::Level::INFO), || {
                let hwnd = window();
                let mut meter = Meter::new();
                let _on = crate::reflex::testing::On::new();
                [&[2_000, 4_000, 9_000][..], &[1_000], &[]].map(|sleeps| {
                    for &us in sleeps {
                        crate::reflex::testing::slept(us);
                    }
                    second(&mut meter, hwnd, 10, Duration::from_secs(5));
                    texts_at(
                        &std::mem::take(&mut *lines.lock().unwrap()),
                        tracing::Level::INFO,
                    )
                })
            });
        let after = |report: &[String]| -> Option<String> {
            let mut after = from_the_frame_line(report)[1..].iter();
            after.find(|l| !l.starts_with("  card memory, ")).cloned()
        };
        let said = "  Reflex: 3 sleeps before a game tick since the last line, 5.0 ms on average, the longest 9.0 ms";
        assert_eq!(after(&reports[0]).as_deref(), Some(said), "{reports:#?}");
        let said = "  Reflex: 1 sleeps before a game tick since the last line, 1.0 ms on average, the longest 1.0 ms";
        assert_eq!(after(&reports[1]).as_deref(), Some(said), "{reports:#?}");
        from_the_frame_line(&reports[2]);
        assert!(
            !reports[2].iter().any(|l| l.contains("Reflex")),
            "{reports:#?}"
        );
    }

    #[test]
    fn reflex_sleeps_are_not_said_while_reflex_is_off_nor_later() {
        alone(
            "reflex_sleeps_are_not_said_while_reflex_is_off_nor_later",
            reflex_off_body,
        );
    }

    fn reflex_off_body() {
        let _serial = serial();
        let lines = Arc::new(Mutex::new(Vec::new()));
        tracing::subscriber::with_default(Lines(lines.clone(), tracing::Level::DEBUG), || {
            let hwnd = window();
            let mut meter = Meter::new();
            {
                let _on = crate::reflex::testing::On::new();
                second(&mut meter, hwnd, 10, Duration::from_secs(5));
            }
            let on = texts(&std::mem::take(&mut *lines.lock().unwrap()));
            let counted = line(&on, "Reflex since the last line: ");
            let none = "0 sleeps before a game tick, 0.0 ms on average, the longest 0.0 ms;";
            assert!(counted.contains(none), "{counted}");
            assert!(!on.iter().any(|l| l.starts_with("  Reflex")), "{on:#?}");
            crate::reflex::testing::slept(3_000);
            second(&mut meter, hwnd, 10, Duration::from_secs(5));
            let off = texts(&std::mem::take(&mut *lines.lock().unwrap()));
            from_the_frame_line(&off);
            assert!(!off.iter().any(|l| l.contains("Reflex")), "{off:#?}");
            let _on = crate::reflex::testing::On::new();
            second(&mut meter, hwnd, 10, Duration::from_secs(5));
        });
        let lines = texts(&lines.lock().unwrap());
        let counted = line(&lines, "Reflex since the last line: ");
        assert!(
            counted.contains("0 sleeps before a game tick, 0.0 ms on average, the longest 0.0 ms;"),
            "{counted}"
        );
        assert!(
            !lines.iter().any(|l| l.starts_with("  Reflex")),
            "{lines:#?}"
        );
    }

    #[test]
    fn the_card_memory_line_says_use_and_budget_in_megabytes() {
        let mb = |n: u64| n << 20;
        assert_eq!(
            card_memory_line([[mb(10_300), mb(9_012), 1, 2], [mb(15_000), mb(312), 3, 4]]),
            "  card memory, the system's count: the card's own in use 9012 MB of a budget of 10300 MB, the PC's \
             shared with the card in use 312 MB of 15000 MB"
        );
    }

    #[test]
    #[ignore = "requires a D3D12 adapter"]
    fn the_card_memory_line_follows_the_frame_line_at_info() {
        let _serial = serial();
        host().expect("a D3D12 device");
        let lines = Arc::new(Mutex::new(Vec::new()));
        tracing::subscriber::with_default(Lines(lines.clone(), tracing::Level::INFO), || {
            let mut meter = Meter::new();
            second(&mut meter, window(), 10, Duration::from_secs(5));
        });
        let lines = texts_at(&lines.lock().unwrap(), tracing::Level::INFO);
        let memory = &from_the_frame_line(&lines)[1];
        let start = "  card memory, the system's count: the card's own in use ";
        assert!(
            memory.starts_with(start) && memory.contains(" MB of a budget of "),
            "{lines:#?}"
        );
    }

    #[test]
    fn counters_taken_by_logged_lines_are_per_frame_since_the_last_line() {
        alone(
            "counters_taken_by_logged_lines_are_per_frame_since_the_last_line",
            counters_taken_by_logged_lines_body,
        );
    }

    fn counters_taken_by_logged_lines_body() {
        let _serial = serial();
        let lines = Arc::new(Mutex::new(Vec::new()));
        tracing::subscriber::with_default(Lines(lines.clone(), tracing::Level::DEBUG), || {
            let hwnd = window();
            let mut meter = Meter::new();
            for _ in 0..400 {
                crate::allocators::skipped();
                crate::made::at("probe", 0);
            }
            crate::shadow::SMALL[1].fetch_add(400, Ordering::Relaxed);
            crate::shadow::SMALL[2].fetch_add(800, Ordering::Relaxed);
            for (i, n) in [40, 80, 120, 160].into_iter().enumerate() {
                crate::shadow::MERGE_SETTLES[i].fetch_add(n, Ordering::Relaxed);
            }
            for (i, n) in [400, 800, 1200, 1600, 2000].into_iter().enumerate() {
                crate::draw::HEAP_PASS_WHY[i].fetch_add(n, Ordering::Relaxed);
            }
            for (i, n) in [400, 800].into_iter().enumerate() {
                crate::descriptor::host::FREED_SLOTS[i].fetch_add(n, Ordering::Relaxed);
            }
            second(&mut meter, hwnd, 30, Duration::ZERO);
            lines.lock().unwrap().clear();
            CARD_PASSES[0].fetch_add(20, Ordering::Relaxed);
            second(&mut meter, hwnd, 10, Duration::from_secs(5));
            let first = texts(&std::mem::take(&mut *lines.lock().unwrap()));
            for (prefix, want) in [
                ("command allocators a frame:", "held nothing 10.0"),
                ("host objects made a frame: 10.0", "probe at host.rs"),
                (
                    "small title buffers' copies",
                    "per frame: 10 asked for in the card's memory, 20 in the PC's",
                ),
                (
                    "small title buffers' copies",
                    "not write-watched 1.00, the journal could not say 2.00, no snapshot 3.00",
                ),
                (
                    "small title buffers' copies",
                    "copies in the card's memory 4.00",
                ),
                (
                    "buffer views picked by index, looked at",
                    ": 10 written, 20 whose",
                ),
                (
                    "buffer views picked by index, looked at",
                    "30 whose memory's host copies changed, 40 in a pass",
                ),
                (
                    "buffer views picked by index, looked at",
                    "the title freed per frame: 10, 20 of them",
                ),
                (
                    "our passes over copies in the card's memory per frame:",
                    " 2 hash passes",
                ),
            ] {
                let l = line(&first, prefix);
                assert!(l.contains(want), "{want:?} not in {l}");
            }
            for _ in 0..50 {
                crate::allocators::skipped();
            }
            second(&mut meter, hwnd, 5, Duration::from_secs(5));
        });
        let lines = texts(&lines.lock().unwrap());
        let allocators = line(&lines, "command allocators a frame:");
        assert!(allocators.contains("held nothing 10.0"), "{allocators}");
    }

    #[test]
    fn frame_lows_use_the_mean_of_the_slowest_frames_as_clearlyfps_reads_them() {
        let mut times: Vec<u32> = vec![10_000; 990];
        times.extend([20_000; 9]);
        times.push(80_000);
        times.sort_unstable();
        assert_eq!(
            interval_low_line(&times, 100, "1%").as_deref(),
            Some("interval 1% low: 38.462 fps over 1000 frames, slowest 10 total 260000 us")
        );
        assert_eq!(
            interval_low_line(&times, 1000, "0.1%").as_deref(),
            Some("interval 0.1% low: 12.500 fps over 1000 frames, slowest 1 total 80000 us")
        );
        let mut hundred = vec![10_000; 99];
        hundred.push(50_000);
        assert_eq!(interval_low(&hundred, 100), Some((20.0, 1, 50_000)));
        let mut more = vec![10_000; 99];
        more.extend([50_000; 2]);
        assert_eq!(interval_low(&more, 100), Some((20.0, 2, 100_000)));
        assert_eq!(interval_low(&hundred[..99], 100), None);
        assert_eq!(interval_low(&times[..999], 1000), None);
    }

    #[test]
    fn sorted_samples_are_the_positive_intervals_in_microseconds_as_clearlyfps_reads_them() {
        assert_eq!(
            sorted_samples_line(&[5, 10, 20]).as_deref(),
            Some("benchmark sorted us: [5, 10, 20]")
        );
        assert_eq!(sorted_samples_line(&[0, 10]), None);
        assert_eq!(sorted_samples_line(&[]), None);
    }

    #[test]
    fn cpu_shares_are_of_total_logical_capacity_as_clearlyfps_reports_them() {
        assert_eq!(
            cpu_shares((0, 0, 0), (1 << 20, 1 << 19, 1 << 18)),
            Some((25.0, 50.0))
        );
        assert_eq!(cpu_shares((100, 100, 100), (100, 100, 100)), None);
        assert_eq!(cpu_shares((0, 0, 0), (100, 200, 10)), Some((10.0, 0.0)));
    }

    fn interval_log_lines() -> Vec<String> {
        let lines = Arc::new(Mutex::new(Vec::new()));
        tracing::subscriber::with_default(Lines(lines.clone(), tracing::Level::INFO), || {
            let mut meter = Meter::new();
            let mut times = vec![10_000u32; 99];
            times.push(50_000);
            meter.intervals = times;
            meter.intervals_line();
        });
        texts(&lines.lock().unwrap())
    }

    #[test]
    fn frame_log_lows_and_samples_are_off_by_default() {
        let off = interval_log_lines();
        assert!(
            off.iter().any(|l| l.starts_with("times between presents over 100 frames:")),
            "{off:#?}"
        );
        assert!(
            !off.iter().any(|l| l.starts_with("interval ") || l.starts_with("benchmark sorted us")),
            "{off:#?}"
        );
    }

    #[test]
    fn frame_log_low_and_sample_lines_follow_their_switches() {
        fn on() {
            let lines = interval_log_lines();
            let low = line(&lines, "interval 1% low: ");
            assert!(
                low.starts_with("interval 1% low: 20.000 fps over 100 frames, slowest 1 total 50000 us"),
                "{low}"
            );
            assert!(!lines.iter().any(|l| l.starts_with("interval 0.1%")), "{lines:#?}");
            let samples = line(&lines, "benchmark sorted us: [");
            assert!(samples.starts_with("benchmark sorted us: [10000, 10000,"), "{samples}");
            assert!(samples.ends_with(", 50000]"), "{samples}");
        }
        super::alone_in_process::alone(
            module_path!(),
            "frame_log_low_and_sample_lines_follow_their_switches",
            &[("LEILA_FRAME_LOWS", "1"), ("LEILA_FRAME_SAMPLES", "1")],
            on,
        );
    }
}

fn present_back_end_transitions(
    state: D3D12_RESOURCE_STATES,
    overlay_shown: bool,
) -> (
    Option<(D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES)>,
    Option<(D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES)>,
) {
    if overlay_shown {
        let to_overlay =
            (state != D3D12_RESOURCE_STATE_COPY_DEST).then_some((state, D3D12_RESOURCE_STATE_COPY_DEST));
        let to_present = Some((D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT));
        (to_overlay, to_present)
    } else {
        let to_present =
            (state != D3D12_RESOURCE_STATE_PRESENT).then_some((state, D3D12_RESOURCE_STATE_PRESENT));
        (None, to_present)
    }
}

#[cfg(test)]
mod present_back_transitions_tests {
    use super::*;

    fn post_frame_back_state(whole: bool, drawn: bool, capture: bool) -> D3D12_RESOURCE_STATES {
        let mut state = D3D12_RESOURCE_STATE_PRESENT;
        if whole {
            state = D3D12_RESOURCE_STATE_COPY_DEST;
        }
        if drawn {
            state = D3D12_RESOURCE_STATE_RENDER_TARGET;
        }
        if capture && drawn {
            state = D3D12_RESOURCE_STATE_COPY_SOURCE;
        }
        state
    }

    #[test]
    fn skips_copy_dest_bounce_when_overlay_is_hidden() {
        for whole in [false, true] {
            for drawn in [false, true] {
                for capture in [false, true] {
                    let state = post_frame_back_state(whole, drawn, capture);

                    let hidden = present_back_end_transitions(state, false);
                    assert_eq!(hidden.0, None, "whole={whole} drawn={drawn} capture={capture}");
                    match (whole, drawn, capture) {
                        (_, true, true) => {
                            assert_eq!(hidden.1, Some((D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT)));
                        }
                        (_, true, false) => {
                            assert_eq!(hidden.1, Some((D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT)));
                        }
                        (true, false, _) => {
                            assert_eq!(hidden.1, Some((D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT)));
                        }
                        (false, false, _) => {
                            assert_eq!(hidden.1, None);
                        }
                    }

                    let shown = present_back_end_transitions(state, true);
                    match (whole, drawn, capture) {
                        (true, false, _) => assert_eq!(shown.0, None),
                        _ => assert_eq!(shown.0, Some((state, D3D12_RESOURCE_STATE_COPY_DEST))),
                    }
                    assert_eq!(shown.1, Some((D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT)));
                }
            }
        }
    }

    #[test]
    fn present_touch_orders_compute_writes_to_presented_textures() {
        let mut present = Touch { from: 4, ..Touch::default() };
        present.textures.insert(0x1000, TexUse { write: false, bracket: true });
        present.textures.insert(0x2000, TexUse { write: false, bracket: true });

        let mut compute_writes_shown = Touch::default();
        compute_writes_shown.textures.insert(0x1000, TexUse { write: true, bracket: false });
        let shared = meet(&present, &compute_writes_shown);
        assert!(shared.order);
        assert!(shared.textures);

        let mut compute_writes_other = Touch::default();
        compute_writes_other.textures.insert(0x3000, TexUse { write: true, bracket: false });
        let disjoint = meet(&present, &compute_writes_other);
        assert!(!disjoint.order);
        assert!(!disjoint.textures);
    }
}

fn try_enter_sweep(flag: &std::sync::atomic::AtomicBool) -> Option<SweepGuard<'_>> {
    if flag.swap(true, Ordering::Acquire) {
        None
    } else {
        Some(SweepGuard(flag))
    }
}

struct SweepGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for SweepGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod execute_own_retirement_tests {
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Mutex};
    use std::time::{Duration, Instant};

    use super::*;

    static LOCK: Mutex<()> = Mutex::new(());

    struct StateGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        started: u64,
        finished: u64,
        registering: u64,
        retired_contiguous: u64,
    }

    impl StateGuard {
        fn clear_thread_hooks() {
            ENTER_SUBMIT_GUARD_HOOK.with(|slot| {
                let _ = slot.take();
            });
            RETIRE_ENTRY_HOOK.with(|slot| {
                let _ = slot.take();
            });
            RETIRE_AFTER_ZERO_REG_HOOK.with(|slot| {
                let _ = slot.take();
            });
        }

        fn enter(started: u64, finished: u64) -> Self {
            let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
            Self::clear_thread_hooks();
            let prev_started = STARTED.swap(started, Ordering::SeqCst);
            let prev_finished = FINISHED.swap(finished, Ordering::SeqCst);
            let prev_registering = REGISTERING.swap(0, Ordering::SeqCst);
            let retired_contiguous = {
                let mut win = SUBMIT_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
                let prev = win.retired_contiguous;
                win.retired_contiguous = 0;
                win.retired_out_of_order.clear();
                win.active.clear();
                win.pending_retired.clear();
                win.pending_release.clear();
                prev
            };
            {
                let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
                let mut release = RETIRED_RELEASE.lock().unwrap_or_else(|e| e.into_inner());
                retired.clear();
                release.clear();
                RETIRED_QUEUED.store(0, Ordering::SeqCst);
            }
            Self {
                _lock: lock,
                started: prev_started,
                finished: prev_finished,
                registering: prev_registering,
                retired_contiguous,
            }
        }
    }

    impl Drop for StateGuard {
        fn drop(&mut self) {
            Self::clear_thread_hooks();
            {
                let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
                let mut release = RETIRED_RELEASE.lock().unwrap_or_else(|e| e.into_inner());
                retired.clear();
                release.clear();
                RETIRED_QUEUED.store(0, Ordering::SeqCst);
            }
            {
                let mut win = SUBMIT_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
                win.active.clear();
                win.retired_out_of_order.clear();
                win.pending_retired.clear();
                win.pending_release.clear();
                win.retired_contiguous = self.retired_contiguous;
            }
            REGISTERING.store(self.registering, Ordering::SeqCst);
            STARTED.store(self.started, Ordering::SeqCst);
            FINISHED.store(self.finished, Ordering::SeqCst);
        }
    }

    struct FlagOnDrop(Arc<AtomicBool>);
    impl Drop for FlagOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn wait_for_flag(flag: &AtomicBool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !flag.load(Ordering::SeqCst) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::yield_now();
        }
        true
    }

    #[test]
    fn execute_own_active_guard_defers_retire_until_submission_finishes() {
        let _state = StateGuard::enter(10, 10);

        assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 0);
        let idle = Arc::new(AtomicBool::new(false));
        retire(FlagOnDrop(idle.clone()));
        assert!(idle.load(Ordering::SeqCst));

        let retired = Arc::new(AtomicBool::new(false));
        let retired_release = Arc::new(AtomicBool::new(false));
        let guard = enter_submit_guard();
        assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 1);

        retire(FlagOnDrop(retired.clone()));
        retire_release(64, FlagOnDrop(retired_release.clone()));
        assert!(!retired.load(Ordering::SeqCst));
        assert!(!retired_release.load(Ordering::SeqCst));

        assert_eq!(guard.advance_started(), 11);
        assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 0);

        bury(10);
        assert!(!retired.load(Ordering::SeqCst));
        assert!(!retired_release.load(Ordering::SeqCst));

        FINISHED.store(11, Ordering::SeqCst);
        bury(11);
        assert!(retired.load(Ordering::SeqCst));
        assert!(wait_for_flag(&retired_release));

        let unwound = Arc::new(AtomicBool::new(false));
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = enter_submit_guard();
            assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 1);
            retire(FlagOnDrop(unwound.clone()));
            panic!("simulated unwind before STARTED");
        }));
        assert!(panicked.is_err());
        assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 0);
        assert!(unwound.load(Ordering::SeqCst));
    }

    #[test]
    fn execute_own_active_guard_concurrent_retire_in_pre_started_window() {
        let _state = StateGuard::enter(20, 20);
        let entered_window = Arc::new(Barrier::new(2));
        let retired_queued = Arc::new(Barrier::new(2));
        let retired = Arc::new(AtomicBool::new(false));
        let retired_release = Arc::new(AtomicBool::new(false));

        let submitter = {
            let entered_window = Arc::clone(&entered_window);
            let retired_queued = Arc::clone(&retired_queued);
            std::thread::spawn(move || {
                let guard = enter_submit_guard();
                entered_window.wait();
                retired_queued.wait();
                assert_eq!(guard.advance_started(), 21);
            })
        };

        entered_window.wait();
        assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 1);
        retire(FlagOnDrop(retired.clone()));
        retire_release(128, FlagOnDrop(retired_release.clone()));
        assert!(!retired.load(Ordering::SeqCst));
        assert!(!retired_release.load(Ordering::SeqCst));
        retired_queued.wait();
        submitter.join().unwrap();

        assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 0);
        assert_eq!(STARTED.load(Ordering::SeqCst), 21);

        bury(20);
        assert!(!retired.load(Ordering::SeqCst));
        assert!(!retired_release.load(Ordering::SeqCst));

        FINISHED.store(21, Ordering::SeqCst);
        bury(21);
        assert!(retired.load(Ordering::SeqCst));
        assert!(wait_for_flag(&retired_release));
    }

    #[test]
    fn execute_own_active_guard_covers_multiple_concurrent_submitters_and_barging() {
        let _state = StateGuard::enter(30, 30);
        let both_entered = Arc::new(Barrier::new(3));
        let release_t1 = Arc::new(Barrier::new(2));
        let release_t2 = Arc::new(Barrier::new(2));
        let retired = Arc::new(AtomicBool::new(false));
        let retired_release = Arc::new(AtomicBool::new(false));

        let t1 = {
            let both_entered = Arc::clone(&both_entered);
            let release_t1 = Arc::clone(&release_t1);
            std::thread::spawn(move || {
                let g1 = enter_submit_guard();
                both_entered.wait();
                release_t1.wait();
                assert_eq!(g1.advance_started(), 32);
            })
        };
        let t2 = {
            let both_entered = Arc::clone(&both_entered);
            let release_t2 = Arc::clone(&release_t2);
            std::thread::spawn(move || {
                let g2 = enter_submit_guard();
                both_entered.wait();
                release_t2.wait();
                assert_eq!(g2.advance_started(), 33);
            })
        };

        both_entered.wait();
        assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 2);
        retire(FlagOnDrop(retired.clone()));
        retire_release(128, FlagOnDrop(retired_release.clone()));
        assert!(!retired.load(Ordering::SeqCst));
        assert!(!retired_release.load(Ordering::SeqCst));

        let barger = enter_submit_guard();
        assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 3);
        assert_eq!(barger.advance_started(), 31);
        FINISHED.store(31, Ordering::SeqCst);
        bury(31);
        assert!(!retired.load(Ordering::SeqCst));
        assert!(!retired_release.load(Ordering::SeqCst));

        release_t1.wait();
        t1.join().unwrap();
        assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 1);
        FINISHED.store(32, Ordering::SeqCst);
        bury(32);
        assert!(!retired.load(Ordering::SeqCst));
        assert!(!retired_release.load(Ordering::SeqCst));

        release_t2.wait();
        t2.join().unwrap();
        assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 0);
        assert_eq!(STARTED.load(Ordering::SeqCst), 33);
        bury(32);
        assert!(!retired.load(Ordering::SeqCst));
        assert!(!retired_release.load(Ordering::SeqCst));

        FINISHED.store(33, Ordering::SeqCst);
        bury(33);
        assert!(retired.load(Ordering::SeqCst));
        assert!(wait_for_flag(&retired_release));
    }

    #[test]
    fn execute_own_retire_synchronizes_with_mid_registration_guard_entry() {
        fn check_mid_registration_window(
            base: u64,
            stage: GuardHookStage,
            do_retire: impl FnOnce(FlagOnDrop),
        ) {
            let _state = StateGuard::enter(base, base);
            let guard_paused = Arc::new(Barrier::new(2));
            let retire_entered = Arc::new(Barrier::new(2));
            let guard_ready = Arc::new(Barrier::new(2));
            let before_advance = Arc::new(Barrier::new(2));
            let dropped = Arc::new(AtomicBool::new(false));

            let submitter = {
                let guard_paused = Arc::clone(&guard_paused);
                let retire_entered = Arc::clone(&retire_entered);
                let guard_ready = Arc::clone(&guard_ready);
                let before_advance = Arc::clone(&before_advance);
                std::thread::spawn(move || {
                    ENTER_SUBMIT_GUARD_HOOK.with(|slot| {
                        slot.set(Some((
                            stage,
                            Box::new(move || {
                                assert_eq!(registering_count(), 1);
                                if stage == GuardHookStage::BeforeLock {
                                    assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 0);
                                }
                                guard_paused.wait();
                                retire_entered.wait();
                                for _ in 0..64 {
                                    std::thread::yield_now();
                                }
                            }),
                        )));
                    });
                    let guard = enter_submit_guard();
                    guard_ready.wait();
                    before_advance.wait();
                    assert_eq!(guard.advance_started(), base + 1);
                })
            };

            guard_paused.wait();
            assert!(try_enter_idle_retire_gate().is_none());
            RETIRE_ENTRY_HOOK.with(|slot| {
                slot.set(Some(Box::new(move || {
                    assert!(try_enter_idle_retire_gate().is_none());
                    retire_entered.wait();
                })));
            });

            do_retire(FlagOnDrop(Arc::clone(&dropped)));
            assert!(!dropped.load(Ordering::SeqCst));
            guard_ready.wait();
            assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 1);
            assert_eq!(retired_waiting(), 1);

            before_advance.wait();
            submitter.join().unwrap();

            assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 0);
            assert_eq!(STARTED.load(Ordering::SeqCst), base + 1);
            bury(base);
            assert!(!dropped.load(Ordering::SeqCst));

            FINISHED.store(base + 1, Ordering::SeqCst);
            bury(base + 1);
            assert!(wait_for_flag(&dropped));
            assert_eq!(retired_waiting(), 0);
        }

        for (i, stage) in [
            GuardHookStage::BeforeLock,
            GuardHookStage::AfterLock,
            GuardHookStage::AfterActivePush,
        ]
        .into_iter()
        .enumerate()
        {
            let base = 40 + (i as u64) * 20;
            check_mid_registration_window(base, stage, retire);
            check_mid_registration_window(base + 10, stage, |item| retire_release(128, item));
        }
    }

    #[test]
    fn buffers_that_were_refused_are_not_asked_for_again_until_another_size_comes() {
        let (old, new, other) = ((1920, 1080, 28), (2560, 1440, 28), (2560, 1440, 24));
        assert!(super::resize_again(old, new, None) && !super::resize_again(new, new, None));
        assert!(!super::resize_again(old, new, Some(new)));
        assert!(super::resize_again(old, other, Some(new)));
        assert!(!super::resize_again(old, old, Some(new)));
    }

    #[test]
    fn idle_fast_path_is_genuinely_lock_free_when_mutexes_are_held() {
        let _state = StateGuard::enter(120, 120);
        {
            let gate = try_enter_idle_retire_gate();
            assert!(gate.is_some());
            assert_eq!(retire_gate_depth(), 1);
        }
        assert_eq!(retire_gate_depth(), 0);
        assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 0);

        let all_locked = Arc::new(Barrier::new(2));
        let release_all_locks = Arc::new(Barrier::new(2));

        let holder = {
            let all_locked = Arc::clone(&all_locked);
            let release_all_locks = Arc::clone(&release_all_locks);
            std::thread::spawn(move || {
                let win = SUBMIT_WINDOW.lock().unwrap();
                let retired = RETIRED.lock().unwrap();
                let release = RETIRED_RELEASE.lock().unwrap();
                all_locked.wait();
                release_all_locks.wait();
                drop((release, retired, win));
            })
        };

        all_locked.wait();

        let dropped_retired = Arc::new(AtomicBool::new(false));
        let dropped_release = Arc::new(AtomicBool::new(false));
        retire(FlagOnDrop(Arc::clone(&dropped_retired)));
        retire_release(64, FlagOnDrop(Arc::clone(&dropped_release)));
        assert!(dropped_retired.load(Ordering::SeqCst));
        assert!(dropped_release.load(Ordering::SeqCst));
        assert_eq!(retire_gate_depth(), 0);
        assert_eq!(retired_waiting(), 0);
        {
            let _gate = try_enter_idle_retire_gate().expect("idle gate should enter");
            assert_eq!(retire_gate_depth(), 1);
            assert_eq!(retired_waiting(), 0);
        }
        assert_eq!(retire_gate_depth(), 0);

        release_all_locks.wait();
        holder.join().unwrap();

        STARTED.store(121, Ordering::SeqCst);
        let queued = Arc::new(AtomicBool::new(false));
        retire(FlagOnDrop(Arc::clone(&queued)));
        assert!(!queued.load(Ordering::SeqCst));

        let win_locked = Arc::new(Barrier::new(2));
        let release_win = Arc::new(Barrier::new(2));
        let win_holder = {
            let win_locked = Arc::clone(&win_locked);
            let release_win = Arc::clone(&release_win);
            std::thread::spawn(move || {
                let _win = SUBMIT_WINDOW.lock().unwrap();
                win_locked.wait();
                release_win.wait();
            })
        };
        win_locked.wait();
        assert_eq!(retired_waiting(), 1);
        release_win.wait();
        win_holder.join().unwrap();

        FINISHED.store(121, Ordering::SeqCst);
        bury(121);
        assert!(queued.load(Ordering::SeqCst));
        assert_eq!(retired_waiting(), 0);
    }

    #[test]
    fn concurrent_submit_registration_and_retire_stress_never_drops_early() {
        const MAX_RETIRES: usize = 6000;

        struct DropClearsAlive {
            idx: usize,
            alive: Arc<Vec<AtomicBool>>,
        }
        impl Drop for DropClearsAlive {
            fn drop(&mut self) {
                self.alive[self.idx].store(false, Ordering::SeqCst);
            }
        }

        let _state = StateGuard::enter(200, 200);
        let premature = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(
            (0..=MAX_RETIRES)
                .map(|_| AtomicBool::new(true))
                .collect::<Vec<_>>(),
        );
        let current_slot = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(Barrier::new(4));
        let done = Arc::new(AtomicBool::new(false));
        let completions = Arc::new(Mutex::new((200u64, BTreeSet::<u64>::new())));

        let mut handles = Vec::new();
        for s in 0..2usize {
            let start = Arc::clone(&start);
            let alive = Arc::clone(&alive);
            let current_slot = Arc::clone(&current_slot);
            let premature = Arc::clone(&premature);
            let completions = Arc::clone(&completions);
            handles.push(std::thread::spawn(move || {
                start.wait();
                for step in 0..1200u32 {
                    let early_observed = Arc::new(AtomicUsize::new(MAX_RETIRES));
                    let mode = (step as usize + s) & 3;
                    if mode == 1 || mode == 2 {
                        let stage = if mode == 1 {
                            GuardHookStage::BeforeLock
                        } else {
                            GuardHookStage::AfterLock
                        };
                        let current_slot = Arc::clone(&current_slot);
                        let early_observed = Arc::clone(&early_observed);
                        ENTER_SUBMIT_GUARD_HOOK.with(|slot| {
                            slot.set(Some((
                                stage,
                                Box::new(move || {
                                    early_observed
                                        .store(current_slot.load(Ordering::SeqCst), Ordering::SeqCst);
                                    std::thread::yield_now();
                                }),
                            )));
                        });
                    }

                    let guard = enter_submit_guard();
                    let early_idx = early_observed.load(Ordering::SeqCst);
                    let pre_started_idx = current_slot.load(Ordering::SeqCst);
                    if !alive[early_idx].load(Ordering::SeqCst)
                        || !alive[pre_started_idx].load(Ordering::SeqCst)
                    {
                        premature.store(true, Ordering::SeqCst);
                    }
                    if step & 7 == 0 {
                        std::thread::yield_now();
                    }
                    if !alive[early_idx].load(Ordering::SeqCst)
                        || !alive[pre_started_idx].load(Ordering::SeqCst)
                    {
                        premature.store(true, Ordering::SeqCst);
                    }

                    let number = guard.advance_started();
                    if step & 3 == 0 {
                        std::thread::yield_now();
                    }

                    {
                        let mut comp = completions.lock().unwrap();
                        assert!(FINISHED.load(Ordering::SeqCst) < number);
                        if !alive[early_idx].load(Ordering::SeqCst)
                            || !alive[pre_started_idx].load(Ordering::SeqCst)
                        {
                            premature.store(true, Ordering::SeqCst);
                        }
                        let (settled, pending_set) = &mut *comp;
                        pending_set.insert(number);
                        loop {
                            let next = *settled + 1;
                            if !pending_set.remove(&next) {
                                break;
                            }
                            *settled = next;
                            FINISHED.store(next, Ordering::SeqCst);
                            bury(next);
                        }
                    }

                    if step & 15 == 0 {
                        std::thread::yield_now();
                    }
                }
            }));
        }

        for r in 0..2usize {
            let start = Arc::clone(&start);
            let done = Arc::clone(&done);
            let alive = Arc::clone(&alive);
            let current_slot = Arc::clone(&current_slot);
            handles.push(std::thread::spawn(move || {
                start.wait();
                let mut iter = 0u64;
                loop {
                    let claimed =
                        current_slot.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
                            if cur < MAX_RETIRES && (!done.load(Ordering::Relaxed) || cur < 400) {
                                Some(cur + 1)
                            } else {
                                None
                            }
                        });
                    let Ok(idx) = claimed else {
                        if done.load(Ordering::Relaxed) || current_slot.load(Ordering::Relaxed) >= MAX_RETIRES {
                            break;
                        }
                        std::thread::yield_now();
                        continue;
                    };
                    let item = DropClearsAlive {
                        idx,
                        alive: Arc::clone(&alive),
                    };
                    if (iter + r as u64) & 1 == 0 {
                        retire(item);
                    } else {
                        retire_release(32, item);
                    }
                    if iter & 15 == 0 {
                        let _ = retired_waiting();
                    }
                    iter += 1;
                }
            }));
        }

        for h in handles.drain(..2) {
            h.join().unwrap();
        }
        done.store(true, Ordering::SeqCst);
        for h in handles {
            h.join().unwrap();
        }

        let final_started = STARTED.load(Ordering::SeqCst);
        FINISHED.store(final_started, Ordering::SeqCst);
        bury(final_started);

        let retired_total = current_slot.load(Ordering::SeqCst);
        assert!(retired_total >= 400);
        for flag in alive.iter().take(retired_total) {
            assert!(wait_for_cleared(flag), "retired object remained stranded after final bury");
        }
        assert!(alive[MAX_RETIRES].load(Ordering::SeqCst));

        assert!(
            !premature.load(Ordering::SeqCst),
            "retired object dropped before concurrent submission finished"
        );
        assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 0);
        assert_eq!(registering_count(), 0);
        assert_eq!(retire_gate_depth(), 0);
        assert_eq!(retired_waiting(), 0);
    }

    #[test]
    fn retire_defers_when_submitter_enters_after_zero_registering_observation() {
        fn check_after_zero_reg_race(
            base: u64,
            do_retire: impl FnOnce(FlagOnDrop) + Send + 'static,
        ) {
            let _state = StateGuard::enter(base, base);
            let zero_reg_observed = Arc::new(Barrier::new(2));
            let submitter_registered = Arc::new(Barrier::new(2));
            let before_advance = Arc::new(Barrier::new(2));
            let dropped = Arc::new(AtomicBool::new(false));

            let retirer = {
                let zero_reg_observed = Arc::clone(&zero_reg_observed);
                let submitter_registered = Arc::clone(&submitter_registered);
                let dropped = Arc::clone(&dropped);
                std::thread::spawn(move || {
                    RETIRE_AFTER_ZERO_REG_HOOK.with(|slot| {
                        slot.set(Some(Box::new(move || {
                            assert_eq!(registering_count(), 0);
                            assert_eq!(retire_gate_depth(), 0);
                            zero_reg_observed.wait();
                            submitter_registered.wait();
                        })));
                    });
                    do_retire(FlagOnDrop(dropped));
                })
            };

            zero_reg_observed.wait();

            let submitter = {
                let submitter_registered = Arc::clone(&submitter_registered);
                let before_advance = Arc::clone(&before_advance);
                std::thread::spawn(move || {
                    let guard = enter_submit_guard();
                    assert_eq!(registering_count(), 1);
                    assert_eq!(retire_gate_depth(), 0);
                    submitter_registered.wait();
                    before_advance.wait();
                    assert_eq!(guard.advance_started(), base + 1);
                })
            };

            retirer.join().unwrap();
            assert!(!dropped.load(Ordering::SeqCst));
            assert_eq!(retire_gate_depth(), 0);
            assert_eq!(registering_count(), 1);
            assert_eq!(STARTED.load(Ordering::SeqCst), base);
            assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 1);
            assert_eq!(retired_waiting(), 1);

            before_advance.wait();
            submitter.join().unwrap();

            assert_eq!(STARTED.load(Ordering::SeqCst), base + 1);
            assert_eq!(registering_count(), 0);
            assert_eq!(retire_gate_depth(), 0);
            assert_eq!(SUBMIT_WINDOW.lock().unwrap().active.len(), 0);

            bury(base);
            assert!(!dropped.load(Ordering::SeqCst));
            assert_eq!(retired_waiting(), 1);

            FINISHED.store(base + 1, Ordering::SeqCst);
            bury(base + 1);
            assert!(wait_for_flag(&dropped));
            assert_eq!(retired_waiting(), 0);
        }

        check_after_zero_reg_race(300, retire);
        check_after_zero_reg_race(310, |item| retire_release(128, item));

        fn check_after_zero_reg_completed_submit_race(
            base: u64,
            do_retire: impl FnOnce(FlagOnDrop) + Send + 'static,
        ) {
            let _state = StateGuard::enter(base, base);
            let zero_reg_observed = Arc::new(Barrier::new(2));
            let submit_started = Arc::new(Barrier::new(2));
            let dropped = Arc::new(AtomicBool::new(false));

            let retirer = {
                let zero_reg_observed = Arc::clone(&zero_reg_observed);
                let submit_started = Arc::clone(&submit_started);
                let dropped = Arc::clone(&dropped);
                std::thread::spawn(move || {
                    RETIRE_AFTER_ZERO_REG_HOOK.with(|slot| {
                        slot.set(Some(Box::new(move || {
                            assert_eq!(registering_count(), 0);
                            assert_eq!(retire_gate_depth(), 0);
                            zero_reg_observed.wait();
                            submit_started.wait();
                        })));
                    });
                    do_retire(FlagOnDrop(dropped));
                })
            };

            zero_reg_observed.wait();

            let guard = enter_submit_guard();
            assert_eq!(guard.advance_started(), base + 1);
            assert_eq!(registering_count(), 0);
            assert_eq!(FINISHED.load(Ordering::SeqCst), base);

            submit_started.wait();
            retirer.join().unwrap();

            assert!(!dropped.load(Ordering::SeqCst));
            assert_eq!(retire_gate_depth(), 0);
            assert_eq!(registering_count(), 0);
            assert_eq!(retired_waiting(), 1);

            bury(base);
            assert!(!dropped.load(Ordering::SeqCst));

            FINISHED.store(base + 1, Ordering::SeqCst);
            bury(base + 1);
            assert!(wait_for_flag(&dropped));
            assert_eq!(retired_waiting(), 0);
        }

        check_after_zero_reg_completed_submit_race(312, retire);
        check_after_zero_reg_completed_submit_race(316, |item| retire_release(128, item));
    }

    #[test]
    fn submitter_honors_retire_gate_until_idle_drop_completes() {
        struct PauseInDrop {
            in_drop: Arc<Barrier>,
            release_drop: Arc<Barrier>,
            drop_done: Arc<AtomicBool>,
        }

        impl Drop for PauseInDrop {
            fn drop(&mut self) {
                assert_eq!(retire_gate_depth(), 1);
                self.in_drop.wait();
                self.release_drop.wait();
                self.drop_done.store(true, Ordering::SeqCst);
            }
        }

        fn check_gate_blocks_submitter(
            base: u64,
            do_retire: impl FnOnce(PauseInDrop) + Send + 'static,
        ) {
            let _state = StateGuard::enter(base, base);
            let in_drop = Arc::new(Barrier::new(2));
            let release_drop = Arc::new(Barrier::new(2));
            let blocked_on_gate = Arc::new(AtomicBool::new(false));
            let drop_done = Arc::new(AtomicBool::new(false));
            let submit_entered = Arc::new(AtomicBool::new(false));

            let retirer = {
                let in_drop = Arc::clone(&in_drop);
                let release_drop = Arc::clone(&release_drop);
                let drop_done = Arc::clone(&drop_done);
                std::thread::spawn(move || {
                    do_retire(PauseInDrop {
                        in_drop,
                        release_drop,
                        drop_done,
                    });
                })
            };

            in_drop.wait();
            assert_eq!(retire_gate_depth(), 1);
            assert!(!drop_done.load(Ordering::SeqCst));

            let submitter = {
                let blocked_on_gate = Arc::clone(&blocked_on_gate);
                let drop_done = Arc::clone(&drop_done);
                let submit_entered = Arc::clone(&submit_entered);
                std::thread::spawn(move || {
                    ENTER_SUBMIT_GUARD_HOOK.with(|slot| {
                        slot.set(Some((
                            GuardHookStage::BlockedOnRetireGate,
                            Box::new(move || {
                                blocked_on_gate.store(true, Ordering::SeqCst);
                            }),
                        )));
                    });
                    let guard = enter_submit_guard();
                    let saw_drop_done = drop_done.load(Ordering::SeqCst);
                    submit_entered.store(true, Ordering::SeqCst);
                    assert!(
                        saw_drop_done,
                        "enter_submit_guard returned before idle drop completed"
                    );
                    assert_eq!(retire_gate_depth(), 0);
                    assert_eq!(guard.advance_started(), base + 1);
                })
            };

            let deadline = Instant::now() + Duration::from_secs(2);
            while !blocked_on_gate.load(Ordering::SeqCst)
                && !submit_entered.load(Ordering::SeqCst)
            {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for submitter to reach retire gate"
                );
                std::thread::yield_now();
            }
            for _ in 0..128 {
                std::thread::yield_now();
            }
            let saw_blocked = blocked_on_gate.load(Ordering::SeqCst);
            let entered_early = submit_entered.load(Ordering::SeqCst);
            let drop_finished_early = drop_done.load(Ordering::SeqCst);
            let mid_reg_count = registering_count();
            let mid_gate_depth = retire_gate_depth();

            release_drop.wait();
            retirer.join().unwrap();
            submitter.join().unwrap();

            assert!(saw_blocked, "submitter did not observe active retire gate");
            assert!(!entered_early, "submitter entered while retire gate was held");
            assert!(!drop_finished_early);
            assert_eq!(mid_reg_count, 0);
            assert_eq!(mid_gate_depth, 1);

            assert!(drop_done.load(Ordering::SeqCst));
            assert!(submit_entered.load(Ordering::SeqCst));
            assert_eq!(STARTED.load(Ordering::SeqCst), base + 1);
            assert_eq!(registering_count(), 0);
            assert_eq!(retire_gate_depth(), 0);

            FINISHED.store(base + 1, Ordering::SeqCst);
            bury(base + 1);
            assert_eq!(retired_waiting(), 0);
        }

        check_gate_blocks_submitter(320, retire);
        check_gate_blocks_submitter(330, |item| retire_release(128, item));
    }

    #[test]
    fn reentrant_idle_retire_inside_drop_does_not_deadlock() {
        struct Leaf {
            expected_depth: usize,
            dropped: Arc<AtomicBool>,
        }

        impl Drop for Leaf {
            fn drop(&mut self) {
                assert_eq!(retire_gate_depth(), self.expected_depth);
                self.dropped.store(true, Ordering::SeqCst);
            }
        }

        struct InnerRetiresLeaf {
            inner_dropped: Arc<AtomicBool>,
            leaf_dropped: Arc<AtomicBool>,
        }

        impl Drop for InnerRetiresLeaf {
            fn drop(&mut self) {
                assert_eq!(retire_gate_depth(), 2);
                retire(Leaf {
                    expected_depth: 3,
                    dropped: Arc::clone(&self.leaf_dropped),
                });
                assert!(self.leaf_dropped.load(Ordering::SeqCst));
                assert_eq!(retire_gate_depth(), 2);
                self.inner_dropped.store(true, Ordering::SeqCst);
            }
        }

        struct OuterRetiresInner {
            outer_dropped: Arc<AtomicBool>,
            inner_dropped: Arc<AtomicBool>,
            leaf_dropped: Arc<AtomicBool>,
            release_leaf_dropped: Arc<AtomicBool>,
        }

        impl Drop for OuterRetiresInner {
            fn drop(&mut self) {
                assert_eq!(retire_gate_depth(), 1);
                retire(InnerRetiresLeaf {
                    inner_dropped: Arc::clone(&self.inner_dropped),
                    leaf_dropped: Arc::clone(&self.leaf_dropped),
                });
                assert!(self.inner_dropped.load(Ordering::SeqCst));
                assert_eq!(retire_gate_depth(), 1);

                retire_release(
                    64,
                    Leaf {
                        expected_depth: 2,
                        dropped: Arc::clone(&self.release_leaf_dropped),
                    },
                );
                assert!(self.release_leaf_dropped.load(Ordering::SeqCst));
                assert_eq!(retire_gate_depth(), 1);
                self.outer_dropped.store(true, Ordering::SeqCst);
            }
        }

        let _state = StateGuard::enter(340, 340);
        let all_locked = Arc::new(Barrier::new(2));
        let release_all_locks = Arc::new(Barrier::new(2));
        let holder = {
            let all_locked = Arc::clone(&all_locked);
            let release_all_locks = Arc::clone(&release_all_locks);
            std::thread::spawn(move || {
                let win = SUBMIT_WINDOW.lock().unwrap();
                let retired = RETIRED.lock().unwrap();
                let release = RETIRED_RELEASE.lock().unwrap();
                all_locked.wait();
                release_all_locks.wait();
                drop((release, retired, win));
            })
        };
        all_locked.wait();

        let outer_dropped = Arc::new(AtomicBool::new(false));
        let inner_dropped = Arc::new(AtomicBool::new(false));
        let leaf_dropped = Arc::new(AtomicBool::new(false));
        let release_leaf_dropped = Arc::new(AtomicBool::new(false));

        retire(OuterRetiresInner {
            outer_dropped: Arc::clone(&outer_dropped),
            inner_dropped: Arc::clone(&inner_dropped),
            leaf_dropped: Arc::clone(&leaf_dropped),
            release_leaf_dropped: Arc::clone(&release_leaf_dropped),
        });

        assert!(outer_dropped.load(Ordering::SeqCst));
        assert!(inner_dropped.load(Ordering::SeqCst));
        assert!(leaf_dropped.load(Ordering::SeqCst));
        assert!(release_leaf_dropped.load(Ordering::SeqCst));
        assert_eq!(retire_gate_depth(), 0);
        assert_eq!(registering_count(), 0);
        assert_eq!(retired_waiting(), 0);

        release_all_locks.wait();
        holder.join().unwrap();

        struct PanicInDrop;
        impl Drop for PanicInDrop {
            fn drop(&mut self) {
                assert_eq!(retire_gate_depth(), 1);
                panic!("simulated panic in idle drop");
            }
        }
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            retire(PanicInDrop);
        }));
        assert!(unwound.is_err());
        assert_eq!(retire_gate_depth(), 0);

        let guard = enter_submit_guard();
        assert_eq!(guard.advance_started(), 341);
        FINISHED.store(341, Ordering::SeqCst);
        bury(341);
        assert_eq!(retire_gate_depth(), 0);
        assert_eq!(registering_count(), 0);
    }

    fn wait_for_cleared(flag: &AtomicBool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while flag.load(Ordering::SeqCst) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::yield_now();
        }
        true
    }

    #[test]
    fn execute_own_texture_chain_and_sweep_cadence() {
        let shown_key = 0x1000usize;
        let empty_over: [usize; 0] = [];
        let single: Vec<usize> = std::iter::once(shown_key)
            .chain(empty_over.iter().copied())
            .collect();
        assert_eq!(single, vec![0x1000]);

        let multi_over = [0x2000usize, 0x3000usize];
        let chained: Vec<usize> = std::iter::once(shown_key)
            .chain(multi_over.iter().copied())
            .collect();
        assert_eq!(chained, vec![0x1000, 0x2000, 0x3000]);

        assert!(should_sweep_before_submit(false, 100, 100));
        assert!(!should_sweep_before_submit(true, 100 + SWEEP_SETTLE_MS, 100));
        assert!(should_sweep_before_submit(true, 100 + SWEEP_SETTLE_MS + 1, 100));
    }

    #[test]
    fn sweep_guard_rejects_concurrent_reentry_and_unwinds_cleanly() {
        let flag = AtomicBool::new(false);
        {
            let first = try_enter_sweep(&flag);
            assert!(first.is_some());
            assert!(flag.load(Ordering::Acquire));
            assert!(try_enter_sweep(&flag).is_none());
        }
        assert!(!flag.load(Ordering::Acquire));

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = try_enter_sweep(&flag).expect("flag should be free");
            panic!("simulated panic in sweep");
        }));
        assert!(panicked.is_err());
        assert!(!flag.load(Ordering::Acquire));
        assert!(try_enter_sweep(&flag).is_some());
    }

    #[test]
    #[ignore = "manual release benchmark"]
    fn benchmark_submit_lock_narrowing() {
        use std::hint::black_box;
        use std::sync::{Barrier, Mutex};
        use std::time::{Duration, Instant};

        fn percentiles_us(samples: &mut [u64]) -> (f64, f64, f64) {
            samples.sort_unstable();
            let pick = |pct: usize| -> f64 {
                let idx = (samples.len() - 1) * pct / 100;
                samples[idx] as f64 / 1000.0
            };
            (pick(50), pick(95), pick(99))
        }

        const ROUNDS: usize = 120;
        let mut old_samples = Vec::with_capacity(ROUNDS);
        let mut new_samples = Vec::with_capacity(ROUNDS);
        let mut skipped_reentries = 0usize;

        for _ in 0..ROUNDS {
            let submitted = Arc::new(Mutex::new(0usize));
            let entered = Arc::new(Barrier::new(2));
            let sweeper = {
                let submitted = Arc::clone(&submitted);
                let entered = Arc::clone(&entered);
                std::thread::spawn(move || {
                    let _g = submitted.lock().unwrap();
                    entered.wait();
                    std::thread::sleep(Duration::from_micros(200));
                })
            };
            entered.wait();
            let t0 = Instant::now();
            let mut s = submitted.lock().unwrap();
            *s += 1;
            black_box(*s);
            drop(s);
            old_samples.push(t0.elapsed().as_nanos() as u64);
            sweeper.join().unwrap();
        }

        for _ in 0..ROUNDS {
            let submitted = Arc::new(Mutex::new(0usize));
            let sweeping = Arc::new(AtomicBool::new(false));
            let entered = Arc::new(Barrier::new(2));
            let done = Arc::new(Barrier::new(2));
            let sweeper = {
                let sweeping = Arc::clone(&sweeping);
                let entered = Arc::clone(&entered);
                let done = Arc::clone(&done);
                std::thread::spawn(move || {
                    let _guard = try_enter_sweep(&sweeping).expect("sweep flag free");
                    entered.wait();
                    std::thread::sleep(Duration::from_micros(200));
                    done.wait();
                })
            };
            entered.wait();
            if try_enter_sweep(&sweeping).is_none() {
                skipped_reentries += 1;
            }
            let t0 = Instant::now();
            let mut s = submitted.lock().unwrap();
            *s += 1;
            black_box(*s);
            drop(s);
            new_samples.push(t0.elapsed().as_nanos() as u64);
            done.wait();
            sweeper.join().unwrap();
        }

        let (op50, op95, op99) = percentiles_us(&mut old_samples);
        let (np50, np95, np99) = percentiles_us(&mut new_samples);
        println!(
            "synthetic_ab_submit_lock_narrowing ({ROUNDS} rounds, 200us simulated sweep): \
             old_hold_lock p50={op50:.2}us p95={op95:.2}us p99={op99:.2}us allocs=0 bytes=0 | \
             new_outside_lock p50={np50:.2}us p95={np95:.2}us p99={np99:.2}us allocs=0 bytes=0 skipped_reentries={skipped_reentries}"
        );
    }

    #[test]
    fn stamp_ready_retirements_drops_immediately_when_finished_already_caught_up() {
        let _state = StateGuard::enter(80, 80);
        let dropped_retired = Arc::new(AtomicBool::new(false));
        let dropped_release = Arc::new(AtomicBool::new(false));

        stamp_ready_retirements(
            80,
            vec![Retired(Box::new(FlagOnDrop(Arc::clone(&dropped_retired))))],
            vec![(0, 64, Box::new(FlagOnDrop(Arc::clone(&dropped_release))))],
        );

        assert!(dropped_retired.load(Ordering::SeqCst));
        assert!(dropped_release.load(Ordering::SeqCst));
        assert_eq!(retired_waiting(), 0);
    }
}

impl crate::present_queue::Graphics for Host {
    fn signal(&self, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
        self.with_queue(crate::queues::GRAPHICS, |queue| unsafe { queue.Signal(fence, value) })
    }

    fn wait(&self, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
        self.with_queue(crate::queues::GRAPHICS, |queue| unsafe { queue.Wait(fence, value) })
    }
}

impl Host {
    fn presents_ran(&self, why: &str) -> bool {
        let generated = crate::dlssfg::before_resize(self);
        let own = crate::present_queue::get().is_none_or(|own| own.idle());
        if !(generated && own) {
            tracing::warn!(
                why,
                generated,
                own,
                "swap chain: work that names its buffers has not run yet; it is left as it is and nothing is shown at this present"
            );
        }
        generated && own
    }

    pub(crate) fn present(
        &self,
        shown: &crate::resource::HostTexture,
        over: &[std::sync::Arc<crate::resource::HostTexture>],
        frame: u64,
    ) -> Option<bool> {
        let _zone = leila_tracy::zone!("present: copy and Present");
        let texture = &shown.texture;
        let desc = unsafe { texture.GetDesc() };
        let Some(format) = swap_format(desc.Format) else {
            tracing::warn!(format = desc.Format.0, "present: a picture of this format cannot be presented");
            return None;
        };
        let over: Vec<(&crate::resource::HostTexture, DXGI_FORMAT, u32, u32)> = over
            .iter()
            .filter_map(|plane| {
                let of = unsafe { plane.texture.GetDesc() };
                let Some(viewed) = swap_format(of.Format) else {
                    static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !ONCE.swap(true, Ordering::Relaxed) {
                        tracing::warn!(format = of.Format.0, "present: a plane of this format is not shown (said once)");
                    }
                    return None;
                };
                Some((&**plane, viewed, of.Width as u32, of.Height))
            })
            .collect();
        let own = (desc.Width as u32, desc.Height);
        let (width, height) = crate::output_mode::for_planes(own, over.iter().map(|p| (p.2, p.3)));
        if leila_core::NATIVE_OUTPUT.get() == Some(&own) {
            static FIRST: std::sync::Once = std::sync::Once::new();
            FIRST.call_once(|| println!("resolution     title presented a {}x{} primary plane", own.0, own.1));
        }
        let whole = own == (width, height)
            && !crate::planes::exposure_active()
            && crate::planes::aspect_viewport([width, height]).is_none();
        if !over.is_empty() {
            static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !ONCE.swap(true, Ordering::Relaxed) {
                tracing::debug!(
                    first = ?own,
                    over = ?over.iter().map(|plane| (plane.2, plane.3)).collect::<Vec<_>>(),
                    picture = ?(width, height),
                    frame,
                    "present: the title presents more than one plane; the later ones are blended over the first"
                );
            }
        }
        let mut presenter = self.presenter.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = presenter.as_ref()
            && !window_alive(p.hwnd)
        {
            tracing::warn!(
                hwnd = format_args!("{:p}", p.hwnd.0),
                frame,
                "swap chain: its window was destroyed; making it again for the title's current window"
            );
            settle_now(WHY_SYNC);
            invalidate_target_views();
            if !self.presents_ran("its window was destroyed") {
                return None;
            }
            crate::slfg::resizing();
            crate::xefg::closing(self);
            SHOWN_IN.store(0, Ordering::Release);
            crate::present_latency::swap_chain_gone();
            *presenter = None;
        }
        if presenter.is_some() && crate::xefg::another_swap_chain(format) {
            settle_now(WHY_SYNC);
            invalidate_target_views();
            if !self.presents_ran("frame generation needs another one") || !self.drain_graphics() {
                return None;
            }
            crate::xefg::closing(self);
            crate::present_latency::swap_chain_gone();
            *presenter = None;
        }
        if presenter.is_none() {
            *presenter = match self.presenter(width, height, format) {
                Ok(p) => Some(p),
                Err(e) => {
                    tracing::warn!(error = %e, "swap chain: not made");
                    return None;
                }
            };
        }
        let p = presenter.as_mut()?;
        let asked = (width, height, format);
        if resize_again((p.width, p.height, p.format), asked, p.refused.filter(|_| crate::xefg::stuck())) {
            settle_now(WHY_SYNC);
            invalidate_target_views();
            if !self.presents_ran("its buffers are of another size or format") {
                return None;
            }
            crate::slfg::resizing();
            crate::xefg::resizing(self);
            let resized = unsafe {
                p.swap_chain
                    .ResizeBuffers(buffers(), width, height, format, swap_chain_flags())
            };
            match resized {
                Ok(()) => {
                    (p.width, p.height, p.format) = asked;
                    p.refused = None;
                    p.prev_present_flown = 0;
                    OUTPUT_SIZE.store(
                        u64::from(width) << 32 | u64::from(height),
                        Ordering::Relaxed,
                    );
                    crate::hdr::apply_swap_chain(&p.swap_chain, format);
                    tracing::info!(
                        width,
                        height,
                        format = format.0,
                        frame,
                        "swap chain: buffers made again for another size or format"
                    );
                    self.log_video_memory("right after the swap chain's buffers were made again");
                }
                Err(e) => {
                    tracing::warn!(error = %e, width, height, "swap chain: not resized");
                    if !crate::xefg::live() {
                        return None;
                    }
                    if !crate::xefg::stuck() {
                        crate::xefg::closing(self);
                        crate::present_latency::swap_chain_gone();
                        *presenter = None;
                        return None;
                    }
                    p.refused = Some(asked);
                }
            }
        }
        let viewed = format;
        let (width, height, format) = (p.width, p.height, p.format);
        let whole = whole && asked == (width, height, format);
        let read_now = crate::capture::wanted(frame) || crate::capture::listed(frame) || crate::photo::waiting();
        let laid: Vec<crate::dlssfg::Over> = over.iter().map(|plane| (plane.0, plane.1)).collect();
        let streamline = crate::slfg::live();
        let intel = crate::xefg::live();
        let own_queue = if intel { None } else { crate::present_queue::get() };
        crate::latewarp::report();
        let mut warp_frame = crate::frame_warp::take();
        if !streamline
            && !intel
            && crate::dlssfg::present(self, &p.swap_chain, shown, &laid, [own.0, own.1], [width, height], format, read_now, warp_frame.as_mut())
        {
            if crate::rrraw::armed() {
                self.send_at_present(&mut p.ahead, &p.copy, crate::rrraw::present);
            }
            p.meter.frame(p.hwnd);
            return Some(false);
        }
        let mut own_touch = OwnTouch::default();
        if let Some(frame) = warp_frame.as_ref() {
            if let Some(depth) = &frame.depth {
                depth.touch_read(&mut own_touch);
            }
            if let Some(hudless) = &frame.hudless {
                own_touch.private_read(hudless);
            }
        }
        unsafe {
            let index = p.swap_chain.GetCurrentBackBufferIndex();
            let Ok(buffer) = p.swap_chain.GetBuffer::<ID3D12Resource>(index) else {
                return None;
            };
            let staged = match own_queue {
                Some(own) => {
                    if !own.before_copy(self) {
                        return None;
                    }
                    Some(own.staging(&self.device, &buffer)?)
                }
                None => None,
            };
            let back = staged.clone().unwrap_or_else(|| buffer.clone());
            let mut air = 0;
            let slot = if late() && !read_now {
                let finished = FINISHED.load(Ordering::Acquire);
                air = p.ahead.iter().filter(|(_, flown)| *flown > finished).count() as u64;
                self.landed_list(&mut p.ahead, finished)
            } else {
                None
            };
            let copy = match slot {
                Some(i) => &p.ahead[i].0,
                None => &p.copy,
            };
            copy.reset();
            let list = &copy.list;
            crate::cardzones::layer(list, false, "layer: the present's copy");
            let warp = warp_frame.as_ref()
                .filter(|_| !read_now && !streamline && crate::planes::warp_readable(&desc, format))
                .and_then(|frame| {
                    let (pose, mut draw, nvidia) = frame.prepare(&self.device, format, 1.0)?;
                    if !nvidia { draw.keep_hud(frame.hudless.as_ref(), None); }
                    Some((frame, pose, draw, nvidia))
                });
            let whole = whole && warp.is_none();
            let reads = if whole { crate::barriers::ACCESS_COPY_SOURCE } else { crate::barriers::ACCESS_SHADER_RESOURCE };
            let (mut read, mut unread) = crate::barriers::bracket(shown, reads);
            for plane in &over {
                let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_SHADER_RESOURCE);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            let drawn = !whole || !over.is_empty();
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                list.ResourceBarrier(&[transition(&back, *state, next)]);
                *state = next;
            };
            if whole {
                to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                list.CopyResource(&back, texture);
            }
            let mut latewarp = None;
            if drawn {
                to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                if !whole {
                    let mut picture = texture;
                    if let Some((frame, pose, _, true)) = &warp {
                        latewarp = frame.depth.as_ref().and_then(|depth| crate::latewarp::record(
                            self, list, depth, pose, crate::latewarp::Picture {
                                colour: texture, format, rest: None, present_queue: false,
                                separate_hud: !over.is_empty(), hudless: frame.hudless.as_ref(),
                            },
                        ));
                        if let Some(output) = latewarp.as_ref().and_then(crate::latewarp::Evaluation::output) {
                            picture = output;
                        }
                    }
                    crate::planes::record(self, list, &back, [width, height], format, picture, viewed, false, warp.as_ref().map(|(_, _, draw, _)| draw));
                }
                for plane in &over {
                    crate::planes::record(self, list, &back, [width, height], format, &plane.0.texture, plane.1, true, None);
                }
            }
            if let Some((_, _, draw, nvidia)) = warp {
                copy.hold(Box::new(draw));
                if !nvidia { crate::frame_warp::drawn(false); }
            }
            if let Some(mut run) = latewarp {
                run.touch(&mut own_touch);
                run.sent(false);
                copy.hold(Box::new(run));
            }
            let photo = if read_now { crate::photo::take() } else { None };
            let capture = (crate::capture::wanted(frame) || photo.is_some())
                .then(|| {
                    if drawn {
                        to(&mut state, D3D12_RESOURCE_STATE_COPY_SOURCE);
                        crate::capture::read_back(&self.device, list, &back)
                    } else {
                        crate::capture::read_back(&self.device, list, texture)
                    }
                })
                .flatten();
            let overlay_shown = crate::overlay::shown();
            let (to_overlay, to_present) = present_back_end_transitions(state, overlay_shown);
            if let Some((before, after)) = to_overlay {
                debug_assert_eq!(before, state);
                list.ResourceBarrier(&[transition(&back, before, after)]);
            }
            let overlay =
                if overlay_shown { crate::overlay::record(self, list, &back, format, width, height) } else { None };
            #[cfg(feature = "diagnostics")]
            let probe = if slot.is_some() { None } else { crate::capture::probe(&self.device, list, texture) };
            #[cfg(feature = "diagnostics")]
            let rows = crate::passrec::rows(list, texture, frame);
            crate::barriers::record_textures(list, &unread);
            if let Some((before, after)) = to_present {
                list.ResourceBarrier(&[transition(&back, before, after)]);
            }
            crate::cardzones::layer_close(list);
            crate::rrraw::present(&copy);
            copy.close();
            let flown = match slot {
                Some(i) => {
                    let textures = std::iter::once(std::ptr::from_ref(shown) as usize)
                        .chain(over.iter().map(|plane| std::ptr::from_ref(plane.0) as usize));
                    let flown = self.execute_own(copy, textures, &own_touch);
                    p.ahead[i].1 = flown;
                    flown
                }
                None => {
                    self.execute(&[copy]);
                    0
                }
            };
            #[cfg(feature = "diagnostics")]
            crate::passrec::rows_sent(rows, flown);
            if let Some(panel) = overlay {
                retire(panel);
            }
            if let Some((buffer, footprint)) = capture {
                if crate::capture::wanted(frame) {
                    crate::capture::save_read_back(frame, &buffer, &footprint);
                }
                if let Some(path) = photo {
                    crate::photo::save(path, &buffer, &footprint);
                }
            }
            {
                let excluded = streamline || intel || own_queue.is_some();
                let (wait_for, next_prev) = crate::present_pace::step(
                    crate::present_pace::enabled(),
                    excluded,
                    flown,
                    p.prev_present_flown,
                );
                if wait_for != 0 {
                    relay_wait(WHY_PRESENT, |_| FINISHED.load(Ordering::Acquire) >= wait_for);
                }
                p.prev_present_flown = next_prev;
                let _zone = leila_tracy::zone!("swap chain Present");
                let called = std::time::Instant::now();
                if streamline {
                    crate::slfg::before_present(crate::reflex::presenting(), [width, height]);
                }
                if intel {
                    crate::xefg::before_present(self, crate::reflex::presenting(), [width, height]);
                }
                let turn = own_queue.map(|own| own.present());
                if let (Some(turn), Some(staging)) = (&turn, &staged) {
                    turn.copy_to_back(&self.device, self, &buffer, staging);
                }
                let result = match &turn {
                    Some(_) => p.swap_chain.Present(0, present_flags()),
                    None => self.present_swap_chain(&p.swap_chain),
                };
                presented(result);
                if let Some(turn) = turn {
                    turn.presented();
                }
                if streamline {
                    crate::slfg::after_present();
                }
                if intel {
                    crate::xefg::after_present(result == windows::Win32::Foundation::DXGI_STATUS_OCCLUDED);
                }
                if flown != 0 {
                    present_ahead(flown, air, called.elapsed());
                }
            }
            p.meter.frame(p.hwnd);
            #[cfg(feature = "diagnostics")]
            return Some(probe.is_some_and(|b| crate::capture::black(&b)));
            #[cfg(not(feature = "diagnostics"))]
            Some(false)
        }
    }

    fn landed_list(&self, ahead: &mut Vec<(HostList, u64)>, finished: u64) -> Option<usize> {
        ahead.iter().position(|(_, flown)| *flown <= finished).or_else(|| {
            let list = self.new_list().ok()?;
            list.close();
            ahead.push((list, 0));
            Some(ahead.len() - 1)
        })
    }

    pub(crate) fn send_at_present(&self, ahead: &mut Vec<(HostList, u64)>, copy: &HostList, record: impl FnOnce(&HostList)) {
        let slot = if late() { self.landed_list(ahead, FINISHED.load(Ordering::Acquire)) } else { None };
        let list = slot.map_or(copy, |i| &ahead[i].0);
        list.reset();
        record(list);
        list.close();
        match slot {
            Some(i) => {
                let flown = self.execute_own(list, std::iter::empty(), &OwnTouch::default());
                ahead[i].1 = flown;
            }
            None => self.execute(&[list]),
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
        let kept = match crate::xefg::close(self, hwnd) {
            crate::xefg::Closed::Gone => None,
            crate::xefg::Closed::NotYet => return Err(windows::core::HRESULT(0x8000_000A_u32 as i32).into()),
            crate::xefg::Closed::Kept(swap_chain) => Some(swap_chain),
        };
        self.log_video_memory("right before the swap chain is made");
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let mut tearing = windows::core::BOOL(0);
            let asked = factory.cast::<IDXGIFactory5>().and_then(|f| {
                f.CheckFeatureSupport(
                    DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                    std::ptr::from_mut(&mut tearing).cast(),
                    std::mem::size_of::<windows::core::BOOL>() as u32,
                )
            });
            let no_tearing = std::env::var("LEILA_NO_TEARING")
                .ok()
                .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"));
            let oversized = {
                use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
                #[link(name = "user32")]
                unsafe extern "system" {
                    fn SetThreadDpiAwarenessContext(context: isize) -> isize;
                }
                const PER_MONITOR: isize = -4;
                let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let was = SetThreadDpiAwarenessContext(PER_MONITOR);
                let known = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool();
                if was != 0 {
                    SetThreadDpiAwarenessContext(was);
                }
                if known {
                    let mw = (mi.rcMonitor.right - mi.rcMonitor.left).max(0) as u32;
                    let mh = (mi.rcMonitor.bottom - mi.rcMonitor.top).max(0) as u32;
                    tracing::info!(
                        "swap chain {width}x{height} on a {mw}x{mh} monitor{}",
                        if width > mw || height > mh {
                            " (larger than the monitor: scaled down to show)"
                        } else {
                            ""
                        }
                    );
                    width > mw || height > mh
                } else {
                    false
                }
            };
            OVERSIZED_SWAPCHAIN.store(oversized, Ordering::Relaxed);
            PRESENT_WINDOW.store(hwnd.0 as isize, Ordering::Relaxed);
            OUTPUT_SIZE.store(
                u64::from(width) << 32 | u64::from(height),
                Ordering::Relaxed,
            );
            TEARING.store(
                !no_tearing && !oversized && asked.is_ok() && tearing.as_bool(),
                Ordering::Relaxed,
            );
            let (mut width, mut height, mut format) = (width, height, format);
            if let Some(kept) = &kept {
                let of = kept.GetDesc1()?;
                (width, height, format) = (of.Width, of.Height, of.Format);
                TEARING.store(of.Flags & DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32 != 0, Ordering::Relaxed);
            }
            let intel = if kept.is_none() { crate::xefg::open(self, format) } else { None };
            let opened = intel.is_some();
            crate::present_latency::decide();
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: buffers(),
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: swap_chain_flags().0 as u32,
                ..Default::default()
            };
            let proxied = crate::slfg::swap_chain_factory(&factory).map(|(proxy, queue)| {
                proxy.CreateSwapChainForHwnd(&queue, hwnd, &desc, None, None).and_then(|s| s.cast::<IDXGISwapChain3>())
            });
            let intel = intel.and_then(|opening| {
                opening.make(self, hwnd, &desc, &self.queues[crate::queues::GRAPHICS], &factory)
            });
            if opened && intel.is_none() {
                crate::present_latency::decide();
            }
            let desc = DXGI_SWAP_CHAIN_DESC1 { BufferCount: buffers(), Flags: swap_chain_flags().0 as u32, ..desc };
            let swap_chain = match (kept.or(intel), proxied) {
                (Some(swap_chain), _) => swap_chain,
                (None, Some(Ok(swap_chain))) => {
                    crate::slfg::swap_chain_made(true, None);
                    swap_chain
                }
                (None, Some(Err(e))) => {
                    crate::slfg::swap_chain_made(false, Some(&e));
                    factory
                        .CreateSwapChainForHwnd(&self.queues[crate::queues::GRAPHICS], hwnd, &desc, None, None)?
                        .cast::<IDXGISwapChain3>()?
                }
                (None, None) => {
                    let queue = crate::present_queue::make(&self.device)
                        .map_or(&self.queues[crate::queues::GRAPHICS], |own| own.queue());
                    factory.CreateSwapChainForHwnd(queue, hwnd, &desc, None, None)?.cast::<IDXGISwapChain3>()?
                }
            };
            crate::xefg::another_made();
            crate::present_latency::swap_chain_made(&swap_chain);
            crate::hdr::apply_swap_chain(&swap_chain, format);
            let associated = swap_chain
                .GetParent::<IDXGIFactory1>()
                .and_then(|parent| parent.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER));
            if let Err(e) = associated {
                tracing::warn!(error = %e, "window: DXGI still handles Alt+Enter (its full-screen state shows nothing)");
            }
            SHOWN_IN.store(hwnd.0 as usize, Ordering::Release);
            let display_mode = std::env::var("LEILA_DISPLAY_MODE")
                .or_else(|_| std::env::var("DARNER_DISPLAY_MODE"))
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            static SENT_FOR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let first = SENT_FOR.swap(hwnd.0 as usize, Ordering::Relaxed) != hwnd.0 as usize;
            match display_mode.as_str() {
                "borderless" | "borderless-fullscreen" | "borderless_fullscreen" | "fullscreen" | "exclusive" if first => {
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        Some(hwnd),
                        WM_APP_BORDERLESS,
                        windows::Win32::Foundation::WPARAM(0),
                        windows::Win32::Foundation::LPARAM(0),
                    );
                    tracing::info!(
                        mode = %display_mode,
                        "display mode: borderless fullscreen queued on window thread"
                    );
                }
                _ => {}
            }
            let copy = self.new_list()?;
            copy.close();
            tracing::info!(
                width,
                height,
                format = format.0,
                tearing = TEARING.load(Ordering::Relaxed),
                "swap chain: presenting to a window"
            );
            self.log_video_memory("right after the swap chain is made");
            Ok(Presenter {
                swap_chain,
                width,
                height,
                format,
                copy,
                ahead: Vec::new(),
                prev_present_flown: 0,
                refused: None,
                hwnd,
                meter: Meter::new(),
            })
        }
    }
}

fn window_alive(hwnd: HWND) -> bool {
    unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

fn nonempty_client_area(rc: &RECT) -> bool {
    rc.right > rc.left && rc.bottom > rc.top
}

static TITLE_WINDOWS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

pub fn title_window_made(hwnd: *mut std::ffi::c_void) {
    use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongPtrW, WS_CHILD};
    if unsafe { GetWindowLongPtrW(HWND(hwnd), GWL_STYLE) } & WS_CHILD.0 as isize != 0 {
        return;
    }
    let mut windows = TITLE_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    windows.retain(|&w| w != hwnd as usize && window_alive(HWND(w as *mut _)));
    windows.push(hwnd as usize);
}

fn first_shown(windows: &[usize], shows: impl Fn(HWND) -> bool) -> Option<HWND> {
    windows.iter().map(|&w| HWND(w as *mut _)).find(|&w| shows(w))
}

fn can_show(hwnd: HWND) -> bool {
    let mut client = RECT::default();
    unsafe {
        IsWindowVisible(hwnd).as_bool()
            && GetClientRect(hwnd, &mut client).is_ok()
            && nonempty_client_area(&client)
    }
}

const LEAST_OTHER_WINDOW: (i32, i32) = (320, 200);

fn may_be_the_games(ex_style: u32, width: i32, height: i32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT};
    ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0) == 0
        && width >= LEAST_OTHER_WINDOW.0
        && height >= LEAST_OTHER_WINDOW.1
}

fn other_window_taken(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongPtrW};
    static ALL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ALL.get_or_init(|| leila_core::switch::off("LEILA_WINDOW_FILTER")) {
        return true;
    }
    let mut client = RECT::default();
    let ex_style = unsafe {
        if GetClientRect(hwnd, &mut client).is_err() {
            return false;
        }
        GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32
    };
    may_be_the_games(ex_style, client.right - client.left, client.bottom - client.top)
}

fn title_window() -> Option<HWND> {
    let own = TITLE_WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(hwnd) = first_shown(&own, can_show) {
        return Some(hwnd);
    }
    extern "system" fn visit(hwnd: HWND, found: LPARAM) -> windows::core::BOOL {
        let mut process = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            if process == windows::Win32::System::Threading::GetCurrentProcessId()
                && can_show(hwnd)
                && other_window_taken(hwnd)
            {
                *(found.0 as *mut Option<HWND>) = Some(hwnd);
                return false.into();
            }
        }
        true.into()
    }
    let mut found: Option<HWND> = None;
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut found as isize)) };
    found
}

#[cfg(test)]
mod title_window_tests {
    use super::{first_shown, may_be_the_games, nonempty_client_area};
    use windows::Win32::Foundation::RECT;

    #[test]
    fn an_overlay_is_not_the_games_window() {
        use windows::Win32::UI::WindowsAndMessaging::{WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT};
        assert!(may_be_the_games(0, 1920, 1080) && may_be_the_games(0, 320, 200));
        assert!(!may_be_the_games(0, 1, 1) && !may_be_the_games(0, 1920, 64) && !may_be_the_games(0, 64, 1080));
        for style in [WS_EX_NOACTIVATE.0, WS_EX_TOOLWINDOW.0, WS_EX_TRANSPARENT.0] {
            assert!(!may_be_the_games(style, 1920, 1080), "{style:#x}");
        }
    }

    #[test]
    fn the_titles_first_window_on_screen_is_taken() {
        let shown = |w: super::HWND| w.0 as usize != 8;
        assert_eq!(first_shown(&[8, 16, 24], shown).map(|w| w.0 as usize), Some(16));
        assert!(first_shown(&[8], shown).is_none());
        assert!(first_shown(&[], shown).is_none());
    }

    #[test]
    fn empty_or_inverted_client_areas_are_not_title_windows() {
        let rect = |left, top, right, bottom| RECT { left, top, right, bottom };
        assert!(nonempty_client_area(&rect(0, 0, 1, 1)));
        assert!(nonempty_client_area(&rect(100, 50, 1920, 1080)));
        assert!(!nonempty_client_area(&rect(0, 0, 0, 0)));
        assert!(!nonempty_client_area(&rect(0, 0, 0, 100)));
        assert!(!nonempty_client_area(&rect(0, 0, 100, 0)));
        assert!(!nonempty_client_area(&rect(10, 10, 10, 20)));
    }
}

static SHOWN_IN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(crate) fn shown_client_size() -> Option<[u32; 2]> {
    let hwnd = HWND(SHOWN_IN.load(Ordering::Acquire) as *mut _);
    if hwnd.0.is_null() {
        return None;
    }
    let mut rc = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
        return None;
    }
    let w = (rc.right - rc.left).max(0) as u32;
    let h = (rc.bottom - rc.top).max(0) as u32;
    (w > 0 && h > 0).then_some([w, h])
}

pub(crate) fn shown_dpi() -> Option<(u32, u32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetThreadDpiAwarenessContext(context: isize) -> isize;
    }
    #[link(name = "shcore")]
    unsafe extern "system" {
        fn GetDpiForMonitor(monitor: *mut std::ffi::c_void, kind: u32, x: *mut u32, y: *mut u32) -> i32;
    }
    const PER_MONITOR: isize = -4;
    const EFFECTIVE: u32 = 0;
    let hwnd = HWND(SHOWN_IN.load(Ordering::Acquire) as *mut _);
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        let was = SetThreadDpiAwarenessContext(PER_MONITOR);
        let (mut x, mut y) = (0u32, 0u32);
        let asked = GetDpiForMonitor(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST).0, EFFECTIVE, &mut x, &mut y);
        let mut client = RECT::default();
        let sized = GetClientRect(hwnd, &mut client);
        if was != 0 {
            SetThreadDpiAwarenessContext(was);
        }
        (asked >= 0 && y > 0 && sized.is_ok() && client.bottom > client.top).then(|| (y, (client.bottom - client.top) as u32))
    }
}

pub(crate) fn presented(result: windows::core::HRESULT) -> bool {
    if took(result) {
        crate::overlay::perf::presented();
        return true;
    }
    static SAID: Mutex<Vec<i32>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&result.0) {
        said.push(result.0);
        tracing::warn!(
            result = format_args!("{:#010x}", result.0 as u32),
            message = %result.message(),
            "swap chain: Present did not plainly succeed (said once per result)"
        );
    }
    false
}

fn took(result: windows::core::HRESULT) -> bool {
    result.0 == 0
}

#[cfg(test)]
mod present_count_tests {
    use super::{presented, took};
    use windows::core::HRESULT;

    #[test]
    fn only_a_present_the_swap_chain_took_is_counted() {
        for refused in [HRESULT(0x087A_0001), HRESULT(0x087A_0008), HRESULT(0x887A_0005_u32 as i32)] {
            assert!(!took(refused));
            assert!(!presented(refused));
        }
        assert!(took(HRESULT(0)));
        let before = crate::overlay::perf::presents();
        assert!(presented(HRESULT(0)));
        assert!(crate::overlay::perf::presents() > before);
    }
}

pub(crate) const TEXTURE_READ: u32 = 0x20 | 0x40 | 0x80;

pub(crate) fn use_class(state: u32) -> u32 {
    if state & WRITE_STATES != 0 { state } else { TEXTURE_READ }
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
    pub(crate) fn video_memory(&self) -> Option<[u64; 4]> {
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
            tracing::debug!(
                "card memory: the system changed its budget from {} MB to {} MB (frame {}); at the last look {} MB of \
                 the card's and {} MB of the PC's shared memory were in use",
                last[0] >> 20,
                own.Budget >> 20,
                crate::frame::current(),
                last[1] >> 20,
                last[2] >> 20
            );
            self.log_video_memory("right after that change");
        }
        Some([own.Budget, own.CurrentUsage, shared.Budget, shared.CurrentUsage])
    }

    pub(crate) fn adapter_memory(&self) -> u64 {
        self.adapter
            .as_ref()
            .and_then(|a| unsafe { a.GetDesc1() }.ok())
            .map_or(0, |d| d.DedicatedVideoMemory as u64)
    }

    pub(crate) fn uma_classification(&self) -> Option<bool> {
        self.uma
    }

    pub(crate) fn is_uma(&self) -> bool {
        self.uma.unwrap_or(false)
    }

    pub(crate) fn is_amd(&self) -> bool {
        self.adapter
            .as_ref()
            .and_then(|a| unsafe { a.GetDesc1() }.ok())
            .is_some_and(|d| d.VendorId == 0x1002)
    }

    pub(crate) fn is_amd_rdna4(&self) -> bool {
        self.adapter
            .as_ref()
            .and_then(|a| unsafe { a.GetDesc1() }.ok())
            .is_some_and(|d| Self::rdna4_adapter(d.VendorId, d.DeviceId))
    }

    pub(crate) fn is_intel(&self) -> bool {
        self.adapter
            .as_ref()
            .and_then(|a| unsafe { a.GetDesc1() }.ok())
            .is_some_and(|d| d.VendorId == 0x8086)
    }

    pub(crate) fn is_discrete_nvidia(&self) -> bool {
        self.adapter
            .as_ref()
            .and_then(|a| unsafe { a.GetDesc1() }.ok())
            .is_some_and(|d| d.VendorId == 0x10de && d.DedicatedVideoMemory > 0)
    }

    pub(crate) fn dedicated_mib(&self) -> u64 {
        let desc = self.adapter.as_ref().and_then(|a| unsafe { a.GetDesc1() }.ok());
        desc.map_or(0, |d| (d.DedicatedVideoMemory >> 20) as u64)
    }

    pub(crate) fn is_rtx(&self) -> bool {
        self.adapter_identity().is_some_and(|(vendor, _, name)| vendor == 0x10de && name.to_ascii_uppercase().contains("RTX"))
    }

    pub(crate) fn card_numbers(&self) -> Option<(u32, u32)> {
        self.adapter_identity().map(|(vendor, device, _)| (vendor, device))
    }

    fn adapter_identity(&self) -> Option<(u32, u32, String)> {
        let adapter = self.adapter.as_ref()?;
        let desc = unsafe { adapter.GetDesc1() }.ok()?;
        let len = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..len]);
        Some((desc.VendorId, desc.DeviceId, name))
    }

    pub(crate) fn is_pre_ada_nvidia(&self) -> bool {
        static PRE_ADA: OnceLock<bool> = OnceLock::new();
        *PRE_ADA.get_or_init(|| {
            let Some((vendor_id, device_id, name)) = self.adapter_identity() else {
                return false;
            };
            is_pre_ada_nvidia_adapter(vendor_id, device_id, &name)
        })
    }

    pub(crate) fn is_nvidia_blackwell(&self) -> bool {
        static BLACKWELL: OnceLock<bool> = OnceLock::new();
        *BLACKWELL.get_or_init(|| {
            if on_wine() {
                return false;
            }
            let Some(adapter) = self.adapter.as_ref() else {
                return false;
            };
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                return false;
            };
            if desc.VendorId != 0x10de {
                return false;
            }
            let len = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..len]);
            is_nvidia_blackwell_description(&name)
        })
    }

    pub(crate) fn rdna4_adapter(vendor: u32, device: u32) -> bool {
        vendor == 0x1002 && (0x7550..=0x759F).contains(&device)
    }

    fn nvidia_driver_version_from_umd(umd: u64) -> u32 {
        let build = ((umd >> 16) & 0xffff) as u32;
        let revision = (umd & 0xffff) as u32;
        (build % 10) * 10_000 + revision
    }

    pub(crate) fn nvidia_driver_version(&self) -> Option<u32> {
        static VERSION: OnceLock<Option<u32>> = OnceLock::new();
        *VERSION.get_or_init(|| {
            if on_wine() {
                return None;
            }
            let adapter = self.adapter.as_ref()?;
            let desc = unsafe { adapter.GetDesc1() }.ok()?;
            if desc.VendorId != 0x10de {
                return None;
            }
            let umd = unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) }.ok()? as u64;
            Some(Self::nvidia_driver_version_from_umd(umd))
        })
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
        tracing::debug!(
            "video memory as the system counts it, {}: the card's own: budget {} MB, in use {} MB, {} MB could still be \
             reserved, {} MB reserved; the PC's shared with the card: budget {} MB, in use {} MB, {} MB could still be \
             reserved, {} MB reserved",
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

    #[track_caller]
    pub(crate) fn shared_scratch(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        if let Some(buffer) = crate::heaps::buffer(
            &self.device,
            crate::heaps::Kind::Shared,
            pool,
            size,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ) {
            let mut data = std::ptr::null_mut();
            if unsafe { buffer.Map(0, None, Some(&mut data)) }.is_ok() {
                return Some((buffer, data.cast()));
            }
        }
        self.shared_buffer(pool, size)
    }

    #[track_caller]
    pub(crate) fn shared_buffer(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        crate::made::at("shared buffer", size);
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
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        match made {
            Ok(()) => Some((
                buffer.inspect(|b| {
                    crate::hostmem::committed(pool, &heap, b);
                    crate::residency::set_resource(&self.device, b, crate::residency::Priority::Low);
                    note_buffer("shared", b, size);
                })?,
                data.cast(),
            )),
            Err(e) => {
                tracing::warn!(error = %e, size, "host buffers: no shared buffer");
                None
            }
        }
    }

    pub(crate) fn card_mapped_buffer(&self, pool: Pool, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        self.card_mapped_buffer_as(pool, size, false)
    }

    fn card_mapped_way(&self) -> Option<CardMapped> {
        static KIND: OnceLock<Option<CardMapped>> = OnceLock::new();
        *KIND.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
            let asked = unsafe {
                self.device.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS16,
                    (&raw mut options).cast(),
                    size_of_val(&options) as u32,
                )
            };
            if asked.is_ok() && options.GPUUploadHeapSupported.as_bool() {
                tracing::info!(supported = true, way = "GPU_UPLOAD", "card memory the CPU maps");
                crate::nvapi::note_status("D3D12 GPU_UPLOAD already active (CVV not needed)");
                Some(CardMapped::GpuUpload)
            } else if self.is_discrete_nvidia()
                && let Some(total) = crate::nvapi::cpu_visible_vidmem(&self.device)
            {
                if crate::nvapi::has_expanded_bar(total) && crate::nvapi::full_asked() {
                    let mib = total >> 20;
                    tracing::info!(
                        supported = true,
                        way = "NVAPI CVV",
                        cvv_mib = mib,
                        "card memory the CPU maps"
                    );
                    crate::nvapi::note_status(format!("active: NVAPI CVV ({mib} MiB BAR1)"));
                    Some(CardMapped::Cvv)
                } else if crate::nvapi::small_bar_most() > 0 {
                    tracing::info!(
                        supported = true,
                        way = "NVAPI CVV, small BAR: what binding reads",
                        cvv_mib = total >> 20,
                        most_mib = crate::nvapi::small_bar_most() >> 20,
                        "card memory the CPU maps"
                    );
                    crate::nvapi::note_status("active: NVAPI CVV (small BAR, binding only)");
                    Some(CardMapped::Small)
                } else {
                    let mib = total >> 20;
                    tracing::info!(
                        supported = false,
                        cvv_mib = mib,
                        "card memory the CPU maps (NVAPI CVV is not larger than 256 MiB)"
                    );
                    crate::nvapi::note_status(format!("inactive: BAR1 only {mib} MiB (needs > 256 MiB)"));
                    None
                }
            } else {
                tracing::info!(supported = false, "card memory the CPU maps");
                crate::nvapi::note_status("off or unavailable");
                None
            }
        })
    }

    pub(crate) fn card_maps_small(&self) -> bool {
        matches!(self.card_mapped_way(), Some(CardMapped::Small))
    }

    pub(crate) fn card_mapped_buffer_as(
        &self,
        pool: Pool,
        size: u64,
        uav: bool,
    ) -> Option<(ID3D12Resource, *mut u8)> {
        let kind = self.card_mapped_way()?;
        if matches!(kind, CardMapped::Small) && (pool != Pool::Bind || uav || !crate::nvapi::small_bar_take(size)) {
            return None;
        }
        let reported_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
            ..Default::default()
        };
        let mut placed_heap: Option<ID3D12Heap> = None;
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        let made = unsafe {
            let created = match kind {
                CardMapped::GpuUpload => self.device.CreateCommittedResource(
                    &reported_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                ),
                CardMapped::Cvv | CardMapped::Small => {
                    let heap = crate::nvapi::create_cpu_visible_heap(&self.device, size);
                    match heap {
                        Ok(heap) => {
                            let r = self.device.CreatePlacedResource(
                                &heap,
                                0,
                                &desc,
                                D3D12_RESOURCE_STATE_COMMON,
                                None,
                                &mut buffer,
                            );
                            placed_heap = Some(heap);
                            r
                        }
                        Err(e) => Err(e),
                    }
                }
            };
            created.and_then(|()| {
                let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                if let Some(heap) = &placed_heap {
                    const CVV_HEAP_KEY: windows::core::GUID =
                        windows::core::GUID::from_u128(0x4f78_1c83_9b0a_4d62_a3f1_28e9_6c0d_5a11);
                    b.SetPrivateDataInterface(&CVV_HEAP_KEY, heap)?;
                }
                b.Map(0, None, Some(&mut data))
            })
        };
        match made {
            Ok(()) => Some((
                buffer.inspect(|b| {
                    crate::hostmem::committed(pool, &reported_heap, b);
                    if let Some(heap) = &placed_heap {
                        crate::residency::set_heap(&self.device, heap, crate::residency::Priority::Elevated);
                    } else {
                        crate::residency::set_resource(&self.device, b, crate::residency::Priority::Elevated);
                    }
                    note_buffer("mapped in the card's memory", b, size);
                })?,
                data.cast(),
            )),
            Err(e) => {
                if matches!(kind, CardMapped::Small) {
                    crate::nvapi::small_bar_give(size);
                    crate::nvapi::small_bar_full();
                }
                tracing::warn!(error = %e, size, "host buffers: no buffer in the card's memory that the CPU maps");
                None
            }
        }
    }

    pub(crate) fn zeros(&self) -> Option<&'static ID3D12Resource> {
        static ZEROS: OnceLock<ID3D12Resource> = OnceLock::new();
        static FAILED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        crate::shadow::kept_once(&ZEROS, &FAILED, crate::frame::current(), || {
            let zeros = self.uav_buffer(Pool::Copies, ZEROS_LEN)?;
            name(&zeros, || "zeros for copies' tails".to_owned());
            Some(zeros)
        })
    }

    #[track_caller]
    pub(crate) fn uav_buffer(&self, pool: Pool, size: u64) -> Option<ID3D12Resource> {
        crate::made::at("card buffer", size);
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        if let Some(b) = crate::heaps::zeroed_buffer(&self.device, pool, size) {
            note_buffer("unordered access, placed zeroed", &b, size);
            return Some(b);
        }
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
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buffer,
            )
        };
        match made {
            Ok(()) => buffer.inspect(|b| {
                crate::hostmem::committed(pool, &heap, b);
                crate::residency::set_resource(&self.device, b, crate::residency::Priority::Elevated);
                note_buffer("unordered access", b, size);
            }),
            Err(e) => {
                tracing::warn!(error = %e, size, "host buffers: no unordered-access buffer");
                None
            }
        }
    }

    pub(crate) fn owned_title_buffer(
        &self,
        size: u64,
        placement: Option<(&ID3D12Heap, u64)>,
    ) -> Option<ID3D12Resource> {
        let device = self.device.cast::<ID3D12Device10>().ok()?;
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let made = unsafe {
            if let Some((heap, offset)) = placement {
                device.CreatePlacedResource2(heap, offset, &desc, D3D12_BARRIER_LAYOUT_UNDEFINED, None, None, &mut buffer)
            } else {
                crate::made::at("card buffer", size);
                MADE[4].fetch_add(1, Ordering::Relaxed);
                MADE[5].fetch_add(size, Ordering::Relaxed);
                let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                device.CreateCommittedResource3(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_BARRIER_LAYOUT_UNDEFINED,
                    None,
                    None,
                    None,
                    &mut buffer,
                ).map(|()| {
                    if let Some(buffer) = &buffer {
                        crate::hostmem::committed(Pool::Copies, &heap, buffer);
                        crate::residency::set_resource(&self.device, buffer, crate::residency::Priority::Elevated);
                        note_buffer("unordered access", buffer, size);
                    }
                })
            }
        };
        match made {
            Ok(()) => buffer,
            Err(error) => {
                tracing::warn!(%error, size, placed = placement.is_some(), "host buffers: no GPU-owned title buffer");
                None
            }
        }
    }

    #[track_caller]
    pub(crate) fn uav_buffer_in_heap(&self, pool: Pool, size: u64, lead: u64) -> Option<(ID3D12Resource, ID3D12Heap)> {
        self.uav_buffer_in_heap_of(pool, size, lead, D3D12_HEAP_TYPE_DEFAULT)
    }

    #[track_caller]
    pub(crate) fn uav_buffer_in_mapped_heap(
        &self,
        pool: Pool,
        size: u64,
        lead: u64,
    ) -> Option<(ID3D12Resource, ID3D12Heap, *mut u8)> {
        if !self.upload_heaps_supported() {
            tracing::info!("the fed graphics heap stays fed through the copy queue: the host has no GPU upload heaps");
            return None;
        }
        if self.is_software_shared() {
            return None;
        }
        let (buffer, heap) = self.uav_buffer_in_heap_of(pool, size, lead, D3D12_HEAP_TYPE_GPU_UPLOAD)?;
        let read = D3D12_RANGE::default();
        let mut data: *mut std::ffi::c_void = std::ptr::null_mut();
        if unsafe { buffer.Map(0, Some(&raw const read), Some(&mut data)) }.is_err() || data.is_null() {
            tracing::warn!(size, "host buffers: a buffer in card memory the CPU maps could not be mapped");
            return None;
        }
        if !self.is_uma() && !crate::cardwindow::takes(&self.device, &heap, lead + size) {
            return None;
        }
        Some((buffer, heap, data.cast()))
    }

    fn is_software_shared(&self) -> bool {
        self.is_uma() && !self.card_numbers().is_some_and(|(vendor, _)| vendor != 0x1414)
    }

    #[track_caller]
    pub(crate) fn uav_buffer_in_window(&self, pool: Pool, size: u64, lead: u64) -> Option<(ID3D12Resource, ID3D12Heap, *mut u8)> {
        if !crate::cardwindow::wanted() {
            return None;
        }
        let bytes = lead + size;
        let mut timed = false;
        let heap = if self.upload_heaps_supported() {
            if !crate::cardwindow::in_upload_heaps() {
                tracing::info!("card window (LEILA_CARD_WINDOW): not used, the host has GPU upload heaps and LEILA_HEAP_DIRECT feeds the heap there");
                return None;
            }
            if self.is_software_shared() {
                return None;
            }
            self.mapped_buffer_heap(pool, bytes)?
        } else {
            if !self.is_discrete_nvidia() {
                return None;
            }
            match crate::cardwindow::reserved(bytes) {
                Some(kept) => {
                    timed = true;
                    kept?
                }
                None => self.window_heap(pool, bytes)?,
            }
        };
        crate::residency::set_heap(&self.device, &heap, crate::residency::Priority::Elevated);
        let buffer = self.uav_buffer_from(&heap, lead, size)?;
        let read = D3D12_RANGE::default();
        let mut data: *mut std::ffi::c_void = std::ptr::null_mut();
        if unsafe { buffer.Map(0, Some(&raw const read), Some(&mut data)) }.is_err() || data.is_null() {
            tracing::warn!(size, "card window (LEILA_CARD_WINDOW): the buffer could not be mapped");
            return None;
        }
        if self.is_uma() {
            tracing::info!("card window (LEILA_CARD_WINDOW): {} MiB of the memory card and processor share, written in place", bytes >> 20);
        } else if !timed && !crate::cardwindow::takes(&self.device, &heap, bytes) {
            return None;
        }
        crate::cardroom::stays(&self.device, &heap);
        Some((buffer, heap, data.cast()))
    }

    pub(crate) fn window_heap(&self, pool: Pool, bytes: u64) -> Option<ID3D12Heap> {
        crate::made::at("card window", bytes);
        let Ok(heap) = crate::nvapi::create_cpu_visible_heap(&self.device, bytes) else {
            tracing::info!("card window (LEILA_CARD_WINDOW): refused by the driver, the heap is fed through the copy queue");
            return None;
        };
        crate::hostmem::heap_on_card(pool, &heap, bytes);
        Some(heap)
    }

    pub(crate) fn uploads_on_card(&self, bytes: u64) -> Result<(ID3D12Resource, ID3D12Heap, *mut u8), crate::carduploads::Refused> {
        use crate::carduploads::Refused::{Full, Never};
        if self.is_uma() {
            return Err(Never);
        }
        let heap = if self.upload_heaps_supported() {
            self.mapped_buffer_heap(Pool::Upload, bytes).ok_or(Full)?
        } else {
            if !self.is_discrete_nvidia() {
                tracing::info!("card uploads (LEILA_CARD_UPLOADS): not used, the host has no card memory the processor writes");
                return Err(Never);
            }
            crate::made::at("card uploads", bytes);
            let heap = crate::nvapi::create_cpu_visible_heap(&self.device, bytes).map_err(|_| Full)?;
            crate::hostmem::heap_on_card(Pool::Upload, &heap, bytes);
            crate::residency::set_heap(&self.device, &heap, crate::residency::Priority::Elevated);
            heap
        };
        let (buffer, data) = self.mapped_buffer_from(&heap, 0, bytes).ok_or(Full)?;
        crate::cardwindow::holds(&self.device, &heap, bytes).map(|()| (buffer, heap, data))
    }

    pub(crate) fn upload_heaps_supported(&self) -> bool {
        static UPLOAD_HEAPS: OnceLock<bool> = OnceLock::new();
        *UPLOAD_HEAPS.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
            let asked = unsafe {
                self.device.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS16,
                    (&raw mut options).cast(),
                    size_of_val(&options) as u32,
                )
            };
            asked.is_ok() && options.GPUUploadHeapSupported.as_bool()
        })
    }

    #[track_caller]
    pub(crate) fn mapped_buffer_heap(&self, pool: Pool, bytes: u64) -> Option<ID3D12Heap> {
        if !self.upload_heaps_supported() {
            return None;
        }
        crate::made::at("card heap", bytes);
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(bytes, Ordering::Relaxed);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: bytes.max(1),
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
                ..Default::default()
            },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        let made = unsafe { self.device.CreateHeap(&desc, &mut heap) };
        match made.as_ref().ok().and(heap) {
            Some(heap) => {
                crate::hostmem::heap(pool, &heap);
                crate::residency::set_heap(&self.device, &heap, crate::residency::Priority::Elevated);
                Some(heap)
            }
            None => {
                tracing::warn!(error = ?made.err(), bytes, "host buffers: no heap in card memory the CPU maps for buffers");
                None
            }
        }
    }

    pub(crate) fn mapped_buffer_from(
        &self,
        heap: &ID3D12Heap,
        from: u64,
        size: u64,
    ) -> Option<(ID3D12Resource, *mut u8)> {
        let buffer = self.uav_buffer_from(heap, from, size)?;
        let read = D3D12_RANGE::default();
        let mut data: *mut std::ffi::c_void = std::ptr::null_mut();
        if unsafe { buffer.Map(0, Some(&raw const read), Some(&mut data)) }.is_err() || data.is_null() {
            tracing::warn!(size, "host buffers: a buffer in card memory the CPU maps could not be mapped");
            return None;
        }
        Some((buffer, data.cast()))
    }

    #[track_caller]
    fn uav_buffer_in_heap_of(
        &self,
        pool: Pool,
        size: u64,
        lead: u64,
        kind: D3D12_HEAP_TYPE,
    ) -> Option<(ID3D12Resource, ID3D12Heap)> {
        crate::made::at("card buffer", size);
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: lead.saturating_add(size).max(1),
            Properties: D3D12_HEAP_PROPERTIES {
                Type: kind,
                ..Default::default()
            },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        let made = unsafe { self.device.CreateHeap(&desc, &mut heap) };
        let heap = match made.ok().and(heap) {
            Some(heap) => heap,
            None => {
                tracing::warn!(size, "host buffers: no heap in the card's memory for an unordered-access buffer");
                return None;
            }
        };
        crate::hostmem::heap(pool, &heap);
        crate::residency::set_heap(&self.device, &heap, crate::residency::Priority::Elevated);
        crate::cardroom::stays(&self.device, &heap);
        let buffer = self.uav_buffer_from(&heap, lead, size)?;
        note_buffer("unordered access, over a heap of its own", &buffer, size);
        Some((buffer, heap))
    }

    #[track_caller]
    pub(crate) fn buffer_heap(&self, pool: Pool, bytes: u64) -> Option<ID3D12Heap> {
        crate::made::at("card heap", bytes);
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(bytes, Ordering::Relaxed);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: bytes.max(1),
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        let made = unsafe { self.device.CreateHeap(&desc, &mut heap) };
        match made.as_ref().ok().and(heap) {
            Some(heap) => {
                crate::hostmem::heap(pool, &heap);
                crate::residency::set_heap(&self.device, &heap, crate::residency::Priority::Elevated);
                Some(heap)
            }
            None => {
                tracing::warn!(error = ?made.err(), bytes, "host buffers: no heap in the card's memory for buffers");
                None
            }
        }
    }

    pub(crate) fn uav_buffer_from(&self, heap: &ID3D12Heap, from: u64, size: u64) -> Option<ID3D12Resource> {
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
        let made =
            unsafe { self.device.CreatePlacedResource(heap, from, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer) };
        match made {
            Ok(()) => buffer,
            Err(e) => {
                tracing::warn!(error = %e, from, size, "host buffers: no unordered-access buffer placed in its heap");
                None
            }
        }
    }

    pub(crate) fn shared_buffer_from(
        &self,
        heap: &ID3D12Heap,
        from: u64,
        size: u64,
    ) -> Option<(ID3D12Resource, *mut u8)> {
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
        let made = unsafe {
            self.device
                .CreatePlacedResource(heap, from, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        match made {
            Ok(()) => buffer.map(|b| (b, data.cast())),
            Err(e) => {
                tracing::warn!(error = %e, from, size, "host buffers: no shared buffer placed in its heap");
                None
            }
        }
    }
}

fn last_notes(runs: &[&HostList]) -> String {
    let mut text = String::new();
    for (i, r) in runs.iter().enumerate() {
        let notes = r.notes.lock().unwrap_or_else(|e| e.into_inner());
        for (n, _) in notes.iter().rev().take(6).rev() {
            text.push_str(&format!("; list {i} of {}, of its {}: {n}", runs.len(), notes.len()));
        }
    }
    text
}

fn sign_extended_fault(va: u64) -> Option<u64> {
    (va >> 47 == 1).then_some(va | 0xffff_0000_0000_0000)
}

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
        if i == done
            && let Some(at) = marker.find("pixel ")
            && let Some(hex) = marker.get(at + 6..at + 22)
            && let Ok(h) = u64::from_str_radix(hex, 16)
        {
            STOPPED_PIXEL_PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()).push(h);
        }
    }
    text
}

static STOPPED_PIXEL_PROGRAMS: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
mod stopped_pixel_program_tests {
    use super::{STOPPED_PIXEL_PROGRAMS, in_flight};
    use windows::Win32::Graphics::Direct3D12::{D3D12_AUTO_BREADCRUMB_OP_DRAWINSTANCED, D3D12_AUTO_BREADCRUMB_OP_SETMARKER};

    #[test]
    fn the_stopped_commands_pixel_program_is_noted_for_the_learned_list() {
        let history = [D3D12_AUTO_BREADCRUMB_OP_SETMARKER, D3D12_AUTO_BREADCRUMB_OP_DRAWINSTANCED];
        let markers = [(0u32, "draw [vertex 0123456789abcdef, pixel fedcba9876543210]".to_owned())];
        STOPPED_PIXEL_PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        in_flight(&history, &markers, 1);
        let got = std::mem::take(&mut *STOPPED_PIXEL_PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()));
        assert_eq!(got, vec![0xfedc_ba98_7654_3210]);

        STOPPED_PIXEL_PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let history = [
            D3D12_AUTO_BREADCRUMB_OP_SETMARKER,
            D3D12_AUTO_BREADCRUMB_OP_DRAWINSTANCED,
            D3D12_AUTO_BREADCRUMB_OP_SETMARKER,
            D3D12_AUTO_BREADCRUMB_OP_DRAWINSTANCED,
        ];
        let markers = [
            (0u32, "draw [vertex 0123456789abcdef, pixel fedcba9876543210]".to_owned()),
            (2u32, "draw [vertex 0123456789abcdef, pixel 0011223344556677]".to_owned()),
        ];
        in_flight(&history, &markers, 3);
        let got = std::mem::take(&mut *STOPPED_PIXEL_PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()));
        assert_eq!(got, vec![0x0011_2233_4455_6677]);
    }
}

pub(crate) fn uav_barrier_for(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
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

const COMPUTE_STATES: u32 = 0x1 | 0x8 | 0x40 | 0x200 | 0x400 | 0x800 | 0x40_0000;

const PROMOTED_READS: u32 = 0x40 | 0x80 | 0x800;

pub(crate) fn takes_states(compute: bool, from: u32, to: u32) -> bool {
    !compute || (from | to) & !COMPUTE_STATES == 0
}

fn use_on(compute: bool, wanted: u32) -> u32 {
    if compute { wanted & COMPUTE_STATES } else { wanted }
}

fn own_to(rest: u32, wanted: u32) -> u32 {
    if wanted & !rest == 0 || (rest == 0 && wanted & !PROMOTED_READS == 0) { rest } else { wanted }
}

fn type_runs(lists: &[Option<ID3D12CommandList>]) -> impl Iterator<Item = (bool, &[Option<ID3D12CommandList>])> {
    let direct = |l: &Option<ID3D12CommandList>| {
        l.as_ref().is_none_or(|l| unsafe { l.GetType() } != D3D12_COMMAND_LIST_TYPE_COMPUTE)
    };
    let mut rest = lists;
    std::iter::from_fn(move || {
        let first = rest.first()?;
        let kind = direct(first);
        let end = rest.iter().position(|l| direct(l) != kind).unwrap_or(rest.len());
        let (run, after) = rest.split_at(end);
        rest = after;
        Some((kind, run))
    })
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

unsafe fn scoped_uav_barriers<'a>(
    list: &ID3D12GraphicsCommandList,
    resources: impl IntoIterator<Item = &'a ID3D12Resource>,
) {
    let mut seen: Vec<usize> = Vec::new();
    let mut barriers: Vec<D3D12_RESOURCE_BARRIER> = Vec::new();
    for resource in resources {
        let ptr = resource.as_raw() as usize;
        if !seen.contains(&ptr) {
            seen.push(ptr);
            barriers.push(D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: unsafe { std::mem::transmute_copy(resource) },
                    }),
                },
            });
        }
    }
    if !barriers.is_empty() {
        unsafe { list.ResourceBarrier(&barriers) };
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

pub type WindowMessageHandler = fn(*mut std::ffi::c_void, u32, usize, isize) -> bool;

static ON_PRESENTER_MESSAGE: std::sync::atomic::AtomicPtr<()> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

#[inline]
fn decode_presenter_message_handler(raw: *mut ()) -> Option<WindowMessageHandler> {
    if raw.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute::<*mut (), WindowMessageHandler>(raw) })
    }
}

pub fn on_presenter_message(
    handler: Option<WindowMessageHandler>,
) -> Option<WindowMessageHandler> {
    let next = handler.map_or(std::ptr::null_mut(), |f| f as *mut ());
    decode_presenter_message_handler(ON_PRESENTER_MESSAGE.swap(next, Ordering::AcqRel))
}

pub fn dispatch_presenter_message(
    hwnd: *mut std::ffi::c_void,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> bool {
    decode_presenter_message_handler(ON_PRESENTER_MESSAGE.load(Ordering::Acquire))
        .is_some_and(|handler| handler(hwnd, message, wparam, lparam))
}

fn handle_presenter_window_proc(
    hwnd: *mut std::ffi::c_void,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> bool {
    if message == WM_SYSCOMMAND && (wparam & 0xFFF0) == SC_KEYMENU as usize {
        return true;
    }
    if alt_enter(hwnd, message, wparam, lparam) {
        return true;
    }
    dispatch_presenter_message(hwnd, message, wparam, lparam)
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if handle_presenter_window_proc(hwnd.0, message, wparam.0, lparam.0) {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

const WM_APP_BORDERLESS: u32 = 0x8000 + 0x4C;

static ON_ALT_ENTER: OnceLock<fn(bool)> = OnceLock::new();

pub fn on_alt_enter(switched: fn(bool)) {
    let _ = ON_ALT_ENTER.set(switched);
}
const WM_APP_WINDOWED: u32 = 0x8000 + 0x4D;

pub fn set_borderless(on: bool) -> bool {
    let hwnd = SHOWN_IN.load(Ordering::Acquire);
    if hwnd == 0 {
        return false;
    }
    let message = if on { WM_APP_BORDERLESS } else { WM_APP_WINDOWED };
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::PostMessageW(
            Some(HWND(hwnd as *mut std::ffi::c_void)),
            message,
            windows::Win32::Foundation::WPARAM(0),
            windows::Win32::Foundation::LPARAM(0),
        )
        .is_ok()
    }
}

pub fn alt_enter(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> bool {
    if message == WM_APP_BORDERLESS {
        if WINDOWED.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
            switch_borderless(HWND(hwnd));
        }
        return true;
    }
    if message == WM_APP_WINDOWED {
        if WINDOWED.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            switch_borderless(HWND(hwnd));
        }
        return true;
    }
    if message == WM_ACTIVATE && hwnd as usize == SHOWN_IN.load(Ordering::Acquire) {
        let topmost = WINDOWED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|w| w.hwnd == hwnd as usize && w.topmost);
        if topmost {
            let active = (wparam & 0xFFFF) != WA_INACTIVE as usize;
            let z_after = if active { HWND_TOPMOST } else { HWND_NOTOPMOST };
            unsafe {
                let _ = SetWindowPos(
                    HWND(hwnd),
                    Some(z_after),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
        }
        return false;
    }
    const ALT: isize = 1 << 29;
    const REPEAT: isize = 1 << 30;
    const VK_RETURN: usize = 0x0D;
    let enter = match message {
        WM_SYSKEYDOWN => wparam == VK_RETURN,
        WM_SYSCHAR => wparam == usize::from(b'\r'),
        _ => false,
    };
    if !enter || lparam & ALT == 0 || hwnd as usize != SHOWN_IN.load(Ordering::Acquire) {
        return false;
    }
    if message == WM_SYSKEYDOWN && lparam & REPEAT == 0 {
        switch_borderless(HWND(hwnd));
        report_key_switch(ON_ALT_ENTER.get());
    }
    true
}

fn report_key_switch(switched: Option<&fn(bool)>) {
    let borderless = WINDOWED.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    if let Some(switched) = switched {
        switched(borderless);
    }
}

struct Windowed {
    hwnd: usize,
    style: isize,
    ex_style: isize,
    placement: WINDOWPLACEMENT,
    topmost: bool,
}

unsafe impl Send for Windowed {}

static WINDOWED: Mutex<Option<Windowed>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct Borderless {
    exact: bool,
    composed: bool,
    wine: bool,
}

impl Borderless {
    fn stays_short(self) -> bool {
        !self.exact && !self.wine && self.composed
    }
}

struct PerMonitorDpiAwareness(isize);

impl PerMonitorDpiAwareness {
    fn enter() -> Self {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn SetThreadDpiAwarenessContext(context: isize) -> isize;
        }
        const PER_MONITOR: isize = -4;
        Self(unsafe { SetThreadDpiAwarenessContext(PER_MONITOR) })
    }
}

impl Drop for PerMonitorDpiAwareness {
    fn drop(&mut self) {
        if self.0 != 0 {
            #[link(name = "user32")]
            unsafe extern "system" {
                fn SetThreadDpiAwarenessContext(context: isize) -> isize;
            }
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

fn borderless_height(monitor: i32, short: bool, tall: bool) -> i32 {
    if short && tall {
        monitor.saturating_add(1)
    } else if short {
        monitor.saturating_sub(1)
    } else {
        monitor
    }
}

fn switch_borderless(hwnd: HWND) {
    let _dpi = PerMonitorDpiAwareness::enter();
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    let was = WINDOWED.lock().unwrap_or_else(|e| e.into_inner()).take();
    unsafe {
        if let Some(was) = was.filter(|w| w.hwnd == hwnd.0 as usize) {
            SetWindowLongPtrW(hwnd, GWL_STYLE, was.style);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, was.ex_style);
            let _ = SetWindowPlacement(hwnd, &was.placement);
            let (after, flags) = if was.topmost {
                (Some(HWND_NOTOPMOST), SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER | SWP_FRAMECHANGED)
            } else {
                (None, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED)
            };
            let _ = SetWindowPos(hwnd, after, 0, 0, 0, 0, flags);
            tracing::debug!("Alt+Enter: the window is back as it was");
            return;
        }
        let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetWindowPlacement(hwnd, &mut placement).is_err()
            || !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor).as_bool()
        {
            tracing::warn!("Alt+Enter: the window's place or its monitor is not known; the window stays as it is");
            return;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let frame = WS_OVERLAPPEDWINDOW.0 as isize;
        let edges = (WS_EX_DLGMODALFRAME | WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_STATICEDGE).0 as isize;
        SetWindowLongPtrW(hwnd, GWL_STYLE, style & !frame);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style & !edges);
        let m = monitor.rcMonitor;
        let env_on = |name: &str| {
            std::env::var(name)
                .ok()
                .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
        };
        let composed = OVERSIZED_SWAPCHAIN.load(Ordering::Relaxed)
            || env_on("LEILA_NO_TEARING")
            || env_on("LEILA_BORDERLESS_COMPOSED");
        let short = Borderless {
            exact: env_on("LEILA_BORDERLESS_EXACT"),
            composed,
            wine: on_wine(),
        }
        .stays_short();
        let borderless_h = borderless_height(m.bottom - m.top, short, env_on("LEILA_BORDERLESS_TALL"));
        let z_after = if short { HWND_TOPMOST } else { HWND_TOP };
        let _ = SetWindowPos(
            hwnd,
            Some(z_after),
            m.left,
            m.top,
            m.right - m.left,
            borderless_h,
            SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
        );
        *WINDOWED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Windowed {
            hwnd: hwnd.0 as usize,
            style,
            ex_style,
            placement,
            topmost: short,
        });
        tracing::debug!(
            left = m.left,
            top = m.top,
            width = m.right - m.left,
            height = m.bottom - m.top,
            "Alt+Enter: the window covers its monitor, without a frame"
        );
    }
}

#[cfg(test)]
mod alt_enter_tests {
    use std::sync::atomic::{AtomicU8, Ordering};

    use super::{WINDOWED, WINDOWPLACEMENT, Windowed, report_key_switch};

    static GIVEN: AtomicU8 = AtomicU8::new(0);

    fn record(borderless: bool) {
        GIVEN.store(if borderless { 2 } else { 1 }, Ordering::SeqCst);
    }

    fn set_windowed(was: Option<Windowed>) {
        *WINDOWED.lock().unwrap_or_else(|e| e.into_inner()) = was;
    }

    fn a_window_before() -> Windowed {
        Windowed { hwnd: 1, style: 0, ex_style: 0, placement: WINDOWPLACEMENT::default(), topmost: false }
    }

    #[test]
    fn the_key_switch_reports_the_resulting_mode() {
        let switched: fn(bool) = record;
        set_windowed(Some(a_window_before()));
        report_key_switch(Some(&switched));
        let to_borderless = GIVEN.load(Ordering::SeqCst);
        set_windowed(None);
        report_key_switch(Some(&switched));
        let to_windowed = GIVEN.load(Ordering::SeqCst);
        GIVEN.store(0, Ordering::SeqCst);
        report_key_switch(Some(&switched));
        let after_failure = GIVEN.load(Ordering::SeqCst);
        GIVEN.store(0, Ordering::SeqCst);
        report_key_switch(None);
        let unregistered = GIVEN.load(Ordering::SeqCst);
        set_windowed(None);
        assert_eq!(to_borderless, 2);
        assert_eq!(to_windowed, 1);
        assert_eq!(after_failure, 1, "a failed switch reports the unchanged (windowed) mode");
        assert_eq!(unregistered, 0);
    }
}

#[cfg(test)]
mod presenter_window_proc_tests {
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    use super::{
        HWND, LPARAM, LRESULT, SC_KEYMENU, SC_RESTORE, SHOWN_IN, WM_LBUTTONDOWN, WM_MOUSEMOVE,
        WM_SYSCHAR, WM_SYSCOMMAND, WM_SYSKEYDOWN, WPARAM, WindowMessageHandler,
        dispatch_presenter_message, handle_presenter_window_proc, on_presenter_message,
        window_proc,
    };

    static PRESENTER_TEST_LOCK: Mutex<()> = Mutex::new(());
    static RECORDED: Mutex<Vec<(usize, u32, usize, isize)>> = Mutex::new(Vec::new());

    fn test_handler(hwnd: *mut c_void, message: u32, wparam: usize, lparam: isize) -> bool {
        RECORDED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((hwnd as usize, message, wparam, lparam));
        message == WM_LBUTTONDOWN
    }

    struct RestoreGuard {
        prev_handler: Option<WindowMessageHandler>,
        prev_shown_in: usize,
    }

    impl Drop for RestoreGuard {
        fn drop(&mut self) {
            let _ = on_presenter_message(self.prev_handler);
            SHOWN_IN.store(self.prev_shown_in, Ordering::Release);
            RECORDED.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }

    #[test]
    fn presenter_window_proc_routes_messages_to_registered_handler() {
        let _lock = PRESENTER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_shown_in = SHOWN_IN.load(Ordering::Acquire);
        let prev_handler = on_presenter_message(None);
        let _restore = RestoreGuard {
            prev_handler,
            prev_shown_in,
        };
        RECORDED.lock().unwrap_or_else(|e| e.into_inner()).clear();

        let fake_hwnd = 0x5050usize as *mut c_void;

        assert!(!dispatch_presenter_message(fake_hwnd, WM_LBUTTONDOWN, 1, 2));
        assert!(!handle_presenter_window_proc(fake_hwnd, WM_LBUTTONDOWN, 1, 2));

        assert!(on_presenter_message(Some(test_handler)).is_none());

        assert!(dispatch_presenter_message(fake_hwnd, WM_LBUTTONDOWN, 0x11, 0x22));
        assert_eq!(
            window_proc(HWND(fake_hwnd), WM_LBUTTONDOWN, WPARAM(0x33), LPARAM(0x44)),
            LRESULT(0)
        );

        assert!(!handle_presenter_window_proc(fake_hwnd, WM_MOUSEMOVE, 0x55, 0x66));

        assert_eq!(
            *RECORDED.lock().unwrap_or_else(|e| e.into_inner()),
            vec![
                (0x5050, WM_LBUTTONDOWN, 0x11, 0x22),
                (0x5050, WM_LBUTTONDOWN, 0x33, 0x44),
                (0x5050, WM_MOUSEMOVE, 0x55, 0x66),
            ]
        );
        RECORDED.lock().unwrap_or_else(|e| e.into_inner()).clear();

        assert_eq!(
            window_proc(
                HWND(fake_hwnd),
                WM_SYSCOMMAND,
                WPARAM(SC_KEYMENU as usize | 0x0003),
                LPARAM(0),
            ),
            LRESULT(0)
        );
        assert!(RECORDED.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
        assert!(!handle_presenter_window_proc(
            fake_hwnd,
            WM_SYSCOMMAND,
            SC_RESTORE as usize,
            0,
        ));
        assert_eq!(
            *RECORDED.lock().unwrap_or_else(|e| e.into_inner()),
            vec![(0x5050, WM_SYSCOMMAND, SC_RESTORE as usize, 0)]
        );
        RECORDED.lock().unwrap_or_else(|e| e.into_inner()).clear();

        SHOWN_IN.store(fake_hwnd as usize, Ordering::Release);
        assert_eq!(
            window_proc(
                HWND(fake_hwnd),
                WM_SYSCHAR,
                WPARAM(usize::from(b'\r')),
                LPARAM(1 << 29),
            ),
            LRESULT(0)
        );
        assert!(RECORDED.lock().unwrap_or_else(|e| e.into_inner()).is_empty());

        assert!(!handle_presenter_window_proc(
            fake_hwnd,
            WM_SYSKEYDOWN,
            0x79,
            1 << 29,
        ));
        assert_eq!(
            *RECORDED.lock().unwrap_or_else(|e| e.into_inner()),
            vec![(0x5050, WM_SYSKEYDOWN, 0x79, 1 << 29)]
        );

        let removed = on_presenter_message(None);
        assert!(
            removed.is_some_and(|f| std::ptr::fn_addr_eq(f, test_handler as WindowMessageHandler))
        );
        RECORDED.lock().unwrap_or_else(|e| e.into_inner()).clear();
        assert!(!dispatch_presenter_message(fake_hwnd, WM_LBUTTONDOWN, 1, 2));
        assert!(RECORDED.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
    }
}

fn own_icon(size: i32) -> HICON {
    use std::os::windows::ffi::OsStrExt;
    let Some(path) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("leila.ico"))).filter(|p| p.is_file()) else {
        return HICON::default();
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe { LoadImageW(None, PCWSTR(wide.as_ptr()), IMAGE_ICON, size, size, LR_LOADFROMFILE) }
        .map(|h| HICON(h.0))
        .unwrap_or_default()
}

fn make_window(width: u32, height: u32) -> windows::core::Result<HWND> {
    const CLASS: PCWSTR = w!("leila");
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: own_icon(32),
            hIconSm: own_icon(16),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(windows::Win32::Graphics::Gdi::GetStockObject(windows::Win32::Graphics::Gdi::BLACK_BRUSH).0),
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
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("Leila"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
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

pub(crate) fn is_nvidia_blackwell_description(description: &str) -> bool {
    let upper = description.to_ascii_uppercase();
    if upper.contains("BLACKWELL") {
        return true;
    }
    if upper.contains("QUADRO")
        || upper.contains("RTX 5000")
        || upper
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w == "ADA")
    {
        return false;
    }
    upper.contains("RTX 50")
}

pub(crate) fn is_pre_ada_nvidia_adapter(vendor_id: u32, device_id: u32, description: &str) -> bool {
    if vendor_id != 0x10de {
        return false;
    }
    if device_id != 0 {
        return matches!(
            device_id,
            0x1e00..=0x1fff
                | 0x2080..=0x20ff
                | 0x2180..=0x21ff
                | 0x2200..=0x22ff
                | 0x2400..=0x25ff
        );
    }
    let upper = description.to_ascii_uppercase();
    if upper.contains("BLACKWELL")
        || upper.contains("RTX 40")
        || upper.contains("RTX 50")
        || upper.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "ADA")
    {
        return false;
    }
    upper.contains("GTX 16")
        || upper.contains("RTX 20")
        || upper.contains("RTX 30")
        || upper.contains("TITAN RTX")
        || upper.contains("QUADRO RTX")
        || upper
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| matches!(w, "A100" | "A10" | "A30" | "A40"))
        || upper
            .match_indices("RTX A")
            .any(|(i, m)| upper.as_bytes().get(i + m.len()).is_some_and(u8::is_ascii_digit))
}

#[cfg(test)]
mod pre_ada_nvidia_tests {
    use super::is_pre_ada_nvidia_adapter;

    #[test]
    fn is_pre_ada_nvidia_adapter_identifies_turing_and_ampere_only() {
        for (device_id, name) in [
            (0x1e04, "NVIDIA GeForce RTX 2080 Ti"),
            (0x1f08, "NVIDIA GeForce RTX 2060"),
            (0x20b0, "NVIDIA A100-SXM4-40GB"),
            (0x2182, "NVIDIA GeForce GTX 1660 Ti"),
            (0x2208, "NVIDIA GeForce RTX 3080 Ti"),
            (0x2230, "NVIDIA RTX A6000"),
            (0x2420, "NVIDIA GeForce RTX 3080 Ti Laptop GPU"),
            (0x2484, "NVIDIA GeForce RTX 3070"),
            (0x2503, "NVIDIA GeForce RTX 3060"),
        ] {
            assert!(is_pre_ada_nvidia_adapter(0x10de, device_id, name), "{device_id:#x} {name}");
        }

        for (device_id, name) in [
            (0x2684, "NVIDIA GeForce RTX 4090"),
            (0x2704, "NVIDIA GeForce RTX 4080"),
            (0x2782, "NVIDIA GeForce RTX 4070 Ti"),
            (0x2882, "NVIDIA GeForce RTX 4060"),
            (0x2b85, "NVIDIA GeForce RTX 5090"),
            (0x2c05, "NVIDIA GeForce RTX 5070 Ti"),
        ] {
            assert!(!is_pre_ada_nvidia_adapter(0x10de, device_id, name), "{device_id:#x} {name}");
        }

        assert!(!is_pre_ada_nvidia_adapter(0x1002, 0x744c, "AMD Radeon RX 7900 XTX"));
        assert!(!is_pre_ada_nvidia_adapter(0x8086, 0xe20b, "Intel(R) Arc(TM) B580 Graphics"));

        assert!(is_pre_ada_nvidia_adapter(0x10de, 0, "NVIDIA GeForce GTX 1660 SUPER"));
        assert!(is_pre_ada_nvidia_adapter(0x10de, 0, "NVIDIA A100"));
        assert!(is_pre_ada_nvidia_adapter(0x10de, 0, "NVIDIA GeForce RTX 3080 Ti Laptop GPU"));
        assert!(is_pre_ada_nvidia_adapter(0x10de, 0, "NVIDIA GeForce RTX 2070 SUPER"));
        assert!(is_pre_ada_nvidia_adapter(0x10de, 0, "NVIDIA RTX A5000"));
        assert!(!is_pre_ada_nvidia_adapter(0x10de, 0, "NVIDIA GeForce RTX 4080"));
        assert!(!is_pre_ada_nvidia_adapter(0x10de, 0, "NVIDIA GeForce RTX 5090"));
        assert!(!is_pre_ada_nvidia_adapter(0x10de, 0, "NVIDIA RTX 4000 Ada Generation"));
    }
}

#[cfg(test)]
mod borderless_tests {
    use super::{Borderless, PerMonitorDpiAwareness, borderless_height};

    #[test]
    fn per_monitor_dpi_scope_restores_the_thread_context() {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetThreadDpiAwarenessContext() -> isize;
            fn AreDpiAwarenessContextsEqual(first: isize, second: isize) -> i32;
        }
        unsafe {
            let before = GetThreadDpiAwarenessContext();
            {
                let _scope = PerMonitorDpiAwareness::enter();
                let current = GetThreadDpiAwarenessContext();
                assert_ne!(current, 0);
                assert_ne!(AreDpiAwarenessContextsEqual(current, -4), 0);
            }
            let after = GetThreadDpiAwarenessContext();
            assert_ne!(AreDpiAwarenessContextsEqual(before, after), 0);
        }
    }

    fn short(exact: bool, composed: bool, wine: bool) -> bool {
        Borderless {
            exact,
            composed,
            wine,
        }
        .stays_short()
    }

    #[test]
    fn a_tall_short_window_covers_the_last_row_instead_of_leaving_it_uncovered() {
        assert_eq!(borderless_height(1440, true, false), 1439, "short as before");
        assert_eq!(borderless_height(1440, true, true), 1441, "LEILA_BORDERLESS_TALL: one pixel past the monitor");
        assert_eq!(borderless_height(1440, false, true), 1440, "an exact window is unchanged");
        assert_eq!(borderless_height(1440, false, false), 1440);
    }

    #[test]
    fn windows_keeps_a_pixel_off_only_for_composed_flip() {
        assert!(short(false, true, false));
        assert!(!short(false, false, false));
        assert!(!short(true, true, false));
    }

    #[test]
    fn wine_covers_its_monitor_exactly() {
        assert!(!short(false, true, true));
        assert!(!short(false, false, true));
        assert!(!short(true, true, true));
    }
}

#[cfg(test)]
mod target_views_and_card_before_tests {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

    use super::{RTV_CACHE_SLOTS, RTV_PIN_WINDOW, ViewSlotCache, dsv_desc_key, rtv_desc_key};

    #[test]
    fn view_slot_cache_hits_and_reuses_slots() {
        let mut cache: ViewSlotCache<u32, 8, 4> = ViewSlotCache::new();
        let (s1, hit1) = cache.lookup_or_alloc(10);
        assert!(!hit1);
        let (s2, hit2) = cache.lookup_or_alloc(20);
        assert!(!hit2);
        assert_ne!(s1, s2);

        let (s1_again, hit1_again) = cache.lookup_or_alloc(10);
        assert!(hit1_again);
        assert_eq!(s1_again, s1);
    }

    #[test]
    fn view_slot_cache_never_evicts_recently_hit_slot_within_same_draw_batch() {
        let mut cache: ViewSlotCache<u32, RTV_CACHE_SLOTS, RTV_PIN_WINDOW> = ViewSlotCache::new();
        for k in 0..RTV_CACHE_SLOTS as u32 {
            let (slot, hit) = cache.lookup_or_alloc(k);
            assert!(!hit);
            assert_eq!(slot, k as usize);
        }
        let mut batch_slots = Vec::new();
        let (s0, hit0) = cache.lookup_or_alloc(0);
        assert!(hit0);
        assert_eq!(s0, 0);
        batch_slots.push(s0);
        for extra in 1000..1007u32 {
            let (s, hit) = cache.lookup_or_alloc(extra);
            assert!(!hit);
            assert!(!batch_slots.contains(&s), "batch slot {s} collided with earlier MRT handle {batch_slots:?}");
            batch_slots.push(s);
        }
    }

    #[test]
    fn view_slot_cache_epoch_clear_preserves_recent_slot_pins() {
        let mut cache: ViewSlotCache<u32, RTV_CACHE_SLOTS, RTV_PIN_WINDOW> = ViewSlotCache::new();
        let mut batch_slots = Vec::new();
        for i in 0..8u32 {
            cache.clear();
            let (s, hit) = cache.lookup_or_alloc(i);
            assert!(!hit);
            assert!(!batch_slots.contains(&s), "mid-draw epoch clear overwrote earlier MRT slot {s}");
            batch_slots.push(s);
        }
    }

    #[test]
    fn rtv_and_dsv_desc_keys_ignore_union_tail_bytes_and_distinguish_fields() {
        let mut rtv_a = D3D12_RENDER_TARGET_VIEW_DESC {
            Format: DXGI_FORMAT(28),
            ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut rtv_b = rtv_a;
        rtv_b.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_RTV {
            MipSlice: 1,
            FirstArraySlice: 99,
            ArraySize: 77,
            PlaneSlice: 0,
        };
        rtv_a.Anonymous.Texture2D = D3D12_TEX2D_RTV { MipSlice: 1, PlaneSlice: 0 };
        rtv_b.Anonymous.Texture2D = D3D12_TEX2D_RTV { MipSlice: 1, PlaneSlice: 0 };
        assert_eq!(rtv_desc_key(&rtv_a), rtv_desc_key(&rtv_b));

        rtv_b.Anonymous.Texture2D.MipSlice = 2;
        assert_ne!(rtv_desc_key(&rtv_a), rtv_desc_key(&rtv_b));

        let mut dsv_a = D3D12_DEPTH_STENCIL_VIEW_DESC {
            Format: DXGI_FORMAT(40),
            ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
            Flags: D3D12_DSV_FLAG_NONE,
            ..Default::default()
        };
        let mut dsv_b = dsv_a;
        dsv_b.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_DSV {
            MipSlice: 0,
            FirstArraySlice: 55,
            ArraySize: 12,
        };
        dsv_a.Anonymous.Texture2D = D3D12_TEX2D_DSV { MipSlice: 0 };
        dsv_b.Anonymous.Texture2D = D3D12_TEX2D_DSV { MipSlice: 0 };
        assert_eq!(dsv_desc_key(&dsv_a), dsv_desc_key(&dsv_b));

        dsv_b.Flags = D3D12_DSV_FLAG_READ_ONLY_DEPTH;
        assert_ne!(dsv_desc_key(&dsv_a), dsv_desc_key(&dsv_b));
    }
}

#[cfg(test)]
mod lazy_touch_and_submit_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn sparse_tile_mappings_order_copy_queue_work() {
        use crate::sparse::TileUpdate;
        let operations = |update, sync| {
            let calls = std::cell::RefCell::new(Vec::new());
            let record = |name| calls.borrow_mut().push(name);
            Host::send_tile_mappings(
                update,
                sync,
                || record("wait for copies"),
                || record("order graphics after compute"),
                || record("mark graphics send"),
                || record("update tile mappings"),
            );
            calls.into_inner()
        };
        assert_eq!(
            operations(TileUpdate::Unmap, false),
            ["wait for copies", "order graphics after compute", "update tile mappings"]
        );
        assert_eq!(
            operations(TileUpdate::MapGeometry, false),
            ["mark graphics send", "update tile mappings"]
        );
        assert_eq!(
            operations(TileUpdate::Unmap, true),
            ["wait for copies", "order graphics after compute", "update tile mappings"]
        );
        assert_eq!(
            operations(TileUpdate::MapGeometry, true),
            ["wait for copies", "mark graphics send", "update tile mappings"]
        );
        assert_eq!(
            operations(TileUpdate::Map, true),
            ["mark graphics send", "update tile mappings"]
        );
    }

    fn linear_push_declared(out: &mut Vec<(usize, Vec<(usize, usize)>)>, key: usize, range: (usize, usize)) {
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some((_, ranges)) => {
                if !ranges.contains(&range) {
                    ranges.push(range);
                }
            }
            None => out.push((key, vec![range])),
        }
    }

    #[test]
    fn declared_writes_dedup_matches_linear_reference() {
        let fixed = [
            (0x100usize, (0usize, 64usize)),
            (0x200, (128, 256)),
            (0x100, (0, 64)),
            (0x100, (0, 128)),
            (0x300, (64, 96)),
            (0x200, (128, 256)),
            (0x200, (512, 640)),
            (0x100, (256, 512)),
        ];
        let mut fast: Vec<(usize, Vec<(usize, usize)>)> = Vec::new();
        let mut by_key: FastMap<usize, usize> = FastMap::default();
        let mut linear: Vec<(usize, Vec<(usize, usize)>)> = Vec::new();
        for &(key, range) in &fixed {
            push_declared_range(&mut fast, &mut by_key, key, || key, range);
            linear_push_declared(&mut linear, key, range);
        }
        assert_eq!(fast, linear);

        let mut seed: u64 = 0x5EED_CAFE_BABE_1234;
        let mut next = || -> usize {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        let mut fast_fuzz: Vec<(usize, Vec<(usize, usize)>)> = Vec::new();
        let mut by_key_fuzz: FastMap<usize, usize> = FastMap::default();
        let mut linear_fuzz: Vec<(usize, Vec<(usize, usize)>)> = Vec::new();
        for _ in 0..300 {
            let key = 0x1000 + (next() % 17) * 8;
            let addr = (next() % 12) * 64;
            let len = ((next() % 4) + 1) * 64;
            let range = (addr, addr + len);
            push_declared_range(&mut fast_fuzz, &mut by_key_fuzz, key, || key, range);
            linear_push_declared(&mut linear_fuzz, key, range);
        }
        assert_eq!(fast_fuzz, linear_fuzz);
    }

    #[test]
    fn flight_touch_pending_materializes_lazily_and_caches() {
        let touch = FlightTouch::Pending {
            noted: PreludeNotes { moves: vec![11, 22], read: vec![33, 44] },
            from: 42,
            built: std::sync::OnceLock::new(),
        };
        match &touch {
            FlightTouch::Pending { built, .. } => assert!(built.get().is_none()),
            FlightTouch::Ready(_) => panic!("expected Pending"),
        }
        let calls = AtomicUsize::new(0);
        let first = touch.get_or_build(|noted, from| {
            calls.fetch_add(1, Ordering::Relaxed);
            Touch::of(&[], None, noted, from)
        });
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(first.from, 42);
        assert!(first.textures.get(&11).is_some_and(|u| u.bracket && !u.write));
        assert!(first.textures.get(&22).is_some_and(|u| u.bracket && !u.write));
        assert!(first.fills.contains(&33));
        assert!(first.fills.contains(&44));

        let second = touch.get_or_build(|_, _| panic!("builder must not run twice"));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(std::ptr::eq(first, second));
    }

    #[test]
    fn flight_touch_ready_returns_without_invoking_builder() {
        let touch = FlightTouch::Ready(Box::new(Touch { from: 99, ..Touch::default() }));
        let got = touch.get_or_build(|_, _| panic!("Ready touch must not invoke builder"));
        assert_eq!(got.from, 99);
    }

    #[test]
    fn clone_step_shadow_returns_none_for_out_of_bounds() {
        assert!(clone_step_shadow(&[], 0, 0).is_none());
    }
}

#[cfg(test)]
pub(crate) mod wait_test_support;

#[cfg(test)]
mod switch_tests {
    const EXPECT: &str = "LEILA_SWITCH_TEST_EXPECT";

    const SWITCHES: [&str; 2] = ["LEILA_D3D12_DRED", "LEILA_NAME_OBJECTS"];

    fn child(value: &str, expect: &str) -> Result<(), String> {
        let mut command =
            std::process::Command::new(std::env::current_exe().expect("this test binary"));
        command
            .args([
                "--exact",
                "host::switch_tests::set_switches_read_by_their_words",
                "--test-threads=1",
            ])
            .env(EXPECT, expect);
        for name in SWITCHES {
            command.env(name, value);
        }
        let out = command.output().expect("the test binary started again");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if out.status.success() && said.contains("1 passed;") {
            Ok(())
        } else {
            Err(said)
        }
    }

    #[test]
    fn set_switches_read_by_their_words() {
        match std::env::var(EXPECT).as_deref() {
            Ok("on") => {
                assert!(super::dred_on(), "LEILA_D3D12_DRED");
                assert!(super::names_on(), "LEILA_NAME_OBJECTS");
            }
            Ok("off") => {
                assert!(!super::dred_on(), "LEILA_D3D12_DRED");
                assert!(!super::names_on(), "LEILA_NAME_OBJECTS");
            }
            Ok(other) => panic!("{EXPECT} is {other:?}"),
            Err(_) => {
                for value in ["0", "off", "false", "no", ""] {
                    child(value, "off")
                        .unwrap_or_else(|said| panic!("{value:?} did not read as off:\n{said}"));
                }
                for value in ["1", "on"] {
                    child(value, "on")
                        .unwrap_or_else(|said| panic!("{value:?} did not read as on:\n{said}"));
                }
            }
        }
    }
}

#[cfg(test)]
mod timing_switch_tests {
    const EXPECT: &str = "LEILA_SWITCH_TEST_EXPECT";

    fn child(value: &str, expect: &str) -> Result<(), String> {
        let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args([
                "--exact",
                "host::timing_switch_tests::timing_reads_its_words",
                "--test-threads=1",
            ])
            .env(EXPECT, expect)
            .env("LEILA_GPU_TIMING", value)
            .output()
            .expect("the test binary started again");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if out.status.success() && said.contains("1 passed;") {
            Ok(())
        } else {
            Err(said)
        }
    }

    #[test]
    fn timing_reads_its_words() {
        match std::env::var(EXPECT).as_deref() {
            Ok("on") => {
                assert!(super::timing_on(), "timing_on");
                assert!(!super::late(), "late");
            }
            Ok("off") => {
                assert!(!super::timing_on(), "timing_on");
                assert!(super::late(), "late");
            }
            Ok(other) => panic!("{EXPECT} is {other:?}"),
            Err(_) => {
                for value in ["0", "off", "false", "no", ""] {
                    child(value, "off")
                        .unwrap_or_else(|said| panic!("{value:?} did not read as off:\n{said}"));
                }
                for value in ["1", "on"] {
                    child(value, "on")
                        .unwrap_or_else(|said| panic!("{value:?} did not read as on:\n{said}"));
                }
            }
        }
    }
}

#[cfg(test)]
mod initialized_host_tests {
    use super::{HOST, initialized, late, settle_for_fence};
    use std::sync::OnceLock;

    #[test]
    fn early_fence_wait_does_not_create_a_host() {
        super::alone_in_process::alone(
            module_path!(),
            "early_fence_wait_does_not_create_a_host",
            &[("LEILA_GPU_TIMING", "0")],
            || {
                assert!(late());
                assert!(HOST.get().is_none());
                settle_for_fence();
                assert!(HOST.get().is_none(), "a CPU fence wait initialized D3D12");
            },
        );
    }

    #[test]
    fn optional_lookup_does_not_initialize_the_cell() {
        let cell = OnceLock::<Option<u8>>::new();
        assert_eq!(initialized(&cell), None);
        assert!(cell.get().is_none());
        cell.set(Some(7)).expect("set test host");
        assert_eq!(initialized(&cell), Some(&7));
    }
}

#[cfg(test)]
pub(crate) mod pix_test_support {
    use super::*;
    use std::ffi::c_void;
    use std::mem::{offset_of, size_of};
    use std::sync::Arc;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum MockListPixOp {
        SetMarker(String),
        BeginEvent(String),
        EndEvent,
        Close,
    }

    const VTBL_SLOTS: usize = size_of::<ID3D12GraphicsCommandList7_Vtbl>() / size_of::<*const ()>();
    const SLOT_ADD_REF: usize = 1;
    const SLOT_RELEASE: usize = 2;
    const SLOT_CLOSE: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, Close) / size_of::<*const ()>();
    const SLOT_OM_SET_RENDER_TARGETS: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, OMSetRenderTargets) / size_of::<*const ()>();
    const SLOT_SET_MARKER: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, SetMarker) / size_of::<*const ()>();
    const SLOT_BEGIN_EVENT: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, BeginEvent) / size_of::<*const ()>();
    const SLOT_END_EVENT: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, EndEvent) / size_of::<*const ()>();

    #[repr(C)]
    struct MockD3D12List {
        vtbl: *const [*const (); VTBL_SLOTS],
        refs: AtomicU32,
        ops: Arc<Mutex<Vec<MockListPixOp>>>,
        failures: Arc<Mutex<Vec<String>>>,
    }

    pub(crate) struct MockListLog {
        pub(crate) ops: Arc<Mutex<Vec<MockListPixOp>>>,
        pub(crate) failures: Arc<Mutex<Vec<String>>>,
    }

    static UNEXPECTED_MOCK_CALLS: AtomicU32 = AtomicU32::new(0);

    impl MockListLog {
        pub(crate) fn assert_no_failures(&self) {
            let failures = self.failures.lock().unwrap_or_else(|e| e.into_inner());
            assert!(
                failures.is_empty(),
                "mock D3D12 command list failures: {failures:?}"
            );
            assert_eq!(
                UNEXPECTED_MOCK_CALLS.load(Ordering::Relaxed),
                0,
                "unexpected D3D12 command list vtable call in unit test"
            );
        }
    }

    fn decode_wide_arg(metadata: u32, data: *const c_void, size: u32) -> Result<String, String> {
        if metadata != 0 {
            return Err(format!(
                "host list must forward UTF-16LE (metadata 0), got {metadata}"
            ));
        }
        if data.is_null() || size < 2 || !size.is_multiple_of(2) {
            return Err(format!(
                "invalid wide marker buffer: is_null={}, size={size}",
                data.is_null()
            ));
        }
        let units = unsafe { std::slice::from_raw_parts(data.cast::<u16>(), (size / 2) as usize) };
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        Ok(String::from_utf16_lossy(&units[..end]))
    }

    unsafe extern "system" fn mock_add_ref(this: *mut c_void) -> u32 {
        let obj = unsafe { &*this.cast::<MockD3D12List>() };
        obj.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn mock_release(this: *mut c_void) -> u32 {
        let obj = unsafe { &*this.cast::<MockD3D12List>() };
        let prev = obj.refs.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            drop(unsafe { Box::from_raw(this.cast::<MockD3D12List>()) });
        }
        prev - 1
    }

    unsafe extern "system" fn mock_close(this: *mut c_void) -> windows::core::HRESULT {
        let obj = unsafe { &*this.cast::<MockD3D12List>() };
        obj.ops
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(MockListPixOp::Close);
        windows::core::HRESULT(0)
    }

    unsafe extern "system" fn mock_om_set_render_targets(
        _this: *mut c_void,
        _num: u32,
        _rtvs: *const D3D12_CPU_DESCRIPTOR_HANDLE,
        _single_handle: i32,
        _dsv: *const D3D12_CPU_DESCRIPTOR_HANDLE,
    ) {
    }

    unsafe extern "system" fn mock_set_marker(
        this: *mut c_void,
        metadata: u32,
        data: *const c_void,
        size: u32,
    ) {
        let obj = unsafe { &*this.cast::<MockD3D12List>() };
        match decode_wide_arg(metadata, data, size) {
            Ok(text) => obj
                .ops
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(MockListPixOp::SetMarker(text)),
            Err(err) => obj
                .failures
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("SetMarker: {err}")),
        }
    }

    unsafe extern "system" fn mock_begin_event(
        this: *mut c_void,
        metadata: u32,
        data: *const c_void,
        size: u32,
    ) {
        let obj = unsafe { &*this.cast::<MockD3D12List>() };
        match decode_wide_arg(metadata, data, size) {
            Ok(text) => obj
                .ops
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(MockListPixOp::BeginEvent(text)),
            Err(err) => obj
                .failures
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("BeginEvent: {err}")),
        }
    }

    unsafe extern "system" fn mock_end_event(this: *mut c_void) {
        let obj = unsafe { &*this.cast::<MockD3D12List>() };
        obj.ops
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(MockListPixOp::EndEvent);
    }

    unsafe extern "system" fn mock_unexpected(this: *mut c_void) -> usize {
        UNEXPECTED_MOCK_CALLS.fetch_add(1, Ordering::Relaxed);
        if !this.is_null() {
            let obj = unsafe { &*this.cast::<MockD3D12List>() };
            obj.failures
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push("unexpected D3D12 command list vtable call in unit test".to_owned());
        }
        0
    }

    const fn build_mock_vtbl() -> [*const (); VTBL_SLOTS] {
        let mut t = [mock_unexpected as *const (); VTBL_SLOTS];
        t[SLOT_ADD_REF] = mock_add_ref as *const ();
        t[SLOT_RELEASE] = mock_release as *const ();
        t[SLOT_CLOSE] = mock_close as *const ();
        t[SLOT_OM_SET_RENDER_TARGETS] = mock_om_set_render_targets as *const ();
        t[SLOT_SET_MARKER] = mock_set_marker as *const ();
        t[SLOT_BEGIN_EVENT] = mock_begin_event as *const ();
        t[SLOT_END_EVENT] = mock_end_event as *const ();
        t
    }

    #[repr(C)]
    struct SyncVtbl([*const (); VTBL_SLOTS]);
    unsafe impl Sync for SyncVtbl {}

    static MOCK_VTBL: SyncVtbl = SyncVtbl(build_mock_vtbl());

    pub(crate) fn mock_host_list() -> (HostList, MockListLog) {
        let ops = Arc::new(Mutex::new(Vec::new()));
        let failures = Arc::new(Mutex::new(Vec::new()));
        let raw = Box::into_raw(Box::new(MockD3D12List {
            vtbl: &raw const MOCK_VTBL.0,
            refs: AtomicU32::new(2),
            ops: Arc::clone(&ops),
            failures: Arc::clone(&failures),
        }));
        let list = unsafe { ID3D12GraphicsCommandList::from_raw(raw.cast()) };
        let list7 = unsafe { ID3D12GraphicsCommandList7::from_raw(raw.cast()) };
        let host_list = HostList {
            list,
            list7,
            list9: None,
            compute: false,
            bundles: Default::default(),
            deferred: Mutex::default(),
            held_lately: std::array::from_fn(|_| std::sync::atomic::AtomicUsize::new(0)),
            scratch: Mutex::default(),
            named: Mutex::default(),
            private: Mutex::default(),
            entries: Mutex::default(),
            away: Mutex::default(),
            has_away: std::sync::atomic::AtomicBool::new(false),
            has_barrier: std::sync::atomic::AtomicBool::new(false),
            own_work: std::sync::atomic::AtomicBool::new(false),
            pending_barriers: Mutex::default(),
            has_pending_barriers: std::sync::atomic::AtomicBool::new(false),
            reads: Mutex::default(),
            has_reads: std::sync::atomic::AtomicBool::new(false),
            last: std::sync::atomic::AtomicU8::new(crate::waits::NOTHING),
            plain_run: std::sync::atomic::AtomicU8::new(0),
            twin_sync: Mutex::default(),
            has_twin_sync: std::sync::atomic::AtomicBool::new(false),
            cut_units: std::sync::atomic::AtomicU64::new(0),
            title: false,
            dirty: std::sync::atomic::AtomicBool::new(false),
            twins: Mutex::default(),
            pass_state: std::sync::atomic::AtomicBool::new(false),
            uses_changed: std::sync::atomic::AtomicU64::new(0),
            texture_writes: std::sync::atomic::AtomicU64::new(0),
            prelude: OnceLock::new(),
            behind: OnceLock::new(),
            leases: Mutex::new([None, None, None]),
            pipelines: Mutex::default(),
            shared_pipelines: Mutex::default(),
            budget: OnceLock::new(),
            card_budget: OnceLock::new(),
            indirect_args: Mutex::default(),
            card_constants: Mutex::default(),
            card_reads: Mutex::default(),
            rt_read: std::sync::atomic::AtomicBool::new(false),
            rt_write: std::sync::atomic::AtomicBool::new(false),
            repeat: std::sync::atomic::AtomicU8::new(0),
            hudless: std::sync::atomic::AtomicU64::new(0),
            card_fills: Mutex::default(),
            card_declared: Mutex::default(),
            card_closed: Mutex::default(),
            id: std::sync::atomic::AtomicU64::new(fresh_id()),
            refresh_epoch: std::sync::atomic::AtomicU64::new(0),
            _alive: Counted::new(),
            queries: crate::query::OnList::default(),
            zones: crate::cardzones::OnList::default(), drawstat: crate::drawstat::OnList::default(),
            notes: Mutex::default(),
            pix_depth: AtomicU32::new(0),
            #[cfg(feature = "diagnostics")]
            stamps: OnceLock::new(),
            #[cfg(feature = "diagnostics")]
            barrier_marks: Mutex::default(),
        };
        (host_list, MockListLog { ops, failures })
    }

    #[test]
    fn table_constant_fills_clear_on_title_memory_writes() {
        let (list, _log) = mock_host_list();
        let key = (0x1000usize, 64usize);
        list.deferred().table_constants.insert(key, 0xABCD, 256);
        assert_eq!(list.deferred().table_constants.get(key), Some((0xABCD, 256)));
        list.defer_copy(std::ptr::null_mut(), std::ptr::null(), 64, StepFrom::FillTable);
        assert_eq!(list.deferred().table_constants.get(key), None);
        list.deferred().table_constants.insert(key, 0xABCD, 256);
        list.defer(|| {});
        assert_eq!(list.deferred().table_constants.get(key), None);
        list.deferred().table_constants.insert(key, 0xABCD, 256);
        list.deferred().table_constants.insert((0x1000, 128), 0xABCD, 512);
        assert_eq!(list.deferred().table_constants.get((0x1000, 128)), Some((0xABCD, 512)));
        list.deferred().table_constants.clear();
        assert_eq!(list.deferred().table_constants.get(key), None);
    }

    #[test]
    fn host_list_pix_depth_tracks_scopes_and_balances_unclosed_begins_on_close() {
        let (host_list, log) = mock_host_list();
        assert_eq!(host_list.pix_depth(), 0);

        host_list.pix_end_event();
        assert_eq!(host_list.pix_depth(), 0);
        assert!(log.ops.lock().unwrap().is_empty());

        host_list.pix_begin_event("Frame");
        host_list.pix_set_marker("Checkpoint");
        host_list.pix_begin_event("GBuffer");
        host_list.pix_begin_event("Opaque");
        assert_eq!(host_list.pix_depth(), 3);

        host_list.pix_end_event();
        assert_eq!(host_list.pix_depth(), 2);

        host_list.close();
        assert_eq!(host_list.pix_depth(), 0);
        log.assert_no_failures();
        assert_eq!(
            *log.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::SetMarker("Checkpoint".to_owned()),
                MockListPixOp::BeginEvent("GBuffer".to_owned()),
                MockListPixOp::BeginEvent("Opaque".to_owned()),
                MockListPixOp::EndEvent,
                MockListPixOp::EndEvent,
                MockListPixOp::EndEvent,
                MockListPixOp::Close,
            ]
        );
    }

    #[test]
    fn skippable_after_steps_guards_barriers_queries_and_preserves_untouched() {
        let (mut host_list, _log) = mock_host_list();
        assert!(!host_list.is_title());
        assert!(host_list.untouched());
        assert!(host_list.skippable_after_steps());

        host_list.mark_title();
        assert!(host_list.is_title());

        host_list.noted_barrier();
        assert!(host_list.untouched());
        assert!(!host_list.skippable_after_steps());

        host_list.clear();
        assert!(host_list.skippable_after_steps());

        host_list.queries().mark_touched_for_test();
        assert!(host_list.untouched());
        assert!(!host_list.skippable_after_steps());

        crate::query::reset(&host_list);
        assert!(host_list.skippable_after_steps());
    }
}

#[cfg(test)]
mod nvidia_driver_version_tests {
    use super::Host;

    #[test]
    fn decodes_the_public_version_from_the_umd_build_components() {
        assert_eq!(
            Host::nvidia_driver_version_from_umd(0x0020_0000_000f_1dcc),
            57_628
        );
        assert_eq!(
            Host::nvidia_driver_version_from_umd(0x001f_0000_000f_1209),
            54_617
        );
        assert_eq!(
            Host::nvidia_driver_version_from_umd(0x0020_0000_0010_0680),
            61_664
        );
    }
}

#[cfg(test)]
mod fault_address_tests {
    use super::*;

    #[test]
    fn a_fault_cut_to_48_bits_reads_as_the_sign_extended_address() {
        assert_eq!(
            sign_extended_fault(0xb802_1004_0000),
            Some(0xffff_b802_1004_0000)
        );
        assert_eq!(
            sign_extended_fault(0x8000_0000_0000),
            Some(0xffff_8000_0000_0000)
        );
        assert_eq!(sign_extended_fault(0xffff_ffff_ffff), Some(u64::MAX));
    }

    #[test]
    fn other_faults_are_taken_as_they_are() {
        for va in [
            0x1_2345_6000,
            0x7fff_ffff_ffff,
            0xffff_b802_1004_0000,
            0x1_8000_0000_0000,
        ] {
            assert_eq!(sign_extended_fault(va), None, "{va:#x}");
        }
    }

    #[test]
    fn the_extended_fault_lands_inside_the_source_it_was_cut_from() {
        let source = (0xffff_b802_1000_0000, 0x10_0000);
        let raw = 0xb802_1004_0000;
        assert!(fault_in(raw, source).ends_with("below its source)"));
        let va = sign_extended_fault(raw).unwrap_or(raw);
        assert_eq!(fault_in(va, source), " (fault at source +0x40000)");
    }
}

fn dedup_buffers_by_key<T>(
    buffers: impl IntoIterator<Item = T>,
    mut key_of: impl FnMut(&T) -> usize,
    mut bytes_of: impl FnMut(&T) -> usize,
) -> (Vec<T>, usize) {
    let mut seen = FastSet::default();
    let mut unique = Vec::new();
    let mut total_bytes = 0usize;
    for buffer in buffers {
        if seen.insert(key_of(&buffer)) {
            total_bytes = total_bytes.saturating_add(bytes_of(&buffer));
            unique.push(buffer);
        }
    }
    (unique, total_bytes)
}

fn retire_unique_upload_buffers(buffers: impl IntoIterator<Item = ID3D12Resource>) {
    let (unique, bytes) = dedup_buffers_by_key(
        buffers,
        |b| b.as_raw() as usize,
        |b| {
            usize::try_from(unsafe { b.GetDesc() }.Width).unwrap_or(usize::MAX)
        },
    );
    if !unique.is_empty() {
        retire_release(bytes, unique);
    }
}

#[cfg(test)]
mod mips_retire_batch_tests {
    use super::dedup_buffers_by_key;

    #[test]
    fn deduplicates_upload_buffers_and_counts_unique_bytes_once() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        struct Buf {
            ptr: usize,
            bytes: usize,
        }

        let arena_a = Buf { ptr: 0x1000, bytes: 32 << 20 };
        let own_b = Buf { ptr: 0x2000, bytes: 12 << 20 };
        let arena_c = Buf { ptr: 0x3000, bytes: 32 << 20 };

        let input = [arena_a, arena_a, own_b, arena_a, arena_c, own_b];
        let (unique, total_bytes) = dedup_buffers_by_key(input, |b| b.ptr, |b| b.bytes);

        assert_eq!(unique, vec![arena_a, own_b, arena_c]);
        assert_eq!(total_bytes, (32 + 12 + 32) << 20);

        let (empty, empty_bytes) = dedup_buffers_by_key(Vec::<Buf>::new(), |b| b.ptr, |b| b.bytes);
        assert!(empty.is_empty());
        assert_eq!(empty_bytes, 0);
    }
}

#[inline]
fn with_graphics_lock_for<R>(lock: Option<&Mutex<()>>, queue: usize, f: impl FnOnce() -> R) -> R {
    match lock {
        Some(lock) if queue == crate::queues::GRAPHICS => {
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            f()
        }
        _ => f(),
    }
}

fn env_switch(env_val: Option<&str>) -> Option<bool> {
    match env_val.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => Some(true),
        Some("0" | "off" | "false" | "no") => Some(false),
        _ => None,
    }
}

fn graphics_queue_lock_for_vendor(vendor_id: u32, env_val: Option<&str>) -> bool {
    env_switch(env_val).unwrap_or(vendor_id == NVIDIA_VENDOR_ID)
}

const NVIDIA_VENDOR_ID: u32 = 0x10de;

#[cfg(test)]
mod vendor_switch_tests {
    use super::{AMD_VENDOR_ID, NVIDIA_VENDOR_ID, graphics_queue_lock_for_vendor};
    const INTEL: u32 = 0x8086;

    #[test]
    fn graphics_queue_lock_is_nvidia_only_unless_overridden() {
        assert!(graphics_queue_lock_for_vendor(NVIDIA_VENDOR_ID, None));
        assert!(!graphics_queue_lock_for_vendor(AMD_VENDOR_ID, None));
        assert!(!graphics_queue_lock_for_vendor(INTEL, None));
        assert!(!graphics_queue_lock_for_vendor(0, Some("bogus")));
        assert!(graphics_queue_lock_for_vendor(AMD_VENDOR_ID, Some(" 1 ")));
        assert!(!graphics_queue_lock_for_vendor(NVIDIA_VENDOR_ID, Some("0")));
    }
}

#[cfg(test)]
mod graphics_queue_lock_tests {
    use super::with_graphics_lock_for;
    use std::sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn graphics_queue_lock_serializes_graphics_and_present_without_blocking_compute() {
        let lock = Arc::new(Mutex::new(()));
        let in_critical = Arc::new(AtomicUsize::new(0));
        let overlap = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(Barrier::new(3));

        let mut handles = Vec::new();
        for _ in 0..2 {
            let lock = Arc::clone(&lock);
            let in_critical = Arc::clone(&in_critical);
            let overlap = Arc::clone(&overlap);
            let start = Arc::clone(&start);
            handles.push(std::thread::spawn(move || {
                start.wait();
                for _ in 0..2000 {
                    with_graphics_lock_for(Some(&lock), crate::queues::GRAPHICS, || {
                        if in_critical.fetch_add(1, Ordering::AcqRel) != 0 {
                            overlap.fetch_add(1, Ordering::Relaxed);
                        }
                        std::hint::black_box(0usize);
                        in_critical.fetch_sub(1, Ordering::AcqRel);
                    });
                }
            }));
        }

        let compute_done = Arc::new(AtomicUsize::new(0));
        {
            let lock = Arc::clone(&lock);
            let start = Arc::clone(&start);
            let compute_done = Arc::clone(&compute_done);
            handles.push(std::thread::spawn(move || {
                start.wait();
                for _ in 0..2000 {
                    with_graphics_lock_for(Some(&lock), crate::queues::COMPUTE, || {
                        compute_done.fetch_add(1, Ordering::Relaxed);
                    });
                }
            }));
        }

        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(overlap.load(Ordering::Relaxed), 0);
        assert_eq!(compute_done.load(Ordering::Relaxed), 2000);
    }
}

pub fn nvidia_card() -> bool {
    host_if_initialized().and_then(Host::adapter_identity).is_some_and(|(vendor, ..)| vendor == NVIDIA_VENDOR_ID)
}

pub fn radeon_card() -> bool {
    host_if_initialized().is_some_and(Host::is_amd)
}

pub fn full_window_helps() -> bool {
    host_if_initialized().is_some_and(|h| {
        h.is_discrete_nvidia() && !h.upload_heaps_supported() && crate::nvapi::whole_card_seen(&h.device)
    })
}

pub fn card_writes_offered() -> bool {
    host_if_initialized().is_some_and(|h| !h.is_uma() && (h.upload_heaps_supported() || h.is_discrete_nvidia()))
}

pub fn whole_card_written() -> bool {
    static WHOLE: OnceLock<bool> = OnceLock::new();
    if let Some(&whole) = WHOLE.get() {
        return whole;
    }
    let Some(h) = host_if_initialized() else { return false };
    *WHOLE.get_or_init(|| {
        let whole = !h.is_uma() && (h.upload_heaps_supported() || h.is_discrete_nvidia() && crate::nvapi::whole_card_seen(&h.device));
        tracing::info!(whole, "whether the processor writes all of the card's memory (Resizable BAR)");
        whole
    })
}

pub(crate) fn card_said() -> Option<String> {
    let (vendor, device, name) = host_if_initialized()?.adapter_identity()?;
    Some(format!("{} ({vendor:04x}:{device:04x})", name.trim()))
}

const INTEL_VENDOR_ID: u32 = 0x8086;

static HOST_INTEL_VENDOR: AtomicBool = AtomicBool::new(false);
static HOST_INTEL: AtomicBool = AtomicBool::new(false);
static HOST_INTEL_XE_HPG: AtomicBool = AtomicBool::new(false);

pub(crate) fn is_intel_vendor() -> bool {
    HOST_INTEL_VENDOR.load(Ordering::Relaxed)
}

pub(crate) fn is_intel() -> bool {
    HOST_INTEL.load(Ordering::Relaxed)
}

pub(crate) fn is_intel_xe_hpg() -> bool {
    HOST_INTEL_XE_HPG.load(Ordering::Relaxed)
}

fn is_xe_hpg_device(vendor: u32, device_id: u32) -> bool {
    vendor == INTEL_VENDOR_ID && matches!(device_id & 0xff00, 0x5600 | 0x7d00)
}

#[allow(dead_code)]
fn is_battlemage_device(vendor: u32, device_id: u32) -> bool {
    vendor == INTEL_VENDOR_ID && matches!(device_id & 0xff00, 0xe200 | 0x6400)
}

fn intel_background_work_off(switch_on: bool, intel_windows: bool) -> bool {
    switch_on && intel_windows
}

#[cfg(test)]
mod intel_device_tests {
    use super::{INTEL_VENDOR_ID, is_battlemage_device, is_xe_hpg_device};

    #[test]
    fn alchemist_and_xe_lpg_devices_are_recognised() {
        assert!(is_xe_hpg_device(INTEL_VENDOR_ID, 0x56a0));
        assert!(is_xe_hpg_device(INTEL_VENDOR_ID, 0x56a1));
        assert!(is_xe_hpg_device(INTEL_VENDOR_ID, 0x56a2));
        assert!(is_xe_hpg_device(INTEL_VENDOR_ID, 0x7d55));
        assert!(is_xe_hpg_device(INTEL_VENDOR_ID, 0x7d51));
        assert!(!is_xe_hpg_device(INTEL_VENDOR_ID, 0xe20b));
        assert!(!is_xe_hpg_device(INTEL_VENDOR_ID, 0x64a0));
        assert!(!is_xe_hpg_device(0x10de, 0x56a2));
    }

    #[test]
    fn battlemage_and_lunar_lake_devices_are_recognised() {
        assert!(is_battlemage_device(INTEL_VENDOR_ID, 0xe20b));
        assert!(is_battlemage_device(INTEL_VENDOR_ID, 0xe20c));
        assert!(is_battlemage_device(INTEL_VENDOR_ID, 0x64a0));
        assert!(!is_battlemage_device(INTEL_VENDOR_ID, 0x56a1));
        assert!(!is_battlemage_device(INTEL_VENDOR_ID, 0x7d55));
        assert!(!is_battlemage_device(0x10de, 0xe20b));
    }

    #[test]
    fn background_work_off_is_opt_in_and_intel_windows_only() {
        use super::intel_background_work_off;
        assert!(intel_background_work_off(true, true));
        assert!(!intel_background_work_off(true, false), "other hosts");
        assert!(!intel_background_work_off(false, true), "switch off");
    }
}

const AMD_VENDOR_ID: u32 = 0x1002;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AmdGen {
    Rdna1,
    Rdna2,
    Rdna3,
    Rdna4,
}

fn amd_generation(vendor: u32, device: u32) -> Option<AmdGen> {
    if vendor != AMD_VENDOR_ID {
        return None;
    }
    match device {
        0x7310..=0x737f => Some(AmdGen::Rdna1),
        0x73a0..=0x73ff | 0x7420..=0x743f => Some(AmdGen::Rdna2),
        0x7440..=0x749f => Some(AmdGen::Rdna3),
        0x7500..=0x75ff => Some(AmdGen::Rdna4),
        _ => None,
    }
}

fn rdna2_workarounds(generation: Option<AmdGen>, byte_offset_views: bool) -> bool {
    match generation {
        Some(AmdGen::Rdna2) => true,
        Some(AmdGen::Rdna3 | AmdGen::Rdna4) => false,
        Some(AmdGen::Rdna1) | None => !byte_offset_views,
    }
}

#[cfg(test)]
mod amd_generation_tests {
    use super::{AmdGen, amd_generation, rdna2_workarounds};

    #[test]
    fn generations_by_device_id() {
        assert_eq!(amd_generation(0x1002, 0x73ff), Some(AmdGen::Rdna2));
        assert_eq!(amd_generation(0x1002, 0x73ef), Some(AmdGen::Rdna2));
        assert_eq!(amd_generation(0x1002, 0x73bf), Some(AmdGen::Rdna2));
        assert_eq!(amd_generation(0x1002, 0x73df), Some(AmdGen::Rdna2));
        assert_eq!(amd_generation(0x1002, 0x743f), Some(AmdGen::Rdna2));
        assert_eq!(amd_generation(0x1002, 0x731f), Some(AmdGen::Rdna1));
        assert_eq!(amd_generation(0x1002, 0x744c), Some(AmdGen::Rdna3));
        assert_eq!(amd_generation(0x1002, 0x7480), Some(AmdGen::Rdna3));
        assert_eq!(amd_generation(0x1002, 0x7550), Some(AmdGen::Rdna4));
        assert_eq!(amd_generation(0x1002, 0x7590), Some(AmdGen::Rdna4));
        assert_eq!(amd_generation(0x1002, 0x15bf), None);
        assert_eq!(amd_generation(0x10de, 0x73ff), None);
    }

    #[test]
    fn rdna2_workarounds_follow_the_card_then_the_driver() {
        assert!(rdna2_workarounds(Some(AmdGen::Rdna2), true));
        assert!(rdna2_workarounds(Some(AmdGen::Rdna2), false));
        assert!(!rdna2_workarounds(Some(AmdGen::Rdna3), false));
        assert!(!rdna2_workarounds(Some(AmdGen::Rdna4), false));
        assert!(rdna2_workarounds(None, false));
        assert!(!rdna2_workarounds(None, true));
        assert!(rdna2_workarounds(Some(AmdGen::Rdna1), false));
        assert!(!rdna2_workarounds(Some(AmdGen::Rdna1), true));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopySubmissionPath {
    SingleListGlobalBarrier,
    SeparateExecutePerRun,
}

fn copy_enhanced_barrier_for_vendor(vendor_id: u32, env_val: Option<&str>) -> bool {
    let is_amd = vendor_id == AMD_VENDOR_ID;
    match env_val.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => true,
        Some("0" | "off" | "false" | "no") => false,
        _ => !is_amd,
    }
}

fn copy_submission_path(
    opt: bool,
    run_count: usize,
    allow_enhanced_barrier: bool,
) -> CopySubmissionPath {
    if opt && allow_enhanced_barrier && run_count > 1 {
        CopySubmissionPath::SingleListGlobalBarrier
    } else {
        CopySubmissionPath::SeparateExecutePerRun
    }
}

#[cfg(test)]
mod copy_enhanced_barrier_tests {
    use super::{AMD_VENDOR_ID, CopySubmissionPath, copy_enhanced_barrier_for_vendor, copy_submission_path};

    const NVIDIA_VENDOR_ID: u32 = 0x10de;
    const INTEL_VENDOR_ID: u32 = 0x8086;

    #[test]
    fn multi_adapter_decisions_stay_independent_and_pick_expected_submission_paths() {
        let nv_allow = copy_enhanced_barrier_for_vendor(NVIDIA_VENDOR_ID, None);
        let amd_allow = copy_enhanced_barrier_for_vendor(AMD_VENDOR_ID, None);
        let intel_allow = copy_enhanced_barrier_for_vendor(INTEL_VENDOR_ID, None);
        assert!(nv_allow);
        assert!(!amd_allow);
        assert!(intel_allow);

        assert_eq!(
            copy_submission_path(true, 3, amd_allow),
            CopySubmissionPath::SeparateExecutePerRun
        );
        assert_eq!(
            copy_submission_path(true, 3, nv_allow),
            CopySubmissionPath::SingleListGlobalBarrier
        );
        assert_eq!(
            copy_submission_path(true, 3, intel_allow),
            CopySubmissionPath::SingleListGlobalBarrier
        );
        assert_eq!(
            copy_submission_path(true, 2, copy_enhanced_barrier_for_vendor(AMD_VENDOR_ID, None)),
            CopySubmissionPath::SeparateExecutePerRun
        );
        assert_eq!(
            copy_submission_path(true, 2, copy_enhanced_barrier_for_vendor(NVIDIA_VENDOR_ID, None)),
            CopySubmissionPath::SingleListGlobalBarrier
        );
    }

    #[test]
    fn single_run_or_disabled_batching_always_uses_separate_submissions() {
        for allow in [false, true] {
            assert_eq!(
                copy_submission_path(true, 0, allow),
                CopySubmissionPath::SeparateExecutePerRun
            );
            assert_eq!(
                copy_submission_path(true, 1, allow),
                CopySubmissionPath::SeparateExecutePerRun
            );
            assert_eq!(
                copy_submission_path(false, 4, allow),
                CopySubmissionPath::SeparateExecutePerRun
            );
        }
    }

    #[test]
    fn explicit_enable_overrides_amd_default_and_selects_barrier_path() {
        for raw in ["1", "on", " TRUE ", "Yes"] {
            let amd = copy_enhanced_barrier_for_vendor(AMD_VENDOR_ID, Some(raw));
            let nv = copy_enhanced_barrier_for_vendor(NVIDIA_VENDOR_ID, Some(raw));
            assert_eq!(
                copy_submission_path(true, 2, amd),
                CopySubmissionPath::SingleListGlobalBarrier,
                "failed for {raw:?}"
            );
            assert_eq!(
                copy_submission_path(true, 2, nv),
                CopySubmissionPath::SingleListGlobalBarrier,
                "failed for {raw:?}"
            );
        }
    }

    #[test]
    fn explicit_disable_overrides_non_amd_default_and_forces_separate_path() {
        for raw in ["0", "off", " False ", "NO"] {
            let amd = copy_enhanced_barrier_for_vendor(AMD_VENDOR_ID, Some(raw));
            let nv = copy_enhanced_barrier_for_vendor(NVIDIA_VENDOR_ID, Some(raw));
            assert_eq!(
                copy_submission_path(true, 2, amd),
                CopySubmissionPath::SeparateExecutePerRun,
                "failed for {raw:?}"
            );
            assert_eq!(
                copy_submission_path(true, 2, nv),
                CopySubmissionPath::SeparateExecutePerRun,
                "failed for {raw:?}"
            );
        }
    }

    #[test]
    fn empty_or_unknown_values_fall_back_to_vendor_default() {
        for raw in ["", "   ", "maybe", "2"] {
            assert!(!copy_enhanced_barrier_for_vendor(AMD_VENDOR_ID, Some(raw)), "failed for {raw:?}");
            assert!(copy_enhanced_barrier_for_vendor(NVIDIA_VENDOR_ID, Some(raw)), "failed for {raw:?}");
        }
    }
}

#[cfg(test)]
mod twin_sync_tests {
    use super::{TwinSync, TwinSyncTracker};

    fn region(depth: usize, colour: usize, mips: [u32; 2], slices: [u32; 2]) -> TwinSync {
        TwinSync { depth, colour, mips, slices }
    }

    #[test]
    fn twin_sync_regions_cover_contained_ranges_and_nothing_else() {
        let whole = TwinSync::for_copy(10, 20, crate::barriers::WHOLE, [4, 2, 1], false).unwrap();
        assert_eq!(whole, region(10, 20, [0, 4], [0, 2]));
        let sub = TwinSync::for_copy(10, 20, [0, 2, 0, 1, 0, 1], [4, 2, 1], false).unwrap();
        assert!(whole.covers(sub));
        assert!(!sub.covers(whole));
        assert!(!sub.covers(region(11, 20, [0, 2], [0, 1])));
        assert!(!sub.covers(region(10, 21, [0, 2], [0, 1])));
        assert!(!sub.covers(region(10, 20, [1, 3], [0, 1])));
        let flat = TwinSync::for_copy(10, 20, [5, 0, 0, 0, 0, 0], [4, 2, 1], false).unwrap();
        assert_eq!(flat, region(10, 20, [1, 2], [1, 2]));
        assert!(TwinSync::for_copy(10, 20, crate::barriers::WHOLE, [4, 2, 1], true).is_none());
        assert!(TwinSync::for_copy(10, 20, [8, 0, 0, 0, 0, 0], [4, 2, 1], false).is_none());
        assert!(TwinSync::for_copy(10, 20, [0, 4, 0, 2, 0, 2], [4, 2, 1], false).is_none());
        assert!(TwinSync::for_copy(10, 20, [0, 4, 0, 2, 0, 0], [4, 2, 1], false).is_none());
    }

    #[test]
    fn twin_sync_extends_by_one_adjacent_strip_only() {
        let old = region(1, 2, [0, 2], [0, 2]);
        let grew_mips = region(1, 2, [0, 3], [0, 2]);
        assert_eq!(old.extend(grew_mips), Some((region(1, 2, [0, 3], [0, 2]), [2, 1, 0, 2, 0, 1])));
        let grew_slices = region(1, 2, [0, 2], [0, 3]);
        assert_eq!(old.extend(grew_slices), Some((region(1, 2, [0, 2], [0, 3]), [0, 2, 2, 1, 0, 1])));
        let lower = region(1, 2, [2, 4], [0, 2]).extend(region(1, 2, [0, 4], [0, 2]));
        assert_eq!(lower, Some((region(1, 2, [0, 4], [0, 2]), [0, 2, 0, 2, 0, 1])));
        let lower_slices = region(1, 2, [0, 2], [2, 4]).extend(region(1, 2, [0, 2], [0, 4]));
        assert_eq!(lower_slices, Some((region(1, 2, [0, 2], [0, 4]), [0, 2, 0, 2, 0, 1])));
        assert_eq!(
            old.extend(region(1, 2, [0, 4], [0, 2])),
            Some((region(1, 2, [0, 4], [0, 2]), [2, 2, 0, 2, 0, 1]))
        );
        assert!(old.extend(region(1, 2, [0, 3], [0, 3])).is_none());
        assert!(old.extend(region(3, 2, [0, 3], [0, 2])).is_none());
        assert!(old.extend(region(1, 2, [0, 2], [0, 2])).is_none());
    }

    #[test]
    fn tracker_forgets_only_pairs_of_a_written_resource() {
        let mut tracker = TwinSyncTracker::default();
        let a = region(10, 20, [0, 4], [0, 2]);
        let b = region(30, 40, [0, 4], [0, 2]);
        tracker.record(a);
        tracker.record(b);
        assert!(tracker.covers(a) && tracker.covers(b));
        tracker.invalidate_resource(10);
        assert!(!tracker.covers(a));
        assert!(tracker.covers(b), "a write to another pair keeps its proof");
        tracker.invalidate_resource(40);
        assert!(!tracker.covers(b) && tracker.is_empty());
    }
}

#[cfg(test)]
mod prelude_batch_tests {
    use super::{PreludeBatch, prelude_batch_saved};

    #[test]
    fn prelude_batch_saves_only_extra_executes() {
        assert_eq!(prelude_batch_saved(0), 0);
        assert_eq!(prelude_batch_saved(1), 0);
        assert_eq!(prelude_batch_saved(2), 1);
        assert_eq!(prelude_batch_saved(3), 2);
    }

    #[test]
    fn prelude_batch_keeps_order_when_on_and_sends_at_once_when_off() {
        let mut batch: PreludeBatch<u32> = PreludeBatch::default();
        assert_eq!(batch.push(1, false), Some(1));
        assert!(batch.is_empty());
        assert_eq!(batch.push(1, true), None);
        assert_eq!(batch.push(2, true), None);
        assert_eq!(batch.push(3, true), None);
        assert!(!batch.is_empty());
        assert_eq!(batch.take(), vec![1, 2, 3]);
        assert!(batch.is_empty());
        assert!(batch.take().is_empty());
    }
}

fn resolve_layouts_for_read_copy(
    shape: [u32; 3],
    submitted: &[([u32; 6], u32)],
    in_list: &[([u32; 6], u32)],
    fallback_layout: u32,
) -> Vec<([u32; 6], u32)> {
    if in_list.is_empty() {
        if !submitted.is_empty() && submitted.iter().all(|&(_, l)| crate::barriers::is_read_layout(l)) {
            return submitted.to_vec();
        }
        return vec![(crate::barriers::WHOLE, fallback_layout)];
    }
    let [mips, slices, planes] = shape;
    let total = (mips * slices * planes) as usize;
    let mut all: Option<u32> = None;
    let mut each: Vec<u32> = Vec::new();
    let starts_whole = in_list[0].0[1] == 0 && in_list[0].0[0] == u32::MAX;
    if !starts_whole {
        if submitted.len() == 1 && submitted[0].0 == crate::barriers::WHOLE {
            let seed = if crate::barriers::is_read_layout(submitted[0].1) {
                submitted[0].1
            } else {
                fallback_layout
            };
            all = Some(seed);
        } else {
            each = vec![fallback_layout; total];
            for &(sub, l) in submitted {
                if sub[1] == 0
                    && (sub[0] as usize) < each.len()
                    && crate::barriers::is_read_layout(l)
                {
                    each[sub[0] as usize] = l;
                }
            }
        }
    }
    for &(sub, layout) in in_list {
        if sub[1] == 0 && sub[0] == u32::MAX {
            all = Some(layout);
            each.clear();
            continue;
        }
        if each.is_empty() {
            let base = all.unwrap_or(fallback_layout);
            if base == layout {
                continue;
            }
            each = vec![base; total];
            all = None;
        }
        if sub[1] == 0 {
            if let Some(slot) = each.get_mut(sub[0] as usize) {
                *slot = layout;
            }
        } else {
            for plane in sub[4]..(sub[4] + sub[5]).min(planes) {
                for slice in sub[2]..(sub[2] + sub[3]).min(slices) {
                    for mip in sub[0]..(sub[0] + sub[1]).min(mips) {
                        let idx = (mip + slice * mips + plane * mips * slices) as usize;
                        if let Some(slot) = each.get_mut(idx) {
                            *slot = layout;
                        }
                    }
                }
            }
        }
    }
    if !each.is_empty() {
        each.into_iter().enumerate().map(|(i, l)| ([i as u32, 0, 0, 0, 0, 0], l)).collect()
    } else {
        vec![(crate::barriers::WHOLE, all.unwrap_or(fallback_layout))]
    }
}

#[cfg(test)]
mod layouts_for_read_copy_tests {
    use super::resolve_layouts_for_read_copy;
    use crate::barriers::{LAYOUT_COMMON, LAYOUT_COPY_SOURCE, LAYOUT_SHADER_RESOURCE, WHOLE};

    const LAYOUT_GENERIC_READ: u32 = 1;
    const LAYOUT_RENDER_TARGET: u32 = 2;
    const LAYOUT_DIRECT_GENERIC_READ: u32 = 19;

    #[test]
    fn empty_in_list_uses_submitted_only_when_all_layouts_are_read() {
        let submitted = vec![(WHOLE, LAYOUT_DIRECT_GENERIC_READ)];
        assert_eq!(
            resolve_layouts_for_read_copy([1, 1, 1], &submitted, &[], LAYOUT_SHADER_RESOURCE),
            vec![(WHOLE, LAYOUT_DIRECT_GENERIC_READ)],
        );
        let per_sub = vec![
            ([0, 0, 0, 0, 0, 0], LAYOUT_GENERIC_READ),
            ([1, 0, 0, 0, 0, 0], LAYOUT_SHADER_RESOURCE),
        ];
        assert_eq!(
            resolve_layouts_for_read_copy([2, 1, 1], &per_sub, &[], LAYOUT_COMMON),
            per_sub,
        );
        let stale_write = vec![(WHOLE, LAYOUT_RENDER_TARGET)];
        assert_eq!(
            resolve_layouts_for_read_copy([1, 1, 1], &stale_write, &[], LAYOUT_SHADER_RESOURCE),
            vec![(WHOLE, LAYOUT_SHADER_RESOURCE)],
        );
        let mixed_write = vec![
            ([0, 0, 0, 0, 0, 0], LAYOUT_RENDER_TARGET),
            ([1, 0, 0, 0, 0, 0], LAYOUT_GENERIC_READ),
        ];
        assert_eq!(
            resolve_layouts_for_read_copy([2, 1, 1], &mixed_write, &[], LAYOUT_SHADER_RESOURCE),
            vec![(WHOLE, LAYOUT_SHADER_RESOURCE)],
        );
    }

    #[test]
    fn in_list_replay_guards_stale_writes_and_tracks_subresource_ranges() {
        assert_eq!(
            resolve_layouts_for_read_copy(
                [2, 1, 1],
                &[(WHOLE, LAYOUT_RENDER_TARGET)],
                &[(WHOLE, LAYOUT_SHADER_RESOURCE)],
                LAYOUT_COMMON,
            ),
            vec![(WHOLE, LAYOUT_SHADER_RESOURCE)],
        );
        let submitted = vec![
            ([0, 0, 0, 0, 0, 0], LAYOUT_RENDER_TARGET),
            ([1, 0, 0, 0, 0, 0], LAYOUT_GENERIC_READ),
            ([2, 0, 0, 0, 0, 0], LAYOUT_RENDER_TARGET),
        ];
        let in_list = vec![([0, 0, 0, 0, 0, 0], LAYOUT_COPY_SOURCE)];
        assert_eq!(
            resolve_layouts_for_read_copy([3, 1, 1], &submitted, &in_list, LAYOUT_SHADER_RESOURCE),
            vec![
                ([0, 0, 0, 0, 0, 0], LAYOUT_COPY_SOURCE),
                ([1, 0, 0, 0, 0, 0], LAYOUT_GENERIC_READ),
                ([2, 0, 0, 0, 0, 0], LAYOUT_SHADER_RESOURCE),
            ],
        );
        let range = [1, 1, 0, 2, 0, 1];
        assert_eq!(
            resolve_layouts_for_read_copy(
                [2, 2, 1],
                &[(WHOLE, LAYOUT_RENDER_TARGET)],
                &[(range, LAYOUT_GENERIC_READ)],
                LAYOUT_SHADER_RESOURCE,
            ),
            vec![
                ([0, 0, 0, 0, 0, 0], LAYOUT_SHADER_RESOURCE),
                ([1, 0, 0, 0, 0, 0], LAYOUT_GENERIC_READ),
                ([2, 0, 0, 0, 0, 0], LAYOUT_SHADER_RESOURCE),
                ([3, 0, 0, 0, 0, 0], LAYOUT_GENERIC_READ),
            ],
        );
    }
}

#[cfg(test)]
mod in_air_seqlock_tests {
    use super::{flights_write, in_air_changed, in_air_disjoint};
    use std::sync::Mutex;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn seqlock_bounds_match_written_ranges_and_clear_to_disjoint() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        in_air_changed(&[], &[]);
        assert!(in_air_disjoint(0x1000, 0x2000));
        assert!(!flights_write(0x1000, 0x2000));

        in_air_changed(&[(0x2000, 0x3000), (0x5000, 0x6000)], &[(1, 0x2000, 0x3000)]);
        assert!(in_air_disjoint(0x1000, 0x2000));
        assert!(in_air_disjoint(0x6000, 0x7000));
        assert!(!flights_write(0x1000, 0x2000));
        assert!(!flights_write(0x6000, 0x7000));

        assert!(!in_air_disjoint(0x3000, 0x5000));
        assert!(!flights_write(0x3000, 0x5000));

        assert!(!in_air_disjoint(0x2800, 0x2900));
        assert!(flights_write(0x2800, 0x2900));
        assert!(flights_write(0x5F00, 0x6100));

        in_air_changed(&[], &[]);
        assert!(in_air_disjoint(0x2800, 0x2900));
        assert!(!flights_write(0x2800, 0x2900));
    }

    #[test]
    fn seqlock_handles_concurrent_readers_and_writer() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        in_air_changed(&[], &[]);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        assert!(!flights_write(0x100, 0x200));
                        let _ = flights_write(0x4000, 0x4100);
                    }
                })
            })
            .collect();
        for i in 0..2000usize {
            if i % 2 == 0 {
                in_air_changed(&[(0x4000, 0x5000)], &[(99, 0x4000, 0x5000)]);
            } else {
                in_air_changed(&[], &[]);
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for r in readers {
            r.join().expect("reader thread panicked");
        }
        in_air_changed(&[], &[]);
    }
}

#[cfg(test)]
mod shared_name_tests {
    use super::pix_test_support::mock_host_list;

    #[test]
    fn shared_names_read_as_copied_ones() {
        let (copied, _log) = mock_host_list();
        let (shared, _log) = mock_host_list();
        for name in ["b", "a", "c", "a"] {
            copied.used_pipeline(name);
            shared.used_shared_pipeline(&name.into());
        }
        copied.used_pipeline("[layer]");
        shared.used_pipeline("[layer]");
        let names = shared.pipeline_names();
        assert_eq!(names, copied.pipeline_names());
        assert_eq!(names.into_iter().collect::<Vec<_>>(), ["[layer]", "a", "b", "c"]);
    }
}
