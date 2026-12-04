use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use crate::inplace::PlacementBacking;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
static PRESSURED: AtomicBool = AtomicBool::new(false);
static HEADROOM: AtomicU64 = AtomicU64::new(u64::MAX);

pub(crate) fn memory_status() -> Option<MEMORYSTATUSEX> {
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) } != 0;
    #[cfg(test)]
    if let Some(said) = crate::host::FREE_RAM_SAID
        .load(Ordering::Relaxed)
        .checked_sub(1)
    {
        status.ullAvailPhys = said;
    }
    ok.then_some(status)
}

pub(crate) fn available_commit(status: &MEMORYSTATUSEX) -> u64 {
    status.ullAvailPageFile.saturating_add(commit_growth(status))
}

fn commit_growth(status: &MEMORYSTATUSEX) -> u64 {
    static OFF: OnceLock<bool> = OnceLock::new();
    if *OFF.get_or_init(|| std::env::var_os("LEILA_COMMIT_GROWTH").is_some_and(|v| v == "0")) {
        return 0;
    }
    static FILES: OnceLock<Vec<Pagefile>> = OnceLock::new();
    let files = FILES.get_or_init(|| {
        let files = pagefiles();
        let said: Vec<String> = files
            .iter()
            .map(|f| match f.max_mb {
                Some(mb) => format!("{} up to {mb} MB", f.root),
                None => format!("{} system-managed", f.root),
            })
            .collect();
        tracing::info!(
            pagefiles = ?said,
            commit_limit_mib = status.ullTotalPageFile >> 20,
            "pagefiles: commit can grow beyond the limit of the moment (LEILA_COMMIT_GROWTH=0: not counted)"
        );
        files
    });
    if files.is_empty() {
        return 0;
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    static GROWTH: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::coarse_ms();
    let next = NEXT.load(Ordering::Relaxed);
    if now >= next && NEXT.compare_exchange(next, now.saturating_add(5000), Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        let size_now = status.ullTotalPageFile.saturating_sub(status.ullTotalPhys);
        let mut most = 0u64;
        let mut room = 0u64;
        let mut roots: Vec<&str> = Vec::new();
        for file in files {
            let Some((total, free)) = volume_space(&file.root) else { continue };
            most += match file.max_mb {
                Some(mb) => mb * MIB,
                None => (3 * status.ullTotalPhys).max(4 * GIB).min(total / 8),
            };
            if !roots.contains(&file.root.as_str()) {
                roots.push(&file.root);
                room += free.saturating_sub(8 * GIB);
            }
        }
        GROWTH.store(most.saturating_sub(size_now).min(room), Ordering::Relaxed);
    }
    GROWTH.load(Ordering::Relaxed)
}

struct Pagefile {
    root: String,
    max_mb: Option<u64>,
}

fn pagefiles() -> Vec<Pagefile> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_MULTI_SZ, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let key = wide(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management");
    let value = wide("PagingFiles");
    let mut bytes = 0u32;
    let sized = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_MULTI_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    };
    if sized != 0 || bytes == 0 {
        return Vec::new();
    }
    let mut buffer = vec![0u16; (bytes as usize).div_ceil(2)];
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_MULTI_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if read != 0 {
        return Vec::new();
    }
    let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let len = (bytes as usize / 2).min(buffer.len());
    String::from_utf16_lossy(&buffer[..len]).split('\0').filter_map(|entry| parse_pagefile(entry, &system_drive)).collect()
}

fn parse_pagefile(entry: &str, system_drive: &str) -> Option<Pagefile> {
    let mut parts = entry.split_whitespace();
    let path = parts.next()?;
    let drive = path.get(..2).filter(|d| d.ends_with(':'))?;
    let drive = if drive.starts_with('?') { system_drive.get(..2)? } else { drive };
    let sizes: Vec<u64> = parts.filter_map(|p| p.parse().ok()).collect();
    let max_mb = match sizes.as_slice() {
        [_, max] if *max > 0 => Some(*max),
        _ => None,
    };
    Some(Pagefile { root: format!(r"{}\", drive.to_ascii_uppercase()), max_mb })
}

fn volume_space(root: &str) -> Option<(u64, u64)> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) } != 0;
    ok.then_some((total, free))
}

