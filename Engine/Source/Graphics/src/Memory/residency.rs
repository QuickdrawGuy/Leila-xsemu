use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::Foundation::{E_NOINTERFACE, E_NOTIMPL};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESIDENCY_PRIORITY, D3D12_RESIDENCY_PRIORITY_HIGH, D3D12_RESIDENCY_PRIORITY_LOW,
    ID3D12Device, ID3D12Device1, ID3D12Heap, ID3D12Pageable, ID3D12Resource,
};
use windows::core::Interface;

const PRIORITY_ELEVATED: D3D12_RESIDENCY_PRIORITY = D3D12_RESIDENCY_PRIORITY(0x9000_0000_u32 as i32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Priority {
    Critical,
    Elevated,
    Low,
}

impl Priority {
    #[inline]
    pub(crate) const fn raw(self) -> D3D12_RESIDENCY_PRIORITY {
        match self {
            Self::Critical => D3D12_RESIDENCY_PRIORITY_HIGH,
            Self::Elevated => PRIORITY_ELEVATED,
            Self::Low => D3D12_RESIDENCY_PRIORITY_LOW,
        }
    }

    #[cfg(test)]
    #[inline]
    const fn bucket(self) -> usize {
        match self {
            Self::Critical => 0,
            Self::Elevated => 1,
            Self::Low => 2,
        }
    }
}

#[cfg(test)]
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

static SUPPORTED: AtomicBool = AtomicBool::new(true);

#[inline]
pub(crate) const fn pool_heap_priority(one_heap: bool, heap: usize) -> Priority {
    if one_heap || heap != 1 { Priority::Critical } else { Priority::Elevated }
}

fn flag_on(value: Option<&std::ffi::OsStr>) -> bool {
    value
        .and_then(|v| v.to_str())
        .map(str::trim)
        .is_none_or(|v| {
            v != "0"
                && !v.eq_ignore_ascii_case("off")
                && !v.eq_ignore_ascii_case("false")
                && !v.eq_ignore_ascii_case("no")
        })
}

const SMALL_CARD_MAX_MB: u64 = 8704;

pub(crate) const fn is_small_card(own_mb: u64) -> bool {
    own_mb != 0 && own_mb <= SMALL_CARD_MAX_MB
}

static SMALL_CARD: AtomicBool = AtomicBool::new(false);

static OWN_MEMORY: AtomicU64 = AtomicU64::new(0);

pub(crate) fn set_small_card(on: bool) {
    SMALL_CARD.store(on, Ordering::Relaxed);
}

pub(crate) fn set_own_memory(own: u64) {
    OWN_MEMORY.store(own, Ordering::Relaxed);
}

fn small_card_off() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_RESIDENCY_SMALL_CARD_OFF"))
}

#[cfg_attr(not(test), allow(dead_code))]
fn enabled_for(asked: Option<&std::ffi::OsStr>, small_card: bool, small_card_off: bool) -> bool {
    if asked.is_none() && small_card && small_card_off {
        false
    } else {
        flag_on(asked)
    }
}

fn decide(own: u64) -> bool {
    let asked = std::env::var_os("LEILA_RESIDENCY_PRIORITY");
    let on = if asked.is_none() && small_card_off() && is_small_card(own >> 20) {
        false
    } else {
        on_by_card(asked.as_deref(), own)
    };
    tracing::info!(
        on,
        own_mb = own >> 20,
        "residency: WDDM tiered residency priorities (LEILA_RESIDENCY_PRIORITY; unset: on only on cards over 12.5 GiB, \
         where they cost no memory that matters)"
    );
    on
}

static ON: OnceLock<bool> = OnceLock::new();

pub(crate) fn enabled_on(device: &ID3D12Device) -> bool {
    *ON.get_or_init(|| decide(own_memory(device)))
}

#[inline]
pub(crate) fn enabled() -> bool {
    *ON.get_or_init(|| {
        let own = {
            let stored = OWN_MEMORY.load(Ordering::Relaxed);
            if stored != 0 { stored } else { crate::host::host_if_initialized().map_or(0, |h| h.adapter_memory()) }
        };
        decide(own)
    })
}