static NEXT_COMMIT_SAMPLE: AtomicU64 = AtomicU64::new(0);
static AVAILABLE_COMMIT: AtomicU64 = AtomicU64::new(u64::MAX);
static RETRY_UPLOAD_AT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn allocation_error(error: &windows::core::Error) {
    if error.code() == windows::Win32::Foundation::E_OUTOFMEMORY {
        RETRY_UPLOAD_AT.fetch_max(crate::host::coarse_ms().saturating_add(500), Ordering::Relaxed);
    }
}

thread_local! {
    static STAGING_DEFERRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn note_staging_deferred() {
    STAGING_DEFERRED.set(true);
}

pub(crate) fn take_staging_deferred() -> bool {
    STAGING_DEFERRED.replace(false)
}

pub(crate) fn upload_refused() -> bool {
    crate::host::coarse_ms() < RETRY_UPLOAD_AT.load(Ordering::Relaxed)
}

fn sample_commit(now: u64) -> u64 {
    let next = NEXT_COMMIT_SAMPLE.load(Ordering::Relaxed);
    if now >= next
        && NEXT_COMMIT_SAMPLE
            .compare_exchange(next, now.saturating_add(32), Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        && let Some(status) = memory_status()
    {
        AVAILABLE_COMMIT.store(available_commit(&status), Ordering::Relaxed);
    }
    AVAILABLE_COMMIT.load(Ordering::Relaxed)
}

pub(crate) fn shared_is_small() -> bool {
    static SMALL: OnceLock<bool> = OnceLock::new();
    *SMALL.get_or_init(|| {
        let Some(host) = crate::host::host() else { return false };
        let small = host.video_memory().is_some_and(|[_, _, budget, _]| small_budget(budget)) && host.mapped_card_memory();
        if small {
            tracing::info!("small shared GPU memory budget: windows go to card memory (LEILA_WINDOWS_BAR_MB=0 to opt out; sends stay in PC memory unless LEILA_SEND_BAR=1)");
        }
        small
    })
}

fn small_budget(budget: u64) -> bool {
    budget != 0 && budget < 10 * GIB
}

fn has_upload_reserve(commit: u64, bake: bool) -> bool {
    commit >= if bake { 256 * MIB } else { 512 * MIB }
}

fn has_growth_reserve(commit: u64, bake: bool) -> bool {
    commit >= if bake { 256 * MIB } else { 1024 * MIB }
}

pub(crate) fn admit_texture_pass(bake: bool) -> bool {
    let now = crate::host::coarse_ms();
    if now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) {
        return false;
    }
    has_upload_reserve(sample_commit(now), bake)
}

pub(crate) fn allow_staging_growth(bake: bool) -> bool {
    let now = crate::host::coarse_ms();
    if now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) {
        return false;
    }
    has_growth_reserve(sample_commit(now), bake)
}

pub(crate) fn limited_host_ram() -> bool {
    static LIMITED: OnceLock<bool> = OnceLock::new();
    *LIMITED.get_or_init(|| memory_status().is_some_and(|s| s.ullTotalPhys <= 32 * GIB))
}

pub(crate) fn small_host_ram() -> bool {
    static SMALL: OnceLock<bool> = OnceLock::new();
    *SMALL.get_or_init(|| memory_status().is_some_and(|s| s.ullTotalPhys < 24 * GIB))
}

pub(crate) fn scaled_default(found: Option<u64>, small: u64, large: u64) -> u64 {
    scaled_default_with(small_host_ram(), found, small, large)
}

fn scaled_default_with(small_ram: bool, found: Option<u64>, small: u64, large: u64) -> u64 {
    found.unwrap_or(if small_ram { small } else { large })
}

fn next_pressure(was: bool, physical: u64, commit: u64) -> bool {
    if was {
        physical < 5 * GIB || commit < 6 * GIB
    } else {
        physical <= 3 * GIB || commit <= 4 * GIB
    }
}

fn next_commit_pressure(was: bool, commit: u64) -> bool {
    if was { commit < 6 * GIB } else { commit <= 4 * GIB }
}

static COMMIT_PRESSURED: AtomicBool = AtomicBool::new(false);

pub(crate) fn texture_pressured() -> bool {
    static PHYSICAL: OnceLock<bool> = OnceLock::new();
    if *PHYSICAL.get_or_init(|| std::env::var("LEILA_PREFETCH_PRESSURE").is_ok_and(|v| v.trim() == "physical")) {
        return pressured();
    }
    COMMIT_PRESSURED.load(Ordering::Relaxed)
}

pub(crate) fn refresh() {
    let Some(status) = memory_status() else { return };
    let (physical, commit) = (status.ullAvailPhys, available_commit(&status));
    HEADROOM.store(physical.min(commit), Ordering::Relaxed);
    crate::ramtrim::second(physical, status.ullTotalPhys);
    let commit_was = COMMIT_PRESSURED.load(Ordering::Relaxed);
    let commit_now = next_commit_pressure(commit_was, commit);
    if commit_now != commit_was {
        COMMIT_PRESSURED.store(commit_now, Ordering::Relaxed);
        tracing::info!(
            available_commit_mib = commit >> 20,
            "texture prefetch {} (commit headroom)",
            if commit_now { "limited" } else { "no longer limited" }
        );
    }
    let was = pressured();
    let pressure = next_pressure(was, physical, commit);
    if pressure != was {
        PRESSURED.store(pressure, Ordering::Relaxed);
        if pressure {
            tracing::warn!(
                pid = std::process::id(),
                frame = crate::frame::current(),
                physical_free_mib = physical >> 20,
                available_commit_mib = commit >> 20,
                buffer_mirror_span_mib = crate::shadow::live_span_bytes() >> 20,
                texture_staging_mib = crate::texture::live_staging_bytes() >> 20,
                spare_scratch_mib = crate::host::ALIVE[4].load(Ordering::Relaxed) >> 20,
                game_filled_gpu_texture_mib = crate::resource::KINDS[1].load(Ordering::Relaxed) >> 20,
                "host memory pressure: limiting idle upload storage (texture prefetch too, while commit is low)"
            );
        } else {
            tracing::info!(physical_free_mib = physical >> 20, available_commit_mib = commit >> 20, "host memory pressure cleared");
        }
    }
}

pub(crate) fn headroom() -> Option<u64> {
    let bytes = HEADROOM.load(Ordering::Relaxed);
    (bytes != u64::MAX).then_some(bytes)
}

pub(crate) fn physical_free() -> u64 {
    memory_status().map_or(0, |s| s.ullAvailPhys)
}

pub(crate) fn pressured() -> bool {
    PRESSURED.load(Ordering::Relaxed)
}

pub(crate) fn host_texture_idle_ms() -> Option<u64> {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("LEILA_HOST_TEXTURE_SWEEP").is_none_or(|v| v != "0")) {
        return None;
    }
    host_texture_idle_for(headroom()?, total_physical())
}

pub(crate) fn host_room_low() -> bool {
    host_texture_idle_ms().is_some()
}

fn total_physical() -> u64 {
    static TOTAL: OnceLock<u64> = OnceLock::new();
    *TOTAL.get_or_init(|| memory_status().map_or(0, |s| s.ullTotalPhys))
}

fn host_texture_idle_for(head: u64, total: u64) -> Option<u64> {
    if total == 0 {
        return None;
    }
    let line = (total / 4).min(16 * GIB);
    if head < 8 * GIB {
        Some(1_000)
    } else if head < line {
        Some(5_000)
    } else {
        None
    }
}

pub(crate) fn critical_commit() -> bool {
    let now = crate::host::coarse_ms();
    now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) || sample_commit(now) < 1536 * MIB
}

pub(crate) fn prefetch_limit(bytes: u64, pressure: bool, critical: bool, limited: bool, staging: u64) -> u64 {
    if critical {
        bytes.min(16 << 20)
    } else if pressure || (limited && staging >= GIB) {
        bytes.min(64 << 20)
    } else {
        bytes
    }
}