const PRIORITY_DEFAULT_MAX: u64 = 12_800 << 20;

fn on_by_card(asked: Option<&std::ffi::OsStr>, own: u64) -> bool {
    match asked {
        Some(v) => flag_on(Some(v)),
        None => own == 0 || own > PRIORITY_DEFAULT_MAX,
    }
}

fn own_memory(device: &ID3D12Device) -> u64 {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
    unsafe {
        CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter>(device.GetAdapterLuid()))
            .and_then(|a| a.GetDesc())
            .map_or(0, |d| d.DedicatedVideoMemory as u64)
    }
}

#[inline]
pub(crate) const fn for_texture_flags(flags: u32) -> Option<Priority> {
    const ALLOW_RENDER_TARGET: u32 = 1;
    const ALLOW_DEPTH_STENCIL: u32 = 2;
    const ALLOW_UNORDERED_ACCESS: u32 = 4;
    if flags & (ALLOW_RENDER_TARGET | ALLOW_DEPTH_STENCIL) != 0 {
        Some(Priority::Critical)
    } else if flags & ALLOW_UNORDERED_ACCESS != 0 {
        Some(Priority::Elevated)
    } else {
        None
    }
}

pub(crate) fn set_resource(device: &ID3D12Device, resource: &ID3D12Resource, priority: Priority) {
    if !enabled_on(device) || !SUPPORTED.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(pageable) = resource.cast::<ID3D12Pageable>() {
        set_pageable(device, &pageable, priority);
    }
}

pub(crate) fn set_heap(device: &ID3D12Device, heap: &ID3D12Heap, priority: Priority) {
    if !enabled_on(device) || !SUPPORTED.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(pageable) = heap.cast::<ID3D12Pageable>() {
        set_pageable(device, &pageable, priority);
    }
}

pub(crate) fn rank_target(device: &ID3D12Device, pageable: &ID3D12Pageable) {
    if crate::cardroom::ranked() && SUPPORTED.load(Ordering::Relaxed) {
        set_pageable(device, pageable, Priority::Critical);
    }
}

const IDLE_MS: u64 = 60_000;
const IDLE_FRAMES: u64 = 600;
const IDLE_LEAST: u64 = 1 << 20;

fn idle_low() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = leila_core::switch::on("LEILA_TARGET_IDLE_LOW");
        let on = asked && crate::evict::pages() && crate::evict::may();
        if asked {
            tracing::info!(on, "card memory: render targets unused for a minute leave a full card first (LEILA_TARGET_IDLE_LOW)");
        }
        on
    })
}

pub(crate) struct Idle {
    set: Box<dyn Fn(Priority) + Send + Sync>,
    bytes: u64,
    used: AtomicU64,
    low: AtomicBool,
}

static IDLES: std::sync::Mutex<Vec<std::sync::Weak<Idle>>> = std::sync::Mutex::new(Vec::new());
static RANKING: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Idle {
    fn new(bytes: u64, set: impl Fn(Priority) + Send + Sync + 'static) -> Idle {
        Idle { set: Box::new(set), bytes, used: AtomicU64::new(crate::host::moment()), low: AtomicBool::new(false) }
    }

    pub(crate) fn of(device: &ID3D12Device, pageable: &ID3D12Pageable, bytes: u64) -> Option<std::sync::Arc<Idle>> {
        if bytes < IDLE_LEAST || !idle_low() {
            return None;
        }
        let (device, pageable) = (device.clone(), pageable.clone());
        let idle = std::sync::Arc::new(Idle::new(bytes, move |priority| {
            if SUPPORTED.load(Ordering::Relaxed) {
                set_pageable(&device, &pageable, priority);
            }
        }));
        IDLES.lock().unwrap_or_else(|e| e.into_inner()).push(std::sync::Arc::downgrade(&idle));
        Some(idle)
    }

    pub(crate) fn touched(&self) {
        crate::host::note_used(&self.used);
        std::sync::atomic::fence(Ordering::SeqCst);
        if self.low.load(Ordering::SeqCst) {
            let _ranking = RANKING.lock().unwrap_or_else(|e| e.into_inner());
            if self.low.swap(false, Ordering::SeqCst) {
                (self.set)(Priority::Critical);
            }
        }
    }

    fn look(&self, idle: impl Fn(u64) -> bool) -> bool {
        if self.low.load(Ordering::Relaxed) || !idle(self.used.load(Ordering::SeqCst)) {
            return self.low.load(Ordering::Relaxed);
        }
        let _ranking = RANKING.lock().unwrap_or_else(|e| e.into_inner());
        self.low.store(true, Ordering::SeqCst);
        std::sync::atomic::fence(Ordering::SeqCst);
        if !idle(self.used.load(Ordering::SeqCst)) {
            self.low.store(false, Ordering::SeqCst);
            return false;
        }
        (self.set)(Priority::Low);
        true
    }
}

pub(crate) fn sweep_idle() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static SAID: AtomicU64 = AtomicU64::new(0);
    if !idle_low() {
        return;
    }
    let now = crate::host::now_ms();
    if now.saturating_sub(LAST.swap(now, Ordering::Relaxed)) < 1000 && now >= 1000 {
        return;
    }
    let live: Vec<_> = {
        let mut idles = IDLES.lock().unwrap_or_else(|e| e.into_inner());
        idles.retain(|i| i.strong_count() != 0);
        idles.iter().filter_map(std::sync::Weak::upgrade).collect()
    };
    let low = live.iter().filter(|i| i.look(|used| crate::host::long_ago(used, IDLE_MS, IDLE_FRAMES)));
    let (count, bytes) = low.fold((0, 0), |(n, b), i| (n + 1, b + i.bytes));
    if now.saturating_sub(SAID.load(Ordering::Relaxed)) >= 30_000 {
        SAID.store(now, Ordering::Relaxed);
        tracing::info!("card memory: {count} of {} render targets, {} MB, have the lowest rank now (LEILA_TARGET_IDLE_LOW)", live.len(), bytes >> 20);
    }
}

pub(crate) fn rank_with_targets(device: &ID3D12Device, heap: &ID3D12Heap) {
    if !SUPPORTED.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(pageable) = heap.cast::<ID3D12Pageable>() {
        set_pageable(device, &pageable, Priority::Critical);
    }
}