use windows::Win32::Graphics::Direct3D12::{
    D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_CUSTOM, D3D12_HEAP_TYPE_DEFAULT,
    D3D12_HEAP_TYPE_GPU_UPLOAD, D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD, D3D12_MEMORY_POOL_L0, ID3D12Resource,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum HeapClass {
    DeviceLocal,
    CpuVisible,
    Staging,
    Readback,
    MappedVram,
    Other,
}

const CLASSES: usize = 6;

impl HeapClass {
    fn index(self) -> usize {
        match self {
            HeapClass::DeviceLocal => 0,
            HeapClass::CpuVisible => 1,
            HeapClass::Staging => 2,
            HeapClass::Readback => 3,
            HeapClass::MappedVram => 4,
            HeapClass::Other => 5,
        }
    }
}

static MADE_BY_CLASS: [[AtomicU64; 2]; CLASSES] = [const { [const { AtomicU64::new(0) }; 2] }; CLASSES];

fn class_of_properties(props: &D3D12_HEAP_PROPERTIES) -> HeapClass {
    if props.Type == D3D12_HEAP_TYPE_DEFAULT {
        HeapClass::DeviceLocal
    } else if props.Type == D3D12_HEAP_TYPE_UPLOAD {
        HeapClass::Staging
    } else if props.Type == D3D12_HEAP_TYPE_READBACK {
        HeapClass::Readback
    } else if props.Type == D3D12_HEAP_TYPE_GPU_UPLOAD {
        HeapClass::MappedVram
    } else if props.Type == D3D12_HEAP_TYPE_CUSTOM
        && props.CPUPageProperty == D3D12_CPU_PAGE_PROPERTY_WRITE_BACK
        && props.MemoryPoolPreference == D3D12_MEMORY_POOL_L0
    {
        HeapClass::CpuVisible
    } else {
        HeapClass::Other
    }
}

pub(crate) fn class_of(resource: &ID3D12Resource) -> HeapClass {
    let mut props = D3D12_HEAP_PROPERTIES::default();
    match unsafe { resource.GetHeapProperties(Some(&raw mut props), None) } {
        Ok(()) => class_of_properties(&props),
        Err(_) => HeapClass::Other,
    }
}

pub(crate) fn placed(resource: &ID3D12Resource, bytes: u64) {
    let [count, total] = &MADE_BY_CLASS[class_of(resource).index()];
    count.fetch_add(1, Ordering::Relaxed);
    total.fetch_add(bytes, Ordering::Relaxed);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Fallback {
    SwitchOff,
    NotEligible,
    HostUnavailable,
    Budget,
    Cap,
    AllocationFailed,
    ViewCopy,
}

const FALLBACKS: usize = 7;

impl Fallback {
    fn index(self) -> usize {
        match self {
            Fallback::SwitchOff => 0,
            Fallback::NotEligible => 1,
            Fallback::HostUnavailable => 2,
            Fallback::Budget => 3,
            Fallback::Cap => 4,
            Fallback::AllocationFailed => 5,
            Fallback::ViewCopy => 6,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Fallback::SwitchOff => "switch off",
            Fallback::NotEligible => "not eligible",
            Fallback::HostUnavailable => "host unavailable",
            Fallback::Budget => "budget",
            Fallback::Cap => "cap",
            Fallback::AllocationFailed => "allocation failed",
            Fallback::ViewCopy => "view copy",
        }
    }
}

static FALLBACK_LIVE: [[AtomicU64; 2]; FALLBACKS] = [const { [const { AtomicU64::new(0) }; 2] }; FALLBACKS];
static FALLBACK_TOTAL: [[AtomicU64; 2]; FALLBACKS] = [const { [const { AtomicU64::new(0) }; 2] }; FALLBACKS];

pub(crate) fn fallback_add(bytes: u64, why: Fallback) {
    if bytes == 0 {
        return;
    }
    let i = why.index();
    FALLBACK_LIVE[i][0].fetch_add(1, Ordering::Relaxed);
    FALLBACK_LIVE[i][1].fetch_add(bytes, Ordering::Relaxed);
    FALLBACK_TOTAL[i][0].fetch_add(1, Ordering::Relaxed);
    FALLBACK_TOTAL[i][1].fetch_add(bytes, Ordering::Relaxed);
}

pub(crate) fn fallback_live_bytes() -> u64 {
    let mut bytes = 0u64;
    for reason in [
        Fallback::SwitchOff,
        Fallback::NotEligible,
        Fallback::HostUnavailable,
        Fallback::Budget,
        Fallback::Cap,
        Fallback::AllocationFailed,
        Fallback::ViewCopy,
    ] {
        bytes += FALLBACK_LIVE[reason.index()][1].load(Ordering::Relaxed);
    }
    bytes
}

pub(crate) fn fallback_freed(bytes: u64, why: Fallback) {
    if bytes == 0 {
        return;
    }
    let i = why.index();
    FALLBACK_LIVE[i][0].fetch_sub(1, Ordering::Relaxed);
    FALLBACK_LIVE[i][1].fetch_sub(bytes, Ordering::Relaxed);
}

const DIRECT: usize = 2;
static DIRECT_LIVE: [[AtomicU64; 2]; DIRECT] = [const { [const { AtomicU64::new(0) }; 2] }; DIRECT];
static DIRECT_TOTAL: [[AtomicU64; 2]; DIRECT] = [const { [const { AtomicU64::new(0) }; 2] }; DIRECT];

fn direct_slot(window: bool) -> usize {
    usize::from(!window)
}

pub(crate) fn placement_add(backing: PlacementBacking, window: bool, bytes: u64) {
    if backing != PlacementBacking::TitleMemory {
        return;
    }
    let slot = &DIRECT_LIVE[direct_slot(window)];
    slot[0].fetch_add(1, Ordering::Relaxed);
    slot[1].fetch_add(bytes, Ordering::Relaxed);
    let slot = &DIRECT_TOTAL[direct_slot(window)];
    slot[0].fetch_add(1, Ordering::Relaxed);
    slot[1].fetch_add(bytes, Ordering::Relaxed);
}

pub(crate) fn placement_freed(backing: PlacementBacking, window: bool, bytes: u64) {
    if backing != PlacementBacking::TitleMemory {
        return;
    }
    let slot = &DIRECT_LIVE[direct_slot(window)];
    slot[0].fetch_sub(1, Ordering::Relaxed);
    slot[1].fetch_sub(bytes, Ordering::Relaxed);
}

pub(crate) fn direct_live() -> [(u64, u64); DIRECT] {
    DIRECT_LIVE.each_ref().map(|[n, b]| (n.load(Ordering::Relaxed), b.load(Ordering::Relaxed)))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NoDirect {
    NotOpenable,
    Cap,
    HostRefused,
    HostUnavailable,
}

const NO_DIRECT: usize = 4;

impl NoDirect {
    fn index(self) -> usize {
        match self {
            NoDirect::NotOpenable => 0,
            NoDirect::Cap => 1,
            NoDirect::HostRefused => 2,
            NoDirect::HostUnavailable => 3,
        }
    }

}

static NO_DIRECT_TOTAL: [[AtomicU64; 2]; NO_DIRECT] = [const { [const { AtomicU64::new(0) }; 2] }; NO_DIRECT];

pub(crate) fn direct_refused(bytes: u64, why: NoDirect) {
    let slot = &NO_DIRECT_TOTAL[why.index()];
    slot[0].fetch_add(1, Ordering::Relaxed);
    slot[1].fetch_add(bytes, Ordering::Relaxed);
}

fn fallback_mib(bytes: u64) -> u64 {
    bytes >> 20
}

pub(crate) fn placement_line(memory: Option<[[u64; 4]; 2]>) {
    const ORDER: [Fallback; FALLBACKS] = [
        Fallback::Budget,
        Fallback::Cap,
        Fallback::AllocationFailed,
        Fallback::HostUnavailable,
        Fallback::NotEligible,
        Fallback::SwitchOff,
        Fallback::ViewCopy,
    ];
    let asked = std::env::var_os("LEILA_MEMORY_REPORT");
    if asked.as_deref().is_some_and(|v| v == "0") {
        return;
    }
    let forced = asked.is_some();
    let live_bytes = fallback_live_bytes();
    let [(dw_n, dw_b), (db_n, db_b)] = direct_live();
    let live_direct = dw_b + db_b;
    let twin_bytes = crate::heap_twin::allocation_bytes();
    if !forced && live_bytes == 0 && live_direct == 0 && twin_bytes == 0 {
        return;
    }
    let (mut live_count, mut total_count, mut total_bytes) = (0u64, 0u64, 0u64);
    let mut reasons = String::new();
    for reason in ORDER {
        let i = reason.index();
        let n = FALLBACK_LIVE[i][0].load(Ordering::Relaxed);
        let b = FALLBACK_LIVE[i][1].load(Ordering::Relaxed);
        live_count += n;
        total_count += FALLBACK_TOTAL[i][0].load(Ordering::Relaxed);
        total_bytes += FALLBACK_TOTAL[i][1].load(Ordering::Relaxed);
        if n != 0 {
            reasons.push_str(&format!("{} {} MB, ", reason.name(), b >> 20));
        }
    }
    if reasons.ends_with(", ") {
        reasons.truncate(reasons.len() - 2);
    }
    let direct_total = (
        DIRECT_TOTAL[0][0].load(Ordering::Relaxed) + DIRECT_TOTAL[1][0].load(Ordering::Relaxed),
        DIRECT_TOTAL[0][1].load(Ordering::Relaxed) + DIRECT_TOTAL[1][1].load(Ordering::Relaxed),
    );
    let refused: Vec<String> = (0..NO_DIRECT)
        .filter_map(|i| {
            let n = NO_DIRECT_TOTAL[i][0].load(Ordering::Relaxed);
            (n != 0).then(|| format!("{} {n}", ["not openable", "cap", "host refused", "host unavailable"][i]))
        })
        .collect();
    let direct_detail = format!(
        "; directly backed copies (title memory in place, no host copy): alive {} windows {} MB, title buffers {} MB, {} MB in all; {} made since the start, {} MB{}",
        dw_n + db_n,
        dw_b >> 20,
        db_b >> 20,
        live_direct >> 20,
        direct_total.0,
        direct_total.1 >> 20,
        if refused.is_empty() { String::new() } else { format!("; no direct backing: {}", refused.join(", ")) }
    );
    let made = |class: HeapClass| {
        let [count, bytes] = &MADE_BY_CLASS[class.index()];
        (count.load(Ordering::Relaxed), bytes.load(Ordering::Relaxed) >> 20)
    };
    let (dl_n, dl_mb) = made(HeapClass::DeviceLocal);
    let (cv_n, cv_mb) = made(HeapClass::CpuVisible);
    let (up_n, up_mb) = made(HeapClass::Staging);
    let (rb_n, rb_mb) = made(HeapClass::Readback);
    let (mv_n, mv_mb) = made(HeapClass::MappedVram);
    let (ot_n, ot_mb) = made(HeapClass::Other);
    let (local_used, local_budget, shared_used, shared_budget) = match memory {
        Some([[budget, used, ..], [shared_budget, shared_used, ..]]) => {
            (used >> 20, budget >> 20, shared_used >> 20, shared_budget >> 20)
        }
        None => (0, 0, 0, 0),
    };
    let (live_mb, total_mb) = (fallback_mib(live_bytes), fallback_mib(total_bytes));
    let detail = if reasons.is_empty() { String::new() } else { format!(": {reasons}") };
    let twin_mib = twin_bytes >> 20;
    tracing::info!(
        "memory placement: host buffers the copy and transfer machinery made since the start, as the API reports them: \
         device-local {dl_n} ({dl_mb} MB), CPU-visible {cv_n} ({cv_mb} MB), staging {up_n} ({up_mb} MB), \
         readback {rb_n} ({rb_mb} MB), CPU-mapped VRAM {mv_n} ({mv_mb} MB), other {ot_n} ({ot_mb} MB); copies whose \
         GPU-visible side is system memory, alive {live_count} ({live_mb} MB){detail}, {total_count} ({total_mb} MB) \
         made since the start{direct_detail}; graphics heap twin (CPU copies to GPU_UPLOAD): {twin_mib} MiB; \
         DXGI local {local_used}/{local_budget} MB, shared {shared_used}/{shared_budget} MB"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_title_backing_counts_as_direct_placement() {
        const CHILD: &str = "LEILA_TEST_DIRECT_PLACEMENT";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "residency::tests::only_title_backing_counts_as_direct_placement"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        placement_add(PlacementBacking::TitleMemory, true, 2 * MIB);
        placement_add(PlacementBacking::TitleMemory, false, 3 * MIB);
        placement_add(PlacementBacking::HeapTwin, false, 5 * MIB);
        assert_eq!(direct_live(), [(1, 2 * MIB), (1, 3 * MIB)]);
        placement_freed(PlacementBacking::HeapTwin, false, 5 * MIB);
        assert_eq!(direct_live(), [(1, 2 * MIB), (1, 3 * MIB)]);
        placement_freed(PlacementBacking::TitleMemory, true, 2 * MIB);
        placement_freed(PlacementBacking::TitleMemory, false, 3 * MIB);
        assert_eq!(direct_live(), [(0, 0), (0, 0)]);
        let total = DIRECT_TOTAL.each_ref().map(|[n, b]| (n.load(Ordering::Relaxed), b.load(Ordering::Relaxed)));
        assert_eq!(total, [(1, 2 * MIB), (1, 3 * MIB)]);
    }

    #[test]
    fn texture_prefetch_follows_commit_with_hysteresis() {
        assert!(!next_commit_pressure(false, 30 * GIB));
        assert!(next_pressure(false, GIB, 30 * GIB));
        assert!(next_commit_pressure(false, 4 * GIB));
        assert!(!next_commit_pressure(false, 4 * GIB + 1));
        assert!(next_commit_pressure(true, 6 * GIB - 1));
        assert!(!next_commit_pressure(true, 6 * GIB));
        assert_eq!(prefetch_limit(192 << 20, true, false, true, 0), 64 << 20);
        assert_eq!(prefetch_limit(192 << 20, false, false, true, 0), 192 << 20);
        assert_eq!(prefetch_limit(192 << 20, false, false, true, GIB), 64 << 20);
        assert_eq!(prefetch_limit(192 << 20, false, true, true, 0), 16 << 20);
    }

    #[test]
    fn heap_classes_come_from_the_heap_the_api_reports() {
        use windows::Win32::Graphics::Direct3D12::*;
        let of = |props: D3D12_HEAP_PROPERTIES| class_of_properties(&props);
        assert_eq!(
            of(D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            }),
            HeapClass::DeviceLocal
        );
        assert_eq!(
            of(D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_UPLOAD,
                ..Default::default()
            }),
            HeapClass::Staging
        );
        assert_eq!(
            of(D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                ..Default::default()
            }),
            HeapClass::Readback
        );
        assert_eq!(
            of(D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
                ..Default::default()
            }),
            HeapClass::MappedVram
        );
        assert_eq!(
            of(D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            }),
            HeapClass::CpuVisible
        );
        assert_eq!(
            of(D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_NOT_AVAILABLE,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            }),
            HeapClass::Other
        );
    }

    #[test]
    fn fallback_bytes_are_printed_in_mib() {
        assert_eq!(fallback_mib(0), 0);
        assert_eq!(fallback_mib((1 << 20) - 1), 0);
        assert_eq!(fallback_mib(1 << 20), 1);
        assert_eq!(fallback_mib(4 << 20), 4);
        assert_eq!(fallback_mib(3 << 30), 3 * 1024);
    }

    #[test]
    fn a_fallback_copy_is_counted_while_it_lives_and_after() {
        let live = || FALLBACK_LIVE[Fallback::Cap.index()][1].load(Ordering::Relaxed);
        let made = || FALLBACK_TOTAL[Fallback::Cap.index()][1].load(Ordering::Relaxed);
        let (live_before, made_before) = (live(), made());
        fallback_add(1 << 20, Fallback::Cap);
        assert_eq!(live(), live_before + (1 << 20));
        assert_eq!(made(), made_before + (1 << 20));
        fallback_freed(1 << 20, Fallback::Cap);
        assert_eq!(live(), live_before);
        assert_eq!(made(), made_before + (1 << 20), "what was made stays counted");
    }

    #[test]
    fn pagefile_entries_say_their_volume_and_largest_size() {
        let f = parse_pagefile(r"?:\pagefile.sys", "C:").unwrap();
        assert_eq!((f.root.as_str(), f.max_mb), (r"C:\", None));
        let f = parse_pagefile(r"d:\pagefile.sys 0 0", "C:").unwrap();
        assert_eq!((f.root.as_str(), f.max_mb), (r"D:\", None));
        let f = parse_pagefile(r"C:\pagefile.sys 16384 49152", "C:").unwrap();
        assert_eq!((f.root.as_str(), f.max_mb), (r"C:\", Some(49152)));
        assert!(parse_pagefile("", "C:").is_none());
    }

    #[test]
    fn bake_and_lookahead_leave_room_for_live_game_allocations() {
        for (commit, bake, lookahead, growth) in [
            (128 * MIB, false, false, false),
            (256 * MIB, true, false, false),
            (512 * MIB, true, true, false),
            (768 * MIB, true, true, false),
            (1024 * MIB, true, true, true),
        ] {
            assert_eq!(has_upload_reserve(commit, true), bake);
            assert_eq!(has_upload_reserve(commit, false), lookahead);
            assert_eq!(has_growth_reserve(commit, false), growth);
        }
    }

    #[test]
    fn a_budget_of_a_16_gb_pc_is_small_and_one_of_32_is_not() {
        assert!(small_budget(7224 * MIB));
        assert!(!small_budget(16 * GIB));
        assert!(!small_budget(0), "no answer is not a small budget");
    }

    #[test]
    fn either_constraint_enters_pressure_and_both_must_recover() {
        assert!(next_pressure(false, 12 * GIB, 4 * GIB));
        assert!(next_pressure(false, 3 * GIB, 16 * GIB));
        assert!(next_pressure(true, 4 * GIB, 7 * GIB));
        assert!(next_pressure(true, 6 * GIB, 5 * GIB));
        assert!(!next_pressure(true, 5 * GIB, 6 * GIB));
        assert!(!next_pressure(false, 4 * GIB, 5 * GIB));
    }

    #[test]
    fn prefetch_respects_existing_budgets_and_resumes_after_recovery() {
        assert_eq!(prefetch_limit(512 << 20, false, false, true, GIB), 64 << 20);
        assert_eq!(prefetch_limit(512 << 20, false, false, true, GIB - 1), 512 << 20);
        assert_eq!(prefetch_limit(512 << 20, false, false, false, 2 * GIB), 512 << 20);
        assert_eq!(prefetch_limit(0, true, true, false, 0), 0);
        assert_eq!(prefetch_limit(8 << 20, true, true, false, 0), 8 << 20);
        assert_eq!(prefetch_limit(512 << 20, true, false, false, 0), 64 << 20);
        assert_eq!(prefetch_limit(512 << 20, true, true, false, 0), 16 << 20);
        assert_eq!(prefetch_limit(192 << 20, false, false, false, 0), 192 << 20);
    }

    #[test]
    fn host_texture_idle_follows_host_commit_not_only_the_card() {
        assert_eq!(host_texture_idle_for(20 * GIB, 64 * GIB), None);
        assert_eq!(host_texture_idle_for(16 * GIB, 64 * GIB), None);
        assert_eq!(host_texture_idle_for(15 * GIB, 64 * GIB), Some(5_000));
        assert_eq!(host_texture_idle_for(8 * GIB, 64 * GIB), Some(5_000));
        assert_eq!(host_texture_idle_for(7 * GIB, 64 * GIB), Some(1_000));
        assert_eq!(host_texture_idle_for(9 * GIB, 32 * GIB), None);
        assert_eq!(host_texture_idle_for(7 * GIB, 32 * GIB), Some(1_000));
        assert_eq!(host_texture_idle_for(GIB, 0), None);
    }

    #[test]
    fn a_scaled_default_takes_the_switch_and_falls_back_by_host_size() {
        assert_eq!(scaled_default_with(true, Some(0), 128, 1024), 0);
        assert_eq!(scaled_default_with(false, Some(7), 128, 1024), 7);
        assert_eq!(scaled_default_with(true, None, 128, 1024), 128);
        assert_eq!(scaled_default_with(false, None, 128, 1024), 1024);
    }
}