fn set_pageable(device: &ID3D12Device, pageable: &ID3D12Pageable, priority: Priority) {
    let Ok(device1) = device.cast::<ID3D12Device1>() else {
        if SUPPORTED.swap(false, Ordering::Relaxed) {
            tracing::info!("residency: ID3D12Device1 unavailable; leaving default residency priorities");
        }
        return;
    };
    let objects = [Some(pageable.clone())];
    let priorities = [priority.raw()];
    let result = unsafe { device1.SetResidencyPriority(1, objects.as_ptr(), priorities.as_ptr()) };
    match result {
        Ok(()) => {
            #[cfg(test)]
            COUNTS[priority.bucket()].fetch_add(1, Ordering::Relaxed);
        }
        Err(e) if e.code() == E_NOTIMPL || e.code() == E_NOINTERFACE => {
            if SUPPORTED.swap(false, Ordering::Relaxed) {
                tracing::info!(error = %e, "residency: SetResidencyPriority unsupported; leaving default priorities");
            }
        }
        Err(e) => {
            #[cfg(test)]
            COUNTS[3].fetch_add(1, Ordering::Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::debug!(error = %e, ?priority, "residency: SetResidencyPriority failed (said once)");
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn counts() -> [u64; 4] {
    [
        COUNTS[0].load(Ordering::Relaxed),
        COUNTS[1].load(Ordering::Relaxed),
        COUNTS[2].load(Ordering::Relaxed),
        COUNTS[3].load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod idle_tests {
    use std::sync::{Arc, Mutex};

    use super::{Idle, Priority};

    #[test]
    fn an_idle_target_is_ranked_low_and_high_again_at_its_next_use() {
        let ranks = Arc::new(Mutex::new(Vec::new()));
        let to = ranks.clone();
        let idle = Idle::new(4 << 20, move |p| to.lock().unwrap().push(p));
        idle.touched();
        assert!(!idle.look(|_| false));
        assert!(ranks.lock().unwrap().is_empty(), "in use: no rank is set at all");
        assert!(idle.look(|_| true) && idle.look(|_| true));
        idle.touched();
        idle.touched();
        assert_eq!(*ranks.lock().unwrap(), [Priority::Low, Priority::Critical]);
        let asked = std::cell::Cell::new(0);
        assert!(!idle.look(|_| asked.replace(asked.get() + 1) == 0));
        assert_eq!(ranks.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_target_in_use_never_ends_with_the_lowest_rank() {
        let last = Arc::new(Mutex::new(Priority::Critical));
        let to = last.clone();
        let idle = Arc::new(Idle::new(4 << 20, move |p| *to.lock().unwrap() = p));
        let other = idle.clone();
        let looks = std::thread::spawn(move || (0..20_000).for_each(|_| _ = other.look(|_| true)));
        (0..20_000).for_each(|_| idle.touched());
        looks.join().unwrap();
        idle.touched();
        assert_eq!(*last.lock().unwrap(), Priority::Critical);
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
        D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESIDENCY_PRIORITY_HIGH,
        D3D12_RESIDENCY_PRIORITY_LOW, D3D12_RESIDENCY_PRIORITY_MAXIMUM, D3D12_RESIDENCY_PRIORITY_MINIMUM,
        D3D12_RESIDENCY_PRIORITY_NORMAL, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12CreateDevice, ID3D12Device,
        ID3D12Heap, ID3D12Resource,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

    use super::{
        Priority, counts, enabled_for, flag_on, for_texture_flags, is_small_card, on_by_card, set_heap,
        set_resource,
    };

    #[test]
    fn small_card_residency_default_off_only_when_asked_and_never_overrides_the_switch() {
        let unset: Option<&OsStr> = None;
        assert!(enabled_for(unset, false, false));
        assert!(enabled_for(unset, true, false));
        assert!(!enabled_for(unset, true, true));
        assert!(enabled_for(unset, false, true));
        assert!(enabled_for(Some(OsStr::new("1")), true, true));
        assert!(!enabled_for(Some(OsStr::new("0")), false, true));
        assert!(is_small_card(6144));
        assert!(is_small_card(8192));
        assert!(is_small_card(8704));
        assert!(!is_small_card(8705));
        assert!(!is_small_card(16384));
        assert!(!is_small_card(0));
    }

    #[test]
    fn priorities_are_off_by_default_on_cards_of_12_gb_or_less() {
        const MB: u64 = 1 << 20;
        assert!(!on_by_card(None, 8_192 * MB), "8 GB");
        assert!(!on_by_card(None, 8_188 * MB), "8 GB (RTX 2070)");
        assert!(!on_by_card(None, 10_240 * MB), "10 GB");
        assert!(!on_by_card(None, 12_282 * MB), "12 GB");
        assert!(on_by_card(None, 16_303 * MB), "16 GB");
        assert!(on_by_card(None, 0), "unknown");
        assert!(on_by_card(Some(OsStr::new("1")), 8_188 * MB), "asked on");
        assert!(on_by_card(Some(OsStr::new("on")), 12_282 * MB), "asked on");
        assert!(!on_by_card(Some(OsStr::new("0")), 16_303 * MB), "asked off");
        assert!(!on_by_card(Some(OsStr::new("off")), 24_576 * MB), "asked off");
    }

    #[test]
    fn env_flag_defaults_on_and_respects_disable_values() {
        assert!(flag_on(None));
        assert!(flag_on(Some(OsStr::new(""))));
        assert!(flag_on(Some(OsStr::new("1"))));
        assert!(flag_on(Some(OsStr::new("on"))));
        assert!(flag_on(Some(OsStr::new("true"))));
        for off in ["0", "off", "OFF", "false", "FALSE", "no", "NO", " 0 ", "off\r\n", "\tfalse "] {
            assert!(!flag_on(Some(OsStr::new(off))), "{off:?} should disable residency priorities");
        }
    }

    #[test]
    fn priority_ordering_stays_within_d3d12_guaranteed_range() {
        let min = D3D12_RESIDENCY_PRIORITY_MINIMUM.0 as u32;
        let low = Priority::Low.raw().0 as u32;
        let normal = D3D12_RESIDENCY_PRIORITY_NORMAL.0 as u32;
        let elevated = Priority::Elevated.raw().0 as u32;
        let critical = Priority::Critical.raw().0 as u32;
        let max = D3D12_RESIDENCY_PRIORITY_MAXIMUM.0 as u32;

        assert_eq!(low, D3D12_RESIDENCY_PRIORITY_LOW.0 as u32);
        assert_eq!(critical, D3D12_RESIDENCY_PRIORITY_HIGH.0 as u32);
        assert!(min < low);
        assert!(low < normal);
        assert!(normal < elevated);
        assert!(elevated < critical);
        assert!(critical < max);
    }

    #[test]
    fn pool_heap_priorities_match_the_tier_policy() {
        use super::pool_heap_priority;
        assert_eq!(pool_heap_priority(false, 0), Priority::Critical, "render targets and depth");
        assert_eq!(pool_heap_priority(false, 1), Priority::Elevated, "other textures");
        assert_eq!(pool_heap_priority(false, 2), Priority::Critical, "buffers");
        for heap in 0..3 {
            assert_eq!(pool_heap_priority(true, heap), Priority::Critical, "one heap holds every kind");
        }
    }

    #[test]
    fn texture_flags_classify_targets_uavs_and_read_only_textures() {
        assert_eq!(for_texture_flags(0), None);
        assert_eq!(for_texture_flags(0x8), None);
        assert_eq!(for_texture_flags(0x1), Some(Priority::Critical));
        assert_eq!(for_texture_flags(0x2), Some(Priority::Critical));
        assert_eq!(for_texture_flags(0x1 | 0x4), Some(Priority::Critical));
        assert_eq!(for_texture_flags(0x2 | 0x4), Some(Priority::Critical));
        assert_eq!(for_texture_flags(0x4), Some(Priority::Elevated));
    }

    #[test]
    #[ignore = "requires a D3D12 device"]
    fn set_residency_priority_succeeds_for_all_tiers_on_hardware() {
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("D3D12CreateDevice failed");
        let device = device.expect("D3D12 device missing");

        let before = counts();

        let default_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let uav_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 65536,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut uav_buf: Option<ID3D12Resource> = None;
        unsafe {
            device.CreateCommittedResource(
                &default_heap,
                D3D12_HEAP_FLAG_NONE,
                &uav_desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut uav_buf,
            )
        }
        .expect("CreateCommittedResource (default) failed");
        set_resource(&device, uav_buf.as_ref().unwrap(), Priority::Elevated);

        let upload_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let upload_desc = D3D12_RESOURCE_DESC { Flags: Default::default(), ..uav_desc };
        let mut upload_buf: Option<ID3D12Resource> = None;
        unsafe {
            device.CreateCommittedResource(
                &upload_heap,
                D3D12_HEAP_FLAG_NONE,
                &upload_desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut upload_buf,
            )
        }
        .expect("CreateCommittedResource (upload) failed");
        set_resource(&device, upload_buf.as_ref().unwrap(), Priority::Low);

        let heap_desc = D3D12_HEAP_DESC {
            SizeInBytes: 65536,
            Properties: default_heap,
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut card_heap: Option<ID3D12Heap> = None;
        unsafe { device.CreateHeap(&heap_desc, &mut card_heap) }.expect("CreateHeap failed");
        set_heap(&device, card_heap.as_ref().unwrap(), Priority::Critical);

        let after = counts();
        assert_eq!(after[0] - before[0], 1, "Critical heap priority should succeed");
        assert_eq!(after[1] - before[1], 1, "Elevated resource priority should succeed");
        assert_eq!(after[2] - before[2], 1, "Low resource priority should succeed");
        assert_eq!(after[3] - before[3], 0, "no SetResidencyPriority errors expected");
    }
}
