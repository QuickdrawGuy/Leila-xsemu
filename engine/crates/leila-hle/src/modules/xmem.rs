#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::{Layout, alloc, dealloc};
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_COMMITMENT_LIMIT, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
use leila_gpu::memcalls::sys::{
    CreateFileMappingW, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER,
    MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3,
    MemExtendedParameterAddressRequirements, PAGE_NOACCESS, PAGE_READWRITE, SEC_COMMIT,
    SEC_RESERVE, UnmapViewOfFile2, VirtualAlloc, VirtualAlloc2, VirtualFree, VirtualQueryEx,
};
use leila_gpu::memcalls::ps::{
    K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
    PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::SystemInformation::MEMORYSTATUSEX;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::core::BOOL;

use crate::{HleModule, hle_export};

const MIB: usize = 1 << 20;

pub(crate) fn on_wine() -> bool {
    static WINE: LazyLock<bool> = LazyLock::new(|| {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    });
    *WINE
}

static TRANSFERRED: AtomicUsize = AtomicUsize::new(0);

const PAGES_2M: u32 = 0x2000_0000;
const PAGES_64K_BIT: u32 = 0x40_0000;
const PAGES_64K: u32 = PAGES_2M | PAGES_64K_BIT;
const HOST_PROTECTION: u32 = 0x1ff;
const PAGE_GRAPHICS_NOACCESS: u32 = 0x0000_0800;
const PAGE_GRAPHICS_READONLY: u32 = 0x0000_1000;
const PAGE_GRAPHICS_READWRITE: u32 = 0x0000_2000;
const PAGE_GRAPHICS_EXECUTE: u32 = 0x0000_4000;
const PAGE_GRAPHICS_EXECUTE_READ: u32 = 0x0000_8000;
const PAGE_GRAPHICS_EXECUTE_READWRITE: u32 = 0x0001_0000;
const PAGE_GRAPHICS_RO_MASK: u32 =
    PAGE_GRAPHICS_READONLY | PAGE_GRAPHICS_EXECUTE | PAGE_GRAPHICS_EXECUTE_READ;
const PAGE_GRAPHICS_RW_MASK: u32 = PAGE_GRAPHICS_READWRITE | PAGE_GRAPHICS_EXECUTE_READWRITE;

const HOST_PAGE: usize = 4096;

fn page_aligned_range(at: usize, size: usize) -> Option<(usize, usize)> {
    if at == 0 || size == 0 {
        return None;
    }
    let start = at & !(HOST_PAGE - 1);
    let end = at.checked_add(size)?.checked_next_multiple_of(HOST_PAGE)?;
    Some((start, end - start))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GpuProtection {
    ReadOnly,
    Clear,
    Keep,
}

fn classify_gpu_protection(asked: u32) -> GpuProtection {
    if asked & PAGE_GRAPHICS_RO_MASK != 0 && asked & PAGE_GRAPHICS_RW_MASK == 0 {
        GpuProtection::ReadOnly
    } else if asked & PAGE_GRAPHICS_RW_MASK != 0
        || asked & (PAGE_GRAPHICS_NOACCESS | PAGE_GRAPHICS_RO_MASK) == 0
    {
        GpuProtection::Clear
    } else {
        GpuProtection::Keep
    }
}

fn note_gpu_protection(at: usize, size: usize, asked: u32) {
    let Some((at, size)) = page_aligned_range(at, size) else {
        return;
    };
    leila_gpu::title_memory_protection(at, size, asked);
    match classify_gpu_protection(asked) {
        GpuProtection::ReadOnly => leila_gpu::title_memory_gpu_readonly(at, size),
        GpuProtection::Clear => leila_gpu::title_memory_gpu_writable(at, size),
        GpuProtection::Keep => {}
    }
}
const GRAPHICS: u64 = 3;
const ADDRESS_32BIT: u64 = 4;
const ALIGN_2M: u64 = 0x40;
const MEM_WRITE_WATCH: u32 = 0x20_0000;
const TITLE_TOP_BITS: u32 = 37;

static TITLE_SPARE: std::sync::Mutex<usize> = std::sync::Mutex::new(0);

pub fn reserve_title_spare() {
    reserve_low_spare();
    const MEM_TOP_DOWN: u32 = 0x10_0000;
    let mb = std::env::var("LEILA_TITLE_SPARE_MB")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(8192);
    if mb == 0 {
        return;
    }
    let (lowest, highest) = address_range(0);
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: lowest as *mut c_void,
        HighestEndingAddress: highest as *mut c_void,
        Alignment: 0,
    };
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    let at = unsafe {
        VirtualAlloc2(
            GetCurrentProcess(),
            std::ptr::null(),
            mb << 20,
            MEM_RESERVE | MEM_TOP_DOWN,
            PAGE_NOACCESS,
            &mut parameter,
            1,
        )
    };
    if at.is_null() {
        tracing::warn!(mb, error = %std::io::Error::last_os_error(), "title spare not reserved");
        return;
    }
    *TITLE_SPARE.lock().unwrap_or_else(|e| e.into_inner()) = at as usize;
    tracing::info!(mb, at = format_args!("{at:p}"), "address space kept for the title (LEILA_TITLE_SPARE_MB)");
}

static LOW_SPARE: std::sync::Mutex<usize> = std::sync::Mutex::new(0);

fn reserve_low_spare() {
    let mb = std::env::var("LEILA_LOW_SPARE_MB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(512);
    if mb == 0 {
        return;
    }
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: 0x1_0000 as *mut c_void,
        HighestEndingAddress: u32::MAX as usize as *mut c_void,
        Alignment: 0,
    };
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    let at = unsafe { VirtualAlloc2(GetCurrentProcess(), std::ptr::null(), mb << 20, MEM_RESERVE | 0x10_0000, PAGE_NOACCESS, &mut parameter, 1) };
    if at.is_null() {
        tracing::warn!(mb, error = %std::io::Error::last_os_error(), "no address space below 4 GiB kept for the title (LEILA_LOW_SPARE_MB)");
        return;
    }
    *LOW_SPARE.lock().unwrap_or_else(|e| e.into_inner()) = at as usize;
    tracing::info!(mb, at = format_args!("{at:p}"), "address space below 4 GiB kept for the title (LEILA_LOW_SPARE_MB)");
}

fn release_title_spare() -> bool {
    let mut freed = false;
    for spare in [&TITLE_SPARE, &LOW_SPARE] {
        let mut spare = spare.lock().unwrap_or_else(|e| e.into_inner());
        if *spare != 0 {
            freed |= unsafe { VirtualFree(*spare as *mut c_void, 0, MEM_RELEASE) } != 0;
            *spare = 0;
        }
    }
    freed
}

fn largest_free_gap(lowest: usize, highest: usize) -> (usize, usize) {
    const MEM_FREE: u32 = 0x1_0000;
    let (mut at, mut best, mut runs) = (lowest, 0usize, 0usize);
    while at < highest {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = unsafe {
            VirtualQueryEx(GetCurrentProcess(), at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>())
        };
        if n == 0 || info.RegionSize == 0 {
            break;
        }
        let end = (info.BaseAddress as usize).saturating_add(info.RegionSize).min(highest);
        if info.State == MEM_FREE {
            runs += 1;
            best = best.max(end - at);
        }
        at = end;
    }
    (best, runs)
}

fn window_occupants(lowest: usize, highest: usize) -> Vec<String> {
    const MEM_FREE: u32 = 0x1_0000;
    let mut by_base: BTreeMap<usize, (usize, u32)> = BTreeMap::new();
    let mut at = lowest;
    while at < highest {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = unsafe {
            VirtualQueryEx(GetCurrentProcess(), at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>())
        };
        if n == 0 || info.RegionSize == 0 {
            break;
        }
        if info.State != MEM_FREE {
            let entry = by_base.entry(info.AllocationBase as usize).or_insert((0, info.Type));
            entry.0 += info.RegionSize;
        }
        at = (info.BaseAddress as usize).saturating_add(info.RegionSize);
    }
    let mut all: Vec<(usize, usize, u32)> = by_base.into_iter().map(|(b, (s, t))| (b, s, t)).collect();
    all.sort_by_key(|a| std::cmp::Reverse(a.1));
    all.into_iter()
        .take(8)
        .map(|(base, size, kind)| {
            let kind = match kind {
                0x2_0000 => "private",
                0x4_0000 => "mapped",
                0x100_0000 => "image",
                _ => "other",
            };
            format!("{base:#x}+{} {kind}", size >> 20)
        })
        .collect()
}

fn modules_in_window(lowest: usize, highest: usize) -> Vec<String> {
    const MEM_IMAGE: u32 = 0x100_0000;
    let mut names: Vec<String> = Vec::new();
    let mut at = lowest;
    while at < highest {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = unsafe {
            VirtualQueryEx(GetCurrentProcess(), at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>())
        };
        if n == 0 || info.RegionSize == 0 {
            break;
        }
        if info.Type == MEM_IMAGE {
            let mut buf = [0u16; 520];
            let len = unsafe {
                windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(
                    info.AllocationBase as _,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                )
            } as usize;
            if len > 0 {
                let name = String::from_utf16_lossy(&buf[..len]);
                let file = name.rsplit(['\\', '/']).next().unwrap_or(&name).to_ascii_lowercase();
                let ours = file.starts_with("leila");
                if !ours && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        at = (info.BaseAddress as usize).saturating_add(info.RegionSize);
    }
    names
}

fn own_search() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var_os("LEILA_XMEM_OWN_SEARCH").is_some_and(|v| v == "0");
        tracing::info!(
            on,
            "the title's reservations in its window are placed by our own walk of it, not the system's search (LEILA_XMEM_OWN_SEARCH=0: the system's)"
        );
        on
    })
}

fn first_fit(
    regions: impl IntoIterator<Item = (usize, usize, bool)>,
    from: usize,
    highest: usize,
    size: usize,
    align: usize,
) -> Option<usize> {
    let align = align.max(64 << 10).next_power_of_two();
    let limit = highest.saturating_add(1);
    regions.into_iter().filter(|&(_, _, free)| free).find_map(|(start, len, _)| {
        let end = start.saturating_add(len).min(limit);
        let at = start.max(from).checked_add(align - 1)? & !(align - 1);
        (at < end && end - at >= size).then_some(at)
    })
}

fn regions(from: usize, highest: usize) -> impl Iterator<Item = (usize, usize, bool)> {
    const MEM_FREE: u32 = 0x1_0000;
    let mut at = from;
    std::iter::from_fn(move || {
        if at > highest {
            return None;
        }
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = unsafe {
            VirtualQueryEx(GetCurrentProcess(), at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>())
        };
        let start = info.BaseAddress as usize;
        let next = start.saturating_add(info.RegionSize);
        if n == 0 || info.RegionSize == 0 || next <= at {
            return None;
        }
        at = next;
        Some((start, info.RegionSize, info.State == MEM_FREE))
    })
}

fn reserve_first_fit(
    lowest: usize,
    highest: usize,
    size: usize,
    align: usize,
    kind: u32,
    protect: u32,
) -> Option<*mut c_void> {
    let step = align.max(64 << 10).next_power_of_two();
    let mut from = lowest.max(step);
    for _ in 0..4 {
        let at = first_fit(regions(from, highest), from, highest, size, align)?;
        let got = unsafe { VirtualAlloc2(GetCurrentProcess(), at as *const c_void, size, kind, protect, std::ptr::null_mut(), 0) };
        if !got.is_null() {
            return Some(got);
        }
        from = at.saturating_add(step);
    }
    None
}

fn refuse_for_test(size: usize) -> bool {
    static AT_LEAST: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let Some(at_least) = *AT_LEAST.get_or_init(|| {
        std::env::var("LEILA_TEST_REFUSE_MB").ok()?.trim().parse::<usize>().ok().map(|mb| mb << 20)
    }) else {
        return false;
    };
    size >> 20 == at_least >> 20 && !DONE.swap(true, std::sync::atomic::Ordering::Relaxed)
}

fn address_range(flags: u64) -> (usize, usize) {
    let bits = match (flags & ADDRESS_32BIT, flags >> 12 & 7) {
        (0, 0) => 40,
        (0, field) => 47 - field,
        _ => return (0, u32::MAX as usize),
    };
    (1 << 32, (1 << bits.min(TITLE_TOP_BITS as u64)) - 1)
}

static PRIVATE_HEAP: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

fn in_private_heap(at: usize, len: usize) -> bool {
    let end = PRIVATE_HEAP[1].load(Ordering::Relaxed);
    end != 0 && at >= PRIVATE_HEAP[0].load(Ordering::Relaxed) && at.saturating_add(len) <= end
}

fn private_heap(size: usize) -> Option<usize> {
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: 0x1_0000 as *mut c_void,
        HighestEndingAddress: u32::MAX as usize as *mut c_void,
        Alignment: 0,
    };
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    let at = unsafe {
        VirtualAlloc2(GetCurrentProcess(), std::ptr::null(), size, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE, &mut parameter, 1)
    } as usize;
    if at == 0 {
        tracing::warn!(size, error = %std::io::Error::last_os_error(), "the title's graphics heap as private memory refused: reserved as always (LEILA_HEAP_TWIN)");
        return None;
    }
    PRIVATE_HEAP[0].store(at, Ordering::Relaxed);
    PRIVATE_HEAP[1].store(at + size, Ordering::Relaxed);
    leila_gpu::title_memory_allocated(at, size);
    leila_gpu::title_heap_private(at, size);
    tracing::info!(at = format_args!("{at:#x}"), mb = size >> 20, "the title's graphics heap is private memory the kernel watches for writes (LEILA_HEAP_TWIN)");
    Some(at)
}

pub extern "system" fn XMemVirtualAlloc(
    base: *mut c_void,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
) -> *mut c_void {
    if !base.is_null() {
        materialize_for(base as usize, size, Touch::TitleCall);
    }
    let _window = base.is_null().then(leila_gpu::title_window::allocating);
    if base.is_null()
        && flags & ADDRESS_32BIT != 0
        && let Some((heap_kind, heap_size)) = leila_gpu::heap_twin_wanted()
        && kind == heap_kind
        && size == heap_size
        && let Some(at) = private_heap(size)
    {
        note_protection(protect, kind, flags, at, size);
        return at as *mut c_void;
    }
    if !base.is_null() && kind & MEM_REPLACE_PLACEHOLDER != 0 && in_private_heap(base as usize, size) {
        note_gpu_protection(base as usize, size, protect);
        return base;
    }
    let (lowest, highest) = address_range(flags);
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: lowest as *mut c_void,
        HighestEndingAddress: highest as *mut c_void,
        Alignment: if kind & (PAGES_2M | PAGES_64K_BIT) == PAGES_2M || flags & ALIGN_2M != 0 {
            2 * MIB
        } else {
            0
        },
    };
    let asked = protect;
    let mut protect = match protect & HOST_PROTECTION {
        0 => PAGE_NOACCESS,
        p => p,
    };
    let placeholder = kind & PAGES_64K == PAGES_64K && kind & MEM_COMMIT == 0;
    if placeholder && kind & MEM_REPLACE_PLACEHOLDER != 0 {
        if !base.is_null() {
            note_gpu_protection(base as usize, size, asked);
            noncoherent_no_back(asked as u64, flags, base as usize, size);
        }
        return base;
    }
    let mut kind = kind & !(PAGES_2M | PAGES_64K_BIT);
    if placeholder {
        kind |= MEM_RESERVE | MEM_RESERVE_PLACEHOLDER;
    }
    if kind & MEM_RESERVE_PLACEHOLDER != 0 {
        protect = PAGE_NOACCESS;
    }
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    let constrained = base.is_null();
    let watch_placement = !constrained
        && kind & MEM_RESERVE != 0
        && kind & (MEM_RESERVE_PLACEHOLDER | MEM_REPLACE_PLACEHOLDER | MEM_WRITE_WATCH) == 0;
    if constrained {
        kind |= MEM_RESERVE;
    }
    if watch_placement || constrained && kind & MEM_RESERVE_PLACEHOLDER == 0 {
        kind |= MEM_WRITE_WATCH;
    }
    const MEM_TOP_DOWN: u32 = 0x10_0000;
    let align = requirements.Alignment;
    let mut allocate = |kind: u32| {
        if constrained
            && kind & MEM_TOP_DOWN == 0
            && own_search()
            && let Some(at) = reserve_first_fit(lowest, highest, size, align, kind, protect)
        {
            return at;
        }
        unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                base,
                size,
                kind,
                protect,
                if constrained {
                    &mut parameter
                } else {
                    std::ptr::null_mut()
                },
                constrained.into(),
            )
        }
    };
    let mut at = if constrained && refuse_for_test(size) { std::ptr::null_mut() } else { allocate(kind) };
    if at.is_null() && constrained {
        let error = std::io::Error::last_os_error();
        let (gap, runs) = largest_free_gap(lowest, highest);
        let spare = release_title_spare();
        if spare {
            at = allocate(kind);
        }
        tracing::warn!(
            size,
            kind = format_args!("{kind:#x}"),
            flags = format_args!("{flags:#x}"),
            %error,
            largest_free_mb = gap >> 20,
            free_runs = runs,
            spare_given_back = spare,
            at = format_args!("{at:p}"),
            "XMemVirtualAlloc: no room at first in the title's window"
        );
        static NAMED: std::sync::Once = std::sync::Once::new();
        NAMED.call_once(|| {
            tracing::warn!(
                largest = window_occupants(lowest, highest).join(", "),
                "XMemVirtualAlloc: the largest things in the title's window (base+size MB kind)"
            );
            let modules = modules_in_window(lowest, highest);
            if !modules.is_empty() {
                tracing::warn!(
                    modules = modules.join(", "),
                    "XMemVirtualAlloc: DLLs are loaded inside the title's window and split it; \
                     programs that inject into every process (overlays, desktop tweakers such as Windhawk, \
                     GPU tools' on-screen displays) do this: exclude leila.exe in them or close them"
                );
            }
        });
    }
    if at.is_null() && watch_placement {
        kind &= !MEM_WRITE_WATCH;
        at = allocate(kind);
        if !at.is_null() {
            tracing::warn!(
                size,
                at = format_args!("{at:p}"),
                "XMemVirtualAlloc placement taken unwatched"
            );
        }
    }
    if !at.is_null() && kind & MEM_WRITE_WATCH == 0 && size >= 1 << 20 {
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 32 {
            tracing::info!(
                at = format_args!("{:#x}", at as usize),
                size,
                kind = format_args!("{kind:#x}"),
                flags = format_args!("{flags:#x}"),
                asked_at = format_args!("{:#x}", base as usize),
                "XMemVirtualAlloc without write watching (the title's own address, or a placeholder)"
            );
        }
    }
    if at.is_null() {
        let error = std::io::Error::last_os_error();
        if kind & MEM_COMMIT != 0 {
            commit_refused(size, "virtual memory", error);
        } else {
            tracing::warn!(
                size,
                kind = format_args!("{kind:#x}"),
                flags = format_args!("{flags:#x}"),
                %error,
                "XMemVirtualAlloc refused"
            );
        }
    }
    if base.is_null() {
        tracing::debug!(
            size,
            kind = format_args!("{kind:#x}"),
            flags = format_args!("{flags:#x}"),
            at = format_args!("{at:p}"),
            "XMemVirtualAlloc"
        );
    }
    if !at.is_null() && !placeholder {
        leila_gpu::title_memory_allocated(at as usize, size);
    }
    if !at.is_null() && kind & MEM_RESERVE_PLACEHOLDER != 0 {
        leila_gpu::title_placeholder_reserved(at as usize, size);
    }
    if !at.is_null() && asked & 0x400 != 0 {
        leila_gpu::title_memory_write_combined(at as usize, size);
    }
    if !at.is_null() {
        if kind & MEM_RESERVE != 0
            && let Some((page_at, page_size)) = page_aligned_range(at as usize, size)
        {
            leila_gpu::title_memory_gpu_writable(page_at, page_size);
        }
        note_gpu_protection(at as usize, size, asked);
    }
    if !at.is_null() && constrained && kind & MEM_COMMIT == 0 && flags & ADDRESS_32BIT != 0 {
        LOW_RESERVATIONS.lock().unwrap_or_else(|e| e.into_inner()).push((at as usize, size));
        tracing::info!(at = format_args!("{:#x}", at as usize), size, "renderer port 1: a 32-bit graphics reservation of the title (its pages are arranged in address order when mapped)");
    }
    if !at.is_null() {
        noncoherent_no_back(asked as u64, flags, at as usize, size);
    }
    note_protection(asked, kind, flags, at as usize, size);
    at
}

fn noncoherent_no_back(protect: u64, flags: u64, at: usize, size: usize) {
    const GRAPHICS: u64 = 0x3;
    const COHERENT: u64 = 0x2_0000;
    const GPU_ACCESS: u64 = 0x1000 | 0x2000 | 0x4000 | 0x8000 | 0x1_0000;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var_os("LEILA_NONCOHERENT_NO_BACK").is_some_and(|v| v == "1"));
    if !on || at == 0 || size == 0 || flags & GRAPHICS != GRAPHICS || protect & COHERENT != 0 || protect & GPU_ACCESS == 0 {
        return;
    }
    tracing::info!(
        at = format_args!("{at:#x}"),
        mb = size >> 20,
        protect = format_args!("{protect:#x}"),
        flags = format_args!("{flags:#x}"),
        "graphics memory not kept coherent: shader writes are not copied back (LEILA_NONCOHERENT_NO_BACK)"
    );
    leila_gpu::title_memory_write_combined(at, size);
}

fn note_protection(protect: u32, kind: u32, flags: u64, at: usize, size: usize) {
    type Seen = std::collections::HashMap<(u32, u32, u64), (u64, usize)>;
    static SEEN: std::sync::Mutex<Option<Seen>> = std::sync::Mutex::new(None);
    let (n, bytes) = {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let e = seen.get_or_insert_with(Default::default).entry((protect, kind, flags)).or_default();
        *e = (e.0 + 1, e.1 + size);
        *e
    };
    if n.is_power_of_two() {
        tracing::info!(
            "title memory asked for as protection {protect:#x}, kind {kind:#x}, flags {flags:#x}: {n} times, {} MB, last {at:#x}+{size:#x}",
            bytes >> 20
        );
    }
    if at != 0 && size != 0 && (kind & MEM_COMMIT) != 0 {
        let class = leila_gpu::stream_retire::PoolClass::from_gdkx(flags as u32, protect);
        leila_gpu::stream_retire::record_mapped(
            at,
            size,
            class,
            leila_gpu::stream_retire::next_alloc_id(),
        );
    }
}

#[repr(C)]
pub struct BasicInformation {
    host: MEMORY_BASIC_INFORMATION,
    flags: u64,
    tag_code: u32,
    tag: [u8; 4],
}

pub extern "system" fn XMemVirtualQuery(
    process: HANDLE,
    address: *const c_void,
    out: *mut BasicInformation,
) -> BOOL {
    let size = size_of::<MEMORY_BASIC_INFORMATION>();
    materialize_for(address as usize, 1, Touch::TitleCall);
    unsafe {
        if VirtualQueryEx(process, address, out.cast(), size) == 0 {
            return 0;
        }
        let info = &mut *out;
        info.flags = if info.host.State == MEM_COMMIT {
            GRAPHICS
        } else {
            0
        };
        info.tag_code = 0;
        info.tag = [0; 4];
    }
    1
}

const ALIGNMENT_SHIFT: u64 = 24;
const ALLOC_32BIT: u64 = 1 << 33;
struct AllocHeader {
    layout: Layout,
    reservation: *mut c_void,
}

const HEADER: usize = size_of::<AllocHeader>().next_power_of_two();

fn layout(size: usize, attributes: u64) -> Option<Layout> {
    let align = (1usize << (attributes >> ALIGNMENT_SHIFT & 0x1f)).max(HEADER);
    Layout::from_size_align(size.checked_add(align)?, align).ok()
}

fn watch_large() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WATCH_LARGE_XMEM").is_none_or(|v| v != "0"))
}

fn watched_reservation(layout: Layout) -> *mut c_void {
    let large_align = layout.align() > PAGE;
    let (lowest, highest) = address_range(0);
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: lowest as *mut c_void,
        HighestEndingAddress: highest as *mut c_void,
        Alignment: if large_align { layout.align() } else { 0 },
    };
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    unsafe {
        VirtualAlloc2(
            GetCurrentProcess(),
            std::ptr::null_mut(),
            layout.size().next_multiple_of(PAGE),
            MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
            PAGE_READWRITE,
            &mut parameter,
            1,
        )
    }
}

type AllocRoutine = extern "system" fn(usize, u64) -> *mut c_void;
type FreeRoutine = extern "system" fn(*mut c_void, u64);

fn hooks() -> [usize; 2] {
    static AT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let at = match AT.get() {
        Some(&at) => at,
        None => match crate::runtime::main_image() {
            Some(base) => *AT.get_or_init(|| {
                use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
                let at = unsafe {
                    GetProcAddress(base as _, c"__XMemAllocationHooks__".as_ptr().cast())
                }
                .map_or(0, |f| f as usize);
                tracing::info!(found = at != 0, "xmem allocation hooks");
                at
            }),
            None => 0,
        },
    };
    if at == 0 {
        return [0; 2];
    }
    unsafe { (at as *const [usize; 2]).read() }
}

pub extern "system" fn XMemAlloc(size: usize, attributes: u64) -> *mut c_void {
    match hooks()[0] {
        0 => XMemAllocDefault(size, attributes),
        hook => {
            let alloc: AllocRoutine = unsafe { std::mem::transmute(hook) };
            alloc(size, attributes)
        }
    }
}

pub extern "system" fn XMemFree(address: *mut c_void, attributes: u64) {
    match hooks()[1] {
        0 => XMemFreeDefault(address, attributes),
        hook => {
            let free: FreeRoutine = unsafe { std::mem::transmute(hook) };
            free(address, attributes)
        }
    }
}

const MEMORY_TYPE_SHIFT: u64 = 29;
const PAGE_SIZE_SHIFT: u64 = 14;
const PAGE_SIZE_2MB: u64 = 2;

static VIRTUAL_BLOCKS: LazyLock<Mutex<std::collections::HashSet<usize>>> =
    LazyLock::new(Default::default);

fn virtual_blocks() -> MutexGuard<'static, std::collections::HashSet<usize>> {
    VIRTUAL_BLOCKS.lock().unwrap_or_else(|e| e.into_inner())
}

fn virtual_block(attributes: u64) -> bool {
    attributes >> MEMORY_TYPE_SHIFT & 0xf != 0 || attributes & ALLOC_32BIT != 0
}

fn virtual_alloc(size: usize, attributes: u64) -> *mut c_void {
    const ALLOCATION_GRANULARITY: usize = 64 << 10;
    let align = 1usize << (attributes >> ALIGNMENT_SHIFT & 0x1f);
    if align > 2 * MIB {
        tracing::warn!(size, align, "XMemAllocDefault: an alignment past 2 MiB");
        return std::ptr::null_mut();
    }
    let mut flags = GRAPHICS;
    if attributes & ALLOC_32BIT != 0 {
        flags |= ADDRESS_32BIT;
    }
    if align > ALLOCATION_GRANULARITY {
        flags |= ALIGN_2M;
    }
    let mut kind = MEM_RESERVE | MEM_COMMIT;
    if attributes >> PAGE_SIZE_SHIFT & 3 == PAGE_SIZE_2MB {
        kind |= PAGES_2M;
    }
    let size = size.max(1);
    let at = XMemVirtualAlloc(std::ptr::null_mut(), size, kind, flags, PAGE_READWRITE);
    if !at.is_null() {
        virtual_blocks().insert(at as usize);
    }
    at
}

pub extern "system" fn XMemAllocDefault(size: usize, attributes: u64) -> *mut c_void {
    if virtual_block(attributes) {
        return virtual_alloc(size, attributes);
    }
    let Some(layout) = layout(size, attributes) else {
        return std::ptr::null_mut();
    };
    let reservation = if layout.size() >= MIB && watch_large() {
        watched_reservation(layout)
    } else {
        std::ptr::null_mut()
    };
    let block = if reservation.is_null() {
        unsafe { alloc(layout) }
    } else {
        leila_gpu::title_memory_allocated(reservation as usize, layout.size());
        reservation.cast()
    };
    if block.is_null() {
        tracing::warn!(size, "XMemAllocDefault: the host heap is out of memory");
        return block.cast();
    }
    leila_gpu::procmem::heap_block(layout.size(), true);
    unsafe {
        let user = block.add(layout.align());
        user.sub(HEADER)
            .cast::<AllocHeader>()
            .write(AllocHeader { layout, reservation });
        user.cast()
    }
}

pub extern "system" fn XMemFreeDefault(address: *mut c_void, _attributes: u64) {
    if address.is_null() {
        return;
    }
    if virtual_blocks().remove(&(address as usize)) {
        title_virtual_free(address, 0, MEM_RELEASE);
        return;
    }
    unsafe {
        let user = address.cast::<u8>();
        let header = user.sub(HEADER).cast::<AllocHeader>().read();
        leila_gpu::procmem::heap_block(header.layout.size(), false);
        if header.reservation.is_null() {
            dealloc(user.sub(header.layout.align()), header.layout);
        } else {
            leila_gpu::title_memory_freed(header.reservation as usize, header.layout.size());
            VirtualFree(header.reservation, 0, MEM_RELEASE);
        }
    }
}

pub extern "system" fn XMemIsToolsMemAvailable() -> BOOL {
    0
}

const PAGE: usize = 64 << 10;

static PAGE_FILES: OnceLock<PathBuf> = OnceLock::new();

pub fn use_page_files(dir: PathBuf) {
    let _ = PAGE_FILES.set(dir);
}

fn page_file(dir: &Path) -> io::Result<File> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    for _ in 0..64 {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("leila-pages-{}-{id}.tmp", std::process::id()));
        match File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(path)
        {
            Ok(file) => return Ok(file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a unique physical-page backing file",
    ))
}

fn sec_commit() -> bool {
    static ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("LEILA_XMEM_SEC_COMMIT").is_some_and(|v| v == "1"));
    *ON
}

fn trace_sections() -> bool {
    static ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("LEILA_XMEM_SECTIONS").is_some_and(|v| v == "1"));
    *ON
}

struct Section {
    handle: HANDLE,
    pages: usize,
    backing: Option<File>,
    reserved: bool,
    window: OnceLock<usize>,
    committed: Box<[std::sync::atomic::AtomicU64]>,
}

impl Section {
    fn new(size: usize, pages: usize, dir: Option<&Path>) -> io::Result<Self> {
        let backing = if let Some(dir) = dir {
            let file = page_file(dir)?;
            let mut returned = 0;
            if unsafe {
                DeviceIoControl(
                    file.as_raw_handle(),
                    FSCTL_SET_SPARSE,
                    std::ptr::null(),
                    0,
                    std::ptr::null_mut(),
                    0,
                    &mut returned,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            file.set_len(size as u64)?;
            Some(file)
        } else {
            None
        };
        let mut flags = if backing.is_some() {
            0
        } else if on_wine() || sec_commit() {
            SEC_COMMIT
        } else {
            SEC_RESERVE
        };
        let make = |flags: u32| {
            unsafe {
                CreateFileMappingW(
                    backing
                        .as_ref()
                        .map_or(INVALID_HANDLE_VALUE, AsRawHandle::as_raw_handle),
                    std::ptr::null(),
                    PAGE_READWRITE | flags,
                    (size as u64 >> 32) as u32,
                    size as u32,
                    std::ptr::null(),
                )
            }
        };
        let mut handle = make(flags);
        if handle.is_null() && flags == SEC_COMMIT && backing.is_none() && !on_wine() {
            let error = io::Error::last_os_error();
            static WARNED: AtomicUsize = AtomicUsize::new(0);
            if WARNED.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(bytes = size, %error, "a committed section of physical pages refused: reserved instead (LEILA_XMEM_SEC_COMMIT)");
            }
            flags = SEC_RESERVE;
            handle = make(flags);
        }
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            handle,
            pages,
            backing,
            reserved: flags == SEC_RESERVE,
            window: OnceLock::new(),
            committed: (0..pages.div_ceil(64))
                .map(|_| std::sync::atomic::AtomicU64::new(0))
                .collect(),
        })
    }

    fn reused(k: kept::Kept) -> Self {
        let mut zeroed = 0;
        for (first, n) in kept::runs(&k.committed, k.pages) {
            unsafe { std::ptr::write_bytes((k.window + first * PAGE) as *mut u8, 0, n * PAGE) };
            zeroed += n * PAGE;
        }
        leila_gpu::memcalls::fix(leila_gpu::memcalls::Fix::SectionReused, 1);
        leila_gpu::memcalls::fix(leila_gpu::memcalls::Fix::SectionZeroed, zeroed as u64);
        Self {
            handle: k.handle,
            pages: k.pages,
            backing: None,
            reserved: true,
            window: OnceLock::from(k.window),
            committed: k.committed,
        }
    }

    fn native_gpu_importable(&self) -> bool {
        self.backing.is_none()
    }

    fn whole_committed(&self) -> bool {
        !self.reserved && self.backing.is_none() && !on_wine()
    }

    fn commit_view(&self, base: usize, len: usize) -> bool {
        !self.reserved || commit(base, len)
    }

    fn window(&self, index: usize, n: usize) -> Option<usize> {
        use std::sync::atomic::Ordering;
        use leila_gpu::memcalls::sys::{FILE_MAP_WRITE, MapViewOfFile};
        static ON: LazyLock<bool> =
            LazyLock::new(|| std::env::var_os("LEILA_SECTION_WINDOW").is_none_or(|v| v != "0"));
        if !*ON || index + n > self.pages {
            return None;
        }
        let base = *self.window.get_or_init(|| {
            unsafe { MapViewOfFile(self.handle, FILE_MAP_WRITE, 0, 0, self.pages * PAGE) }.Value as usize
        });
        if base == 0 {
            return None;
        }
        let missing = |page: usize| self.committed[page / 64].load(Ordering::Acquire) >> (page % 64) & 1 == 0;
        let mut page = index;
        while page < index + n {
            if !missing(page) {
                page += 1;
                continue;
            }
            let run = (page..index + n).take_while(|&p| missing(p)).count();
            if run == 0 {
                continue;
            }
            if !self.commit_view(base + page * PAGE, run * PAGE) {
                return None;
            }
            for p in page..page + run {
                self.committed[p / 64].fetch_or(1 << (p % 64), Ordering::AcqRel);
            }
            page += run;
        }
        Some(base + index * PAGE)
    }

    fn commit_shown(&self, index: usize, base: usize, len: usize) -> bool {
        use std::sync::atomic::Ordering;
        let pages = index..(index + len / PAGE).min(self.pages);
        let bit = |p: usize| (&self.committed[p / 64], 1 << (p % 64));
        let done = || {
            pages.clone().all(|p| {
                let (word, bit) = bit(p);
                word.load(Ordering::Acquire) & bit != 0
            })
        };
        if lean() && done() {
            return true;
        }
        if self.reserved && !counted(Call::Commit, || commit(base, len)) {
            return false;
        }
        for p in pages {
            let (word, bit) = bit(p);
            word.fetch_or(bit, Ordering::AcqRel);
        }
        true
    }
}

unsafe impl Send for Section {}
unsafe impl Sync for Section {}

impl Drop for Section {
    fn drop(&mut self) {
        use leila_gpu::memcalls::sys::UnmapViewOfFile;
        if kept::limit() != 0
            && self.backing.is_none()
            && self.reserved
            && let Some(&base) = self.window.get()
            && base != 0
        {
            leila_gpu::title_memory_section_gone(self.handle as usize);
            kept::put(kept::Kept {
                handle: std::mem::replace(&mut self.handle, std::ptr::null_mut()),
                pages: self.pages,
                window: base,
                committed: std::mem::take(&mut self.committed),
                at: std::time::Instant::now(),
            });
            return;
        }
        if let Some(&base) = self.window.get()
            && base != 0
        {
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: base as *mut c_void,
                })
            };
        }
        leila_gpu::title_memory_section_gone(self.handle as usize);
        if trace_sections() {
            tracing::info!(section = self.handle as usize, pages = self.pages, "xmem backing section closing");
        }
        unsafe { CloseHandle(self.handle) };
    }
}

mod kept {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use leila_gpu::memcalls::{Fix, fix};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

    use super::PAGE;

    pub(super) struct Kept {
        pub handle: HANDLE,
        pub pages: usize,
        pub window: usize,
        pub committed: Box<[AtomicU64]>,
        pub at: Instant,
    }

    unsafe impl Send for Kept {}

    impl Kept {
        fn release(self) {
            use leila_gpu::memcalls::sys::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.window as *mut _ });
                CloseHandle(self.handle);
            }
            fix(Fix::SectionLetGo, 1);
        }
    }

    pub(super) const MOST_AGE: Duration = Duration::from_secs(20);

    static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());

    pub(super) fn limit() -> usize {
        static LIMIT: AtomicU64 = AtomicU64::new(u64::MAX);
        let mut l = LIMIT.load(Ordering::Relaxed);
        if l == u64::MAX {
            l = std::env::var("LEILA_SECTION_KEEP").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0) << 20;
            if LIMIT.swap(l, Ordering::Relaxed) == u64::MAX && l != 0 {
                tracing::info!(
                    mb = l >> 20,
                    "freed physical-page sections are kept for the next allocation of as many pages (LEILA_SECTION_KEEP)"
                );
            }
        }
        l as usize
    }

    pub(super) fn to_let_go(kept: &[(usize, Duration)], add: usize, limit: usize) -> Vec<usize> {
        let mut total: usize = kept.iter().map(|k| k.0).sum::<usize>() + add;
        let mut out = Vec::new();
        for (i, &(bytes, age)) in kept.iter().enumerate() {
            if age > MOST_AGE || total > limit {
                total -= bytes;
                out.push(i);
            }
        }
        out
    }

    fn trim(kept: &mut Vec<Kept>, add: usize) -> Vec<Kept> {
        let now = Instant::now();
        let shape: Vec<(usize, Duration)> = kept.iter().map(|k| (k.pages * PAGE, now - k.at)).collect();
        let mut gone = Vec::new();
        for i in to_let_go(&shape, add, limit()).into_iter().rev() {
            gone.push(kept.remove(i));
        }
        gone
    }

    pub(super) fn put(section: Kept) {
        let bytes = section.pages * PAGE;
        if bytes > limit() {
            section.release();
            return;
        }
        let gone = {
            let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
            let gone = trim(&mut kept, bytes);
            kept.push(section);
            gone
        };
        fix(Fix::SectionKept, 1);
        gone.into_iter().for_each(Kept::release);
    }

    pub(super) fn take(pages: usize) -> Option<Kept> {
        let (found, gone) = {
            let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
            let gone = trim(&mut kept, 0);
            let found = kept.iter().rposition(|k| k.pages == pages).map(|i| kept.remove(i));
            (found, gone)
        };
        gone.into_iter().for_each(Kept::release);
        if found.is_none() {
            fix(Fix::SectionMissed, 1);
        }
        found
    }

    pub(super) fn runs(bits: &[AtomicU64], pages: usize) -> Vec<(usize, usize)> {
        let set = |p: usize| bits[p / 64].load(Ordering::Acquire) >> (p % 64) & 1 != 0;
        let mut out: Vec<(usize, usize)> = Vec::new();
        for p in 0..pages.min(bits.len() * 64) {
            if set(p) {
                match out.last_mut() {
                    Some((first, n)) if *first + *n == p => *n += 1,
                    _ => out.push((p, 1)),
                }
            }
        }
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_oldest_go_to_make_room_and_the_too_old_always() {
            let s = Duration::from_secs(1);
            assert_eq!(to_let_go(&[(10, 3 * s), (10, 2 * s), (10, s)], 10, 30), vec![0]);
            assert!(to_let_go(&[(10, 3 * s), (10, 2 * s), (10, s)], 0, 30).is_empty());
            assert_eq!(to_let_go(&[(10, 3 * s), (10, 2 * s), (10, s)], 15, 30), vec![0, 1]);
            assert_eq!(to_let_go(&[(10, MOST_AGE + s), (10, s)], 0, 1000), vec![0]);
        }

        #[test]
        fn runs_follow_the_committed_bits() {
            let bits: Vec<AtomicU64> = vec![AtomicU64::new(0b1011 | 1 << 63), AtomicU64::new(0b1)];
            assert_eq!(runs(&bits, 128), vec![(0, 2), (3, 1), (63, 2)]);
            assert_eq!(runs(&bits, 2), vec![(0, 2)]);
            assert!(runs(&[AtomicU64::new(0)], 64).is_empty());
        }
    }
}

#[derive(Clone)]
struct Slice {
    section: Arc<Section>,
    index: usize,
}

#[derive(Default)]
struct Physical {
    views: BTreeMap<usize, (usize, Slice)>,
    holes: HashMap<usize, usize>,
}

impl Physical {
    fn touched(&self, wanted: &[(usize, usize)]) -> Vec<(usize, usize)> {
        wanted
            .iter()
            .map(|&(at, len)| {
                let end = at.saturating_add(len.max(1));
                let first = self
                    .views
                    .range(..=at)
                    .next_back()
                    .filter(|(base, (size, _))| *base + size > at)
                    .map(|(base, (size, _))| (*base, *base + size));
                let (mut lo, mut hi) = (at, end);
                if let Some((b, e)) = first {
                    lo = lo.min(b);
                    hi = hi.max(e);
                }
                if let Some((b, (size, _))) = self.views.range(at.saturating_add(1)..end).next_back() {
                    hi = hi.max(b + size);
                }
                (lo, hi - lo)
            })
            .collect()
    }

    fn slice_at(&self, at: usize) -> Option<Slice> {
        self.views
            .range(..=at)
            .next_back()
            .filter(|(base, (size, _))| at < *base + size)
            .map(|(base, (_, s))| Slice {
                index: s.index + (at - base) / PAGE,
                section: s.section.clone(),
            })
    }
}

struct Pages {
    next_page: usize,
    pages: HashMap<usize, Slice>,
}

const FIRST_PAGE: usize = 0x10_0000;
const PAGE_LIMIT: usize = 1 << 25;

impl Pages {
    fn take(&mut self, n: usize) -> Option<usize> {
        let len = n.checked_mul(FRAMES)?;
        let end = self.next_page.checked_add(len);
        if let Some(end) = end.filter(|&end| end <= PAGE_LIMIT) {
            let first = self.next_page;
            self.next_page = end;
            return Some(first);
        }
        static REUSING: std::sync::Once = std::sync::Once::new();
        REUSING.call_once(|| {
            tracing::info!("page numbers reach the title's 21 bits: freed ones given again");
        });
        self.next_page = PAGE_LIMIT;
        let mut used: Vec<usize> = self.pages.keys().copied().collect();
        used.sort_unstable();
        free_run(used, len)
    }
}

fn free_run(used: impl IntoIterator<Item = usize>, len: usize) -> Option<usize> {
    let mut start = FIRST_PAGE;
    for at in used.into_iter().chain([PAGE_LIMIT]) {
        if at.checked_sub(start).is_some_and(|gap| gap >= len) {
            return Some(start);
        }
        start = start.max(at.checked_add(FRAMES)?);
    }
    None
}

#[derive(Default)]
struct Shown {
    pages: HashMap<(usize, usize), Vec<usize>>,
    long: Vec<(usize, usize, usize, usize)>,
}

const SHORT: usize = 64;

static SHOWN: LazyLock<RwLock<Shown>> = LazyLock::new(Default::default);

fn shown_mut() -> RwLockWriteGuard<'static, Shown> {
    SHOWN.write().unwrap_or_else(|e| e.into_inner())
}

impl Shown {
    fn note(&mut self, base: usize, len: usize, slice: &Slice) {
        let section = Arc::as_ptr(&slice.section) as usize;
        if len / PAGE > SHORT {
            self.long.push((base, len, section, slice.index));
            return;
        }
        for k in 0..len / PAGE {
            self.pages.entry((section, slice.index + k)).or_default().push(base + k * PAGE);
        }
    }

    fn forget(&mut self, base: usize, len: usize, slice: &Slice) {
        if len / PAGE > SHORT {
            self.long.retain(|view| view.0 != base);
            return;
        }
        let section = Arc::as_ptr(&slice.section) as usize;
        for k in 0..len / PAGE {
            let key = (section, slice.index + k);
            if let Some(at) = self.pages.get_mut(&key) {
                at.retain(|&at| at != base + k * PAGE);
                if at.is_empty() {
                    self.pages.remove(&key);
                }
            }
        }
    }

    fn at(&self, slice: &Slice) -> Vec<(usize, usize)> {
        let section = Arc::as_ptr(&slice.section) as usize;
        let mut out: Vec<(usize, usize)> =
            self.pages.get(&(section, slice.index)).into_iter().flatten().map(|&at| (at, PAGE)).collect();
        for &(base, len, of, index) in &self.long {
            if of == section && (index..index + len / PAGE).contains(&slice.index) {
                out.push((base + (slice.index - index) * PAGE, PAGE));
            }
        }
        out
    }
}

pub(crate) fn stream_notice() -> bool {
    static ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("LEILA_STREAM_NOTICE").is_none_or(|v| v != "0"));
    *ON
}

static PHYSICAL: LazyLock<Mutex<Physical>> = LazyLock::new(Default::default);

fn physical() -> Held {
    let guard = PHYSICAL.lock().unwrap_or_else(|e| e.into_inner());
    HOLDING.set(true);
    Held(guard)
}

fn remapping_and_views(wanted: &[(usize, usize)]) -> (leila_gpu::Remapping, Held) {
    if !leila_gpu::title_memory_by_range() {
        let changing = leila_gpu::title_memory_remapping();
        return (changing, physical());
    }
    let mut ranges = physical().touched(wanted);
    loop {
        let changing = leila_gpu::title_memory_remapping_of(&ranges);
        let held = physical();
        let now = held.touched(wanted);
        if now.iter().all(|&(at, len)| ranges.iter().any(|&(a, l)| a <= at && at + len <= a + l)) {
            return (changing, held);
        }
        drop(held);
        drop(changing);
        ranges.extend(now);
    }
}

thread_local! {
    static HOLDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct Held(MutexGuard<'static, Physical>);

impl std::ops::Deref for Held {
    type Target = Physical;
    fn deref(&self) -> &Physical {
        &self.0
    }
}

impl std::ops::DerefMut for Held {
    fn deref_mut(&mut self) -> &mut Physical {
        &mut self.0
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        HOLDING.set(false);
    }
}

static PAGES: LazyLock<RwLock<Pages>> = LazyLock::new(|| {
    RwLock::new(Pages {
        next_page: FIRST_PAGE,
        pages: HashMap::new(),
    })
});

fn page_table() -> RwLockReadGuard<'static, Pages> {
    PAGES.read().unwrap_or_else(|e| e.into_inner())
}

fn page_table_mut() -> RwLockWriteGuard<'static, Pages> {
    PAGES.write().unwrap_or_else(|e| e.into_inner())
}

pub extern "system" fn XMemAllocatePhysicalPages(
    flags: u64,
    count: *mut usize,
    pages: *mut usize,
) -> BOOL {
    if count.is_null() || pages.is_null() {
        return 0;
    }
    let n = unsafe { *count };
    let Some(size) = n.checked_mul(PAGE).filter(|&s| s > 0) else {
        return 0;
    };
    let dir = on_wine().then(|| PAGE_FILES.get()).flatten().map(PathBuf::as_path);
    let reused = (dir.is_none() && !on_wine() && kept::limit() != 0).then(|| kept::take(n)).flatten();
    let section = match reused.map_or_else(|| Section::new(size, n, dir), |k| Ok(Section::reused(k))) {
        Ok(section) => Arc::new(section),
        Err(error) => {
            tracing::warn!(n, file_backed = dir.is_some(), %error, "XMemAllocatePhysicalPages failed");
            unsafe { count.write(0) };
            return 0;
        }
    };
    if dir.is_some() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::info!(
                pages = n,
                bytes = size,
                "XMem physical pages backed by temporary sparse files"
            )
        });
    }
    tracing::debug!(
        n,
        flags = format_args!("{flags:#x}"),
        "XMemAllocatePhysicalPages"
    );
    leila_gpu::title_memory_section(
        section.handle as usize,
        size as u64,
        section.native_gpu_importable(),
    );
    if section.whole_committed() {
        leila_gpu::title_memory_section_committed(section.handle as usize);
    }
    leila_gpu::procmem::section_made(size as u64);
    let mut table = page_table_mut();
    let Some(first) = table.take(n) else {
        drop(table);
        tracing::warn!(n, "XMemAllocatePhysicalPages: out of page numbers");
        unsafe { count.write(0) };
        return 0;
    };
    for index in 0..n {
        let slice = Slice {
            section: section.clone(),
            index,
        };
        table.pages.insert(first + index * FRAMES, slice);
    }
    drop(table);
    if trace_sections() {
        tracing::info!(section = section.handle as usize, first_page = first, pages = n, "xmem physical pages allocated");
    }
    for index in 0..n {
        unsafe { pages.add(index).write(first + index * FRAMES) };
    }
    1
}

const FRAMES: usize = PAGE >> 12;

pub extern "system" fn XMemFreePhysicalPages(n: usize, pages: *const usize) -> BOOL {
    if pages.is_null() {
        return 0;
    }
    let numbers = unsafe { std::slice::from_raw_parts(pages, n) }.to_vec();
    let mut table = page_table_mut();
    let gone: Vec<Slice> = numbers.iter().filter_map(|number| table.pages.remove(number)).collect();
    drop(table);
    if trace_sections() {
        let mut by_section = BTreeMap::new();
        for slice in &gone {
            *by_section.entry(slice.section.handle as usize).or_insert(0usize) += 1;
        }
        for (section, pages) in by_section {
            tracing::info!(section, pages, "xmem physical pages freed");
        }
    }
    drop(gone);
    1
}

struct View {
    at: MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
    #[expect(dead_code, reason = "held for the mapped view")]
    owner: Arc<Section>,
}

impl View {
    fn map(slice: &Slice, n: usize) -> Option<View> {
        use leila_gpu::memcalls::sys::{FILE_MAP_WRITE, MapViewOfFile};
        let (offset, len) = ((slice.index * PAGE) as u64, n * PAGE);
        let at = unsafe {
            MapViewOfFile(
                slice.section.handle,
                FILE_MAP_WRITE,
                (offset >> 32) as u32,
                offset as u32,
                len,
            )
        };
        if at.Value.is_null() {
            tracing::warn!(error = %std::io::Error::last_os_error(), n, "physical pages not mapped for a write");
            return None;
        }
        let view = View {
            at,
            len,
            owner: slice.section.clone(),
        };
        if !slice.section.commit_view(at.Value as usize, len) {
            tracing::warn!(error = %std::io::Error::last_os_error(), n, "physical pages not committed for a write");
            return None;
        }
        Some(view)
    }

    fn bytes(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.at.Value.cast(), self.len) }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        use leila_gpu::memcalls::sys::UnmapViewOfFile;
        unsafe { UnmapViewOfFile(self.at) };
    }
}

fn runs(pages: &[usize], offset: usize, len: usize) -> Option<Vec<(Slice, usize)>> {
    let end = offset.checked_add(len)?;
    let pages = pages.get(offset / PAGE..end.div_ceil(PAGE))?;
    let table = page_table();
    let mut runs: Vec<(Slice, usize)> = Vec::new();
    for page in pages {
        let Some(slice) = table.pages.get(page) else {
            tracing::warn!(page, offset, len, "a physical page the title does not own (any more)");
            return None;
        };
        match runs.last_mut() {
            Some((first, n))
                if Arc::ptr_eq(&first.section, &slice.section)
                    && slice.index == first.index + *n =>
            {
                *n += 1;
            }
            _ => runs.push((slice.clone(), 1)),
        }
    }
    Some(runs)
}

pub(crate) fn pages_known(pages: &[usize], offset: usize, len: usize) -> bool {
    let table = page_table();
    pages
        .get(offset / PAGE..(offset + len).div_ceil(PAGE))
        .is_some_and(|pages| pages.iter().all(|page| table.pages.contains_key(page)))
}

pub(crate) fn pages_shown(pages: &[usize], offset: usize, len: usize) -> Vec<(usize, usize)> {
    let numbers = pages.get(offset / PAGE..(offset + len).div_ceil(PAGE)).unwrap_or_default();
    let slices: Vec<Slice> = {
        let table = page_table();
        numbers.iter().filter_map(|n| table.pages.get(n)).cloned().collect()
    };
    let shown = SHOWN.read().unwrap_or_else(|e| e.into_inner());
    let mut at: Vec<(usize, usize)> = slices.iter().flat_map(|slice| shown.at(slice)).collect();
    at.sort_unstable();
    at
}

pub(crate) fn write_physical(pages: &[usize], offset: usize, data: &[u8]) -> bool {
    let Some(runs) = runs(pages, offset, data.len()) else {
        return false;
    };
    let (mut within, mut done) = (offset % PAGE, 0);
    for (slice, n) in &runs {
        let k = (n * PAGE - within).min(data.len() - done);
        if let Some(at) = slice.section.window(slice.index, *n) {
            unsafe { std::ptr::copy_nonoverlapping(data[done..].as_ptr(), (at + within) as *mut u8, k) };
        } else {
            let Some(mut view) = View::map(slice, *n) else {
                return false;
            };
            view.bytes()[within..within + k].copy_from_slice(&data[done..done + k]);
        }
        (within, done) = (0, done + k);
    }
    true
}

pub(crate) struct PageWindow {
    view: Window,
    within: usize,
    len: usize,
}

enum Window {
    Kept(usize, #[expect(dead_code, reason = "held for the view")] Arc<Section>),
    Own(View),
}

impl PageWindow {
    pub(crate) fn bytes(&mut self) -> &mut [u8] {
        let (within, len) = (self.within, self.len);
        match &mut self.view {
            Window::Kept(at, _) => unsafe { std::slice::from_raw_parts_mut((*at + within) as *mut u8, len) },
            Window::Own(view) => &mut view.bytes()[within..within + len],
        }
    }
}

pub(crate) fn page_window(pages: &[usize], offset: usize, len: usize) -> Option<PageWindow> {
    let runs = runs(pages, offset, len)?;
    let [(slice, n)] = runs.as_slice() else {
        return None;
    };
    let view = match slice.section.window(slice.index, *n) {
        Some(at) => Window::Kept(at, slice.section.clone()),
        None => Window::Own(View::map(slice, *n)?),
    };
    Some(PageWindow {
        view,
        within: offset % PAGE,
        len,
    })
}

pub(crate) fn shown_at(pages: &[usize], offset: usize, len: usize) -> Vec<(usize, usize)> {
    let Some(end) = offset.checked_add(len) else {
        return Vec::new();
    };
    let first = offset / PAGE;
    let Some(touched) = pages.get(first..end.div_ceil(PAGE)) else {
        return Vec::new();
    };
    let slices: Vec<Option<Slice>> = {
        let table = page_table();
        touched.iter().map(|page| table.pages.get(page).cloned()).collect()
    };
    let mut pieces: Vec<(usize, usize)> = Vec::new();
    {
        let shown = SHOWN.read().unwrap_or_else(|e| e.into_inner());
        for (i, slice) in slices.iter().enumerate() {
            let Some(slice) = slice else { continue };
            let lo = if i == 0 { offset % PAGE } else { 0 };
            let hi = (end - (first + i) * PAGE).min(PAGE);
            pieces.extend(shown.at(slice).into_iter().map(|(at, _)| (at + lo, hi - lo)));
        }
    }
    pieces.sort_unstable();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (at, bytes) in pieces {
        match runs.last_mut() {
            Some((start, n)) if *start + *n == at => *n += bytes,
            _ => runs.push((at, bytes)),
        }
    }
    runs
}

pub(crate) fn pages_written(pages: &[usize], offset: usize, len: usize) {
    if len == 0 {
        return;
    }
    for (at, bytes) in shown_at(pages, offset, len) {
        if stream_notice() {
            leila_gpu::stream_memory_written(at, bytes, true);
        } else {
            leila_gpu::title_memory_written(at, bytes, true);
        }
    }
}

static MAPPING: [std::sync::atomic::AtomicU64; 17] = [const { std::sync::atomic::AtomicU64::new(0) }; 17];

pub(crate) fn map_costs() -> Option<String> {
    static BEFORE: Mutex<[u64; SOFT_FIELDS]> = Mutex::new([0; SOFT_FIELDS]);
    let mapping: [u64; 17] = std::array::from_fn(|i| MAPPING[i].swap(0, Ordering::Relaxed));
    let mut soft = soft_since(&mut BEFORE.lock().unwrap_or_else(|e| e.into_inner())).to_vec();
    soft[Soft::ReadBytes as usize] >>= 10;
    soft.push(LAZY_N.load(Ordering::Relaxed) as u64);
    let books = lazy_views() || soft_views() != 0;
    let n: Vec<u64> = mapping.iter().chain(if books { &soft[..] } else { &[] }).copied().collect();
    let time = |i: usize| matches!(i, 2 | 3 | 4 | 6 | 8 | 10 | 12 | 14);
    (n[0] + n[5] > 0).then(|| {
        let all: Vec<String> = n
            .iter()
            .enumerate()
            .map(|(i, &n)| if time(i) { n / 1_000_000 } else { n })
            .map(|n| n.to_string())
            .collect();
        all.join("\t")
    })
}

#[derive(Clone, Copy)]
enum Call {
    Unmap = 7,
    Split = 9,
    Map = 11,
    Commit = 13,
}

fn counted<T>(call: Call, f: impl FnOnce() -> T) -> T {
    if !super::dstorage::stream_log::on() {
        return f();
    }
    let started = std::time::Instant::now();
    let done = f();
    MAPPING[call as usize].fetch_add(1, Ordering::Relaxed);
    MAPPING[call as usize + 1].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    done
}

struct Costed {
    started: std::time::Instant,
    pages: Option<usize>,
    waited: u64,
}

impl Costed {
    fn begin(pages: Option<usize>) -> Option<Costed> {
        super::dstorage::stream_log::on().then(|| Costed { started: std::time::Instant::now(), pages, waited: 0 })
    }
}

impl Drop for Costed {
    fn drop(&mut self) {
        let ns = self.started.elapsed().as_nanos() as u64;
        let Some(pages) = self.pages else {
            MAPPING[5].fetch_add(1, Ordering::Relaxed);
            MAPPING[6].fetch_add(ns, Ordering::Relaxed);
            return;
        };
        for (i, n) in [1, pages as u64, ns].into_iter().enumerate() {
            MAPPING[i].fetch_add(n, Ordering::Relaxed);
        }
        MAPPING[3].fetch_max(ns, Ordering::Relaxed);
        MAPPING[4].fetch_add(self.waited, Ordering::Relaxed);
    }
}

fn lean() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("LEILA_MAP_LEAN").is_none_or(|v| v != "0"));
    *ON
}

pub(crate) fn lift_thread() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    static ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("LEILA_STREAM_PRIORITY").is_none_or(|v| v != "0"));
    if !*ON {
        return;
    }
    unsafe {
        let thread = GetCurrentThread();
        if matches!(GetThreadPriority(thread), -2..0) {
            SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL);
        }
    }
}

fn parse_port_mode(raw: Option<&str>) -> Option<bool> {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("1" | "true" | "on") => Some(true),
        Some("0" | "false" | "off") => Some(false),
        _ => None,
    }
}

fn port_on() -> bool {
    static ON: LazyLock<bool> =
        LazyLock::new(|| parse_port_mode(std::env::var("LEILA_PORT_CONSTANTS").ok().as_deref()).unwrap_or_default());
    *ON
}

static LOW_RESERVATIONS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

static ARRANGED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn low_hit_said(how: &str, at: usize, len: usize, detail: std::fmt::Arguments) {
    if !port_on() {
        return;
    }
    let hit = LOW_RESERVATIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|&(r, rl)| at < r + rl && r < at + len.max(1));
    if !hit {
        return;
    }
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 32 {
        tracing::info!(how, at = format_args!("{at:#x}"), len, %detail, "renderer port 1: a mapping into the 32-bit heap");
    }
}

fn arrange(base: usize, pages: &[usize]) {
    low_hit_said("XMemMapPhysicalPages", base, pages.len() * PAGE, format_args!("first page {:?}", pages.first()));
    let Some((first, bytes)) = LOW_RESERVATIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .copied()
        .find(|&(at, len)| at <= base && base + pages.len() * PAGE <= at + len)
    else {
        return;
    };
    let mut table = page_table_mut();
    let Some(section) = pages.first().and_then(|p| table.pages.get(p)).map(|s| s.section.clone()) else {
        tracing::info!(at = format_args!("{base:#x}"), "renderer port 1: arrange: first page unknown");
        return;
    };
    if section.pages * PAGE < bytes
        || !pages.iter().all(|p| table.pages.get(p).is_some_and(|s| Arc::ptr_eq(&s.section, &section)))
    {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 4 {
            tracing::warn!(
                at = format_args!("{base:#x}"),
                pages = pages.len(),
                section_pages = section.pages,
                reservation = bytes / PAGE,
                "renderer port 1: pages mapped into the 32-bit heap are not of one section as big as it: left where they are"
            );
        }
        return;
    }
    let fresh = |index: usize| section.committed[index / 64].load(Ordering::Acquire) >> (index % 64) & 1 == 0;
    let mut owner: HashMap<usize, usize> = table
        .pages
        .iter()
        .filter(|(_, s)| Arc::ptr_eq(&s.section, &section))
        .map(|(&number, s)| (s.index, number))
        .collect();
    let mut moved = 0u64;
    for (i, number) in pages.iter().enumerate() {
        let want = (base - first) / PAGE + i;
        let Some(have) = table.pages.get(number).map(|s| s.index) else {
            continue;
        };
        if have == want {
            continue;
        }
        if !fresh(have) || !fresh(want) {
            ARRANGED[1].fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if let Some(other) = owner.get(&want).copied()
            && let Some(slice) = table.pages.get_mut(&other)
        {
            slice.index = have;
            owner.insert(have, other);
        }
        if let Some(slice) = table.pages.get_mut(number) {
            slice.index = want;
        }
        owner.insert(want, *number);
        moved += 1;
    }
    if moved == 0 {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::info!(
                at = format_args!("{base:#x}"),
                pages = pages.len(),
                not_fresh = ARRANGED[1].load(Ordering::Relaxed),
                "renderer port 1: pages mapped into the 32-bit heap: none given another slice (in order already, or not fresh)"
            );
        }
    }
    if moved > 0 {
        let all = ARRANGED[0].fetch_add(moved, Ordering::Relaxed) + moved;
        tracing::info!(
            at = format_args!("{base:#x}"),
            pages = pages.len(),
            moved,
            all,
            not_fresh = ARRANGED[1].load(Ordering::Relaxed),
            "renderer port 1: the title's 32-bit graphics pages given their section's slices in address order"
        );
    }
}

fn remap_same() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("LEILA_REMAP_SAME").is_none_or(|v| v != "0"));
    *ON
}

static REMAP_SAVED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn remap_saved(pages: usize) {
    let calls = REMAP_SAVED[0].fetch_add(1, Ordering::Relaxed) + 1;
    let all = REMAP_SAVED[1].fetch_add(pages as u64, Ordering::Relaxed) + pages as u64;
    if calls == 1 || calls.is_multiple_of(4096) {
        tracing::info!(calls, pages = all, "page mappings that showed the same pages already were left alone (LEILA_REMAP_SAME=0 maps them again)");
    }
}

impl Physical {
    fn shows(&self, at: usize, slice: &Slice) -> bool {
        self.slice_at(at).is_some_and(|shown| Arc::ptr_eq(&shown.section, &slice.section) && shown.index == slice.index)
    }
}

pub extern "system" fn XMemMapPhysicalPages(
    address: *mut c_void,
    n: usize,
    pages: *const usize,
) -> *mut c_void {
    map_pages(address, n, pages, lazy_views() || soft_views() & SOFT_POOL != 0)
}

fn map_pages(address: *mut c_void, n: usize, pages: *const usize, lazy: bool) -> *mut c_void {
    let base = address as usize;
    if in_private_heap(base, n * PAGE) {
        return address;
    }
    let pages = (!pages.is_null()).then(|| unsafe { std::slice::from_raw_parts(pages, n) }.to_vec());
    if port_on()
        && let Some(pages) = &pages
    {
        arrange(base, pages);
    }
    let mut costed = Costed::begin(Some(n));
    let _called = leila_gpu::timeline::span("the title's XMemMapPhysicalPages");
    let _busy = Busy::begin();
    let (_changing, mut physical) = remapping_and_views(&[(base, n * PAGE)]);
    if let Some(costed) = &mut costed {
        costed.waited = costed.started.elapsed().as_nanos() as u64;
    }
    if let Some(pages) = &pages
        && n > 0
        && remap_same()
        && {
            let table = page_table();
            pages.iter().enumerate().all(|(i, page)| table.pages.get(page).is_some_and(|slice| physical.shows(base + i * PAGE, slice)))
        }
    {
        remap_saved(n);
        return address;
    }
    let Some(pages) = pages else {
        unmap(&mut physical, base, n * PAGE);
        return address;
    };
    let slices: Vec<Option<Slice>> = {
        let table = page_table();
        pages.iter().map(|page| table.pages.get(page).cloned()).collect()
    };
    if let Some(i) = (0..n).find(|&i| slices[i].is_none()) {
        tracing::warn!(page = pages[i], "XMemMapPhysicalPages: unknown page, nothing changed");
        return std::ptr::null_mut();
    }
    unmap(&mut physical, base, n * PAGE);
    let mut i = 0;
    while i < n {
        let Some(first) = slices[i].clone() else {
            tracing::warn!(page = pages[i], "XMemMapPhysicalPages: unknown page");
            return std::ptr::null_mut();
        };
        let run = 1 + slices[i + 1..]
            .iter()
            .zip(1..)
            .take_while(|&(slice, k)| {
                slice.as_ref().is_some_and(|s| {
                    Arc::ptr_eq(&s.section, &first.section) && s.index == first.index + k
                })
            })
            .count();
        if !place(&mut physical, base + i * PAGE, run * PAGE, first, lazy.then_some(Soft::NotedPool)) {
            return std::ptr::null_mut();
        }
        views_counted(if lazy { leila_gpu::memcalls::Fix::ViewsNotedTitle } else { leila_gpu::memcalls::Fix::ViewsMappedTitle });
        i += run;
    }
    address
}

fn views_counted(what: leila_gpu::memcalls::Fix) {
    if leila_gpu::memcalls::on() {
        leila_gpu::memcalls::fix(what, 1);
    }
}

pub extern "system" fn XMemMapPhysicalPagesScatter(
    addresses: *const *mut c_void,
    n: usize,
    pages: *const usize,
) -> BOOL {
    if addresses.is_null() {
        return 0;
    }
    if PRIVATE_HEAP[1].load(Ordering::Relaxed) != 0 {
        let all = (0..n).all(|i| in_private_heap(unsafe { *addresses.add(i) } as usize, PAGE));
        if all {
            return 1;
        }
    }
    lift_thread();
    if side_by_side() > 1 && n > 1 {
        let wanted: Vec<(usize, usize)> = (0..n)
            .map(|i| unsafe { (*addresses.add(i) as usize, if pages.is_null() { 0 } else { *pages.add(i) }) })
            .collect();
        if wanted.iter().all(|w| w.0 % PAGE == 0) {
            return scatter(&wanted).into();
        }
    }
    for i in 0..n {
        let (address, page) = unsafe {
            (
                *addresses.add(i),
                if pages.is_null() || *pages.add(i) == 0 {
                    std::ptr::null()
                } else {
                    pages.add(i)
                },
            )
        };
        if XMemMapPhysicalPages(address, 1, page).is_null() {
            return 0;
        }
    }
    1
}

pub fn map_alias(to: u64, from: u64, len: u64) -> bool {
    let _costed = Costed::begin(None);
    alias(to, from, len)
}

fn alias(to: u64, from: u64, len: u64) -> bool {
    alias_as(to, from, len, alias_runs(), soft_views() & SOFT_COPIES != 0)
}

fn alias_as(to: u64, from: u64, len: u64, runs_in_one: bool, lazy: bool) -> bool {
    let (to, from, len) = (to as usize, from as usize, len as usize);
    let lazy = lazy.then_some(Soft::NotedCopies);
    let _busy = Busy::begin();
    let (_changing, mut physical) = remapping_and_views(&[(to, len)]);
    alias_held(&mut physical, to, from, len, runs_in_one, lazy)
}

fn alias_held(physical: &mut Physical, to: usize, from: usize, len: usize, runs_in_one: bool, lazy: Option<Soft>) -> bool {
    low_hit_said("page-mapping copy", to, len, format_args!("from {from:#x}"));
    if from != 0
        && len > 0
        && remap_same()
        && (0..len).step_by(PAGE).all(|k| physical.slice_at(from + k).is_some_and(|slice| physical.shows(to + k, &slice)))
    {
        remap_saved(len.div_ceil(PAGE));
        return true;
    }
    let mut slices = Vec::with_capacity(len / PAGE);
    if from != 0 {
        for k in (0..len).step_by(PAGE) {
            let Some(slice) = physical.slice_at(from + k) else {
                return false;
            };
            slices.push(slice);
        }
    }
    unmap(physical, to, len);
    if from == 0 {
        return true;
    }
    if to < from + len && from < to + len {
        for (k, slice) in slices.into_iter().enumerate() {
            if !place(physical, to + k * PAGE, PAGE, slice, lazy) {
                return false;
            }
        }
        return true;
    }
    if len == PAGE
        && let Some(slice) = slices.pop()
    {
        if super::dstorage::stream_log::on() {
            MAPPING[15].fetch_add(1, Ordering::Relaxed);
        }
        return place(physical, to, PAGE, slice, lazy);
    }
    let runs = runs_of(&slices);
    if super::dstorage::stream_log::on() {
        MAPPING[15].fetch_add(slices.len() as u64, Ordering::Relaxed);
        MAPPING[16].fetch_add((slices.len() - runs.len()) as u64, Ordering::Relaxed);
    }
    if runs_in_one && lazy.is_none() {
        let mut k = 0;
        for run in runs {
            let base = to + k * PAGE;
            let len = run * PAGE;
            let one = run > 1
                && if one_placeholder(physical, base, len) {
                    if !map(physical, base, len, slices[k].clone()) {
                        return false;
                    }
                    true
                } else {
                    (k..k + run).all(|page| !physical.holes.contains_key(&(to + page * PAGE)))
                        && map_as(physical, base, len, slices[k].clone(), true)
                };
            if !one {
                for page in k..k + run {
                    if !map(physical, to + page * PAGE, PAGE, slices[page].clone()) {
                        return false;
                    }
                }
            }
            k += run;
        }
        return true;
    }
    for (k, slice) in slices.into_iter().enumerate() {
        if !place(physical, to + k * PAGE, PAGE, slice, lazy) {
            return false;
        }
    }
    true
}

fn one_placeholder(physical: &mut Physical, base: usize, len: usize) -> bool {
    const MEM_COALESCE_PLACEHOLDERS: u32 = 0x1;
    if physical.holes.get(&base) == Some(&len) {
        return true;
    }
    let mut parts = Vec::new();
    let mut at = base;
    while at < base + len {
        match physical.holes.get(&at) {
            Some(&part) if part > 0 && at + part <= base + len => {
                parts.push(at);
                at += part;
            }
            _ => return false,
        }
    }
    if parts.len() < 2 {
        return false;
    }
    let joined = counted(Call::Split, || unsafe {
        VirtualFree(base as *mut c_void, len, MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS)
    }) != 0;
    if joined {
        for part in parts {
            physical.holes.remove(&part);
        }
        physical.holes.insert(base, len);
    }
    joined
}

fn runs_of(slices: &[Slice]) -> Vec<usize> {
    let mut runs: Vec<usize> = Vec::new();
    for (k, slice) in slices.iter().enumerate() {
        let continues = k > 0 && {
            let before = &slices[k - 1];
            Arc::ptr_eq(&before.section, &slice.section) && before.index + 1 == slice.index
        };
        match runs.last_mut() {
            Some(run) if continues => *run += 1,
            _ => runs.push(1),
        }
    }
    runs
}

fn alias_runs() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("LEILA_MAP_RUNS").is_some_and(|v| v == "1"));
    *ON
}

pub fn map_aliases(ranges: &[(u64, u64, u64)]) -> bool {
    let _costed = Costed::begin(None);
    lift_thread();
    if side_by_side() <= 1 {
        return one_after_another(ranges);
    }
    let pages: Vec<(usize, Option<usize>)> = ranges
        .iter()
        .flat_map(|&(to, from, len)| {
            (0..len as usize).step_by(PAGE).map(move |k| (to as usize + k, (from != 0).then_some(from as usize + k)))
        })
        .collect();
    if pages.iter().any(|p| p.0 % PAGE != 0 || p.1.is_some_and(|from| from % PAGE != 0)) {
        return one_after_another(ranges);
    }
    if map_once() {
        return leila_gpu::title_memory_notes_gathered(|| map_aliases_by_page(&pages));
    }
    map_aliases_by_page(&pages)
}

fn one_after_another(ranges: &[(u64, u64, u64)]) -> bool {
    if map_once() {
        return alias_all(ranges, alias_runs(), soft_views() & SOFT_COPIES != 0);
    }
    ranges.iter().all(|&(to, from, len)| alias(to, from, len))
}

fn map_once() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("LEILA_MAP_ONCE").is_some_and(|v| v == "1"));
    *ON
}

fn remap_timing() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("LEILA_REMAP_TIMING").is_some_and(|v| v == "1"));
    *ON
}

struct Alias {
    to: usize,
    from: usize,
    len: usize,
    constant: bool,
}

fn aliases_of(ranges: &[(u64, u64, u64)]) -> Vec<Alias> {
    let mut out: Vec<Alias> = Vec::with_capacity(ranges.len());
    for &(to, from, len) in ranges {
        let (to, from, len) = (to as usize, from as usize, len as usize);
        if len == PAGE
            && from != 0
            && let Some(last) = out.last_mut()
            && last.from == from
            && last.to.checked_add(last.len) == Some(to)
            && (last.constant || last.len == PAGE)
        {
            last.len += PAGE;
            last.constant = true;
            continue;
        }
        out.push(Alias { to, from, len, constant: false });
    }
    out
}

fn alias_all(ranges: &[(u64, u64, u64)], runs_in_one: bool, lazy: bool) -> bool {
    let lazy = lazy.then_some(Soft::NotedCopies);
    let aliases = aliases_of(ranges);
    if aliases.is_empty() {
        return true;
    }
    let mut wanted: Vec<(usize, usize)> = Vec::with_capacity(aliases.len());
    for one in &aliases {
        match wanted.last_mut() {
            Some((at, len)) if at.checked_add(*len) == Some(one.to) => *len += one.len,
            _ => wanted.push((one.to, one.len)),
        }
    }
    let _busy = Busy::begin();
    let started = remap_timing().then(std::time::Instant::now);
    let (_changing, mut physical) = remapping_and_views(&wanted);
    let held = started.map(|_| std::time::Instant::now());
    let ok = leila_gpu::title_memory_notes_gathered(|| {
        aliases.iter().all(|one| match one.constant {
            true => alias_constant(&mut physical, one.to, one.from, one.len / PAGE, lazy),
            false => alias_held(&mut physical, one.to, one.from, one.len, runs_in_one, lazy),
        })
    });
    if let (Some(started), Some(held)) = (started, held) {
        let total = started.elapsed();
        if total >= std::time::Duration::from_millis(5) {
            tracing::info!(
                ranges = ranges.len(),
                joined = aliases.len(),
                ok,
                total_us = total.as_micros() as u64,
                locks_us = held.duration_since(started).as_micros() as u64,
                map_us = held.elapsed().as_micros() as u64,
                "slow page-mapping copy, mapped at once (LEILA_MAP_ONCE)"
            );
        }
    }
    ok
}

fn alias_constant(physical: &mut Physical, to: usize, from: usize, n: usize, lazy: Option<Soft>) -> bool {
    let len = n * PAGE;
    if from < to + len && to < from + PAGE {
        return (0..n).all(|k| alias_held(physical, to + k * PAGE, from, PAGE, false, lazy));
    }
    let Some(slice) = physical.slice_at(from) else {
        return false;
    };
    let mut todo: Vec<usize> = Vec::with_capacity(n);
    for k in 0..n {
        let at = to + k * PAGE;
        if remap_same() && physical.shows(at, &slice) {
            remap_saved(1);
        } else {
            todo.push(at);
        }
    }
    let mut k = 0;
    while k < todo.len() {
        let first = k;
        while k + 1 < todo.len() && todo[k + 1] == todo[k] + PAGE {
            k += 1;
        }
        k += 1;
        unmap(physical, todo[first], (k - first) * PAGE);
    }
    if super::dstorage::stream_log::on() {
        MAPPING[15].fetch_add(todo.len() as u64, Ordering::Relaxed);
    }
    todo.into_iter().all(|at| place(physical, at, PAGE, slice.clone(), lazy))
}

fn map_aliases_by_page(pages: &[(usize, Option<usize>)]) -> bool {
    let groups = groups_of(pages);
    {
        let _busy = Busy::begin();
        let physical = physical();
        if let Some(from) = missing_source(pages, |page| physical.slice_at(page).is_some()) {
            tracing::warn!(from = format_args!("{from:#x}"), "a page-mapping copy from a page that is not mapped: nothing changed");
            return false;
        }
    }
    let mut ok = true;
    for &(start, end) in &groups {
        let _busy = Busy::begin();
        let next: Vec<(usize, usize)> = pages[start..end].iter().map(|p| (p.0, PAGE)).collect();
        let (_changing, mut physical) = remapping_and_views(&next);
        let mut ops: Vec<Op> = Vec::with_capacity(end - start);
        for &(to, from) in &pages[start..end] {
            let slice = match from {
                Some(from) => match physical.slice_at(from) {
                    Some(slice) => Some(slice),
                    None => return false,
                },
                None => None,
            };
            ops.push(Op::new(to, slice));
        }
        ok &= change(&mut physical, ops);
    }
    ok
}

fn groups_of(pages: &[(usize, Option<usize>)]) -> Vec<(usize, usize)> {
    let mut groups = Vec::new();
    let mut at = 0;
    while at < pages.len() {
        let start = at;
        let mut touched = std::collections::HashSet::new();
        for &(to, from) in &pages[at..] {
            if at - start == GROUP || touched.contains(&to) || from.is_some_and(|from| touched.contains(&from)) {
                break;
            }
            touched.insert(to);
            at += 1;
        }
        groups.push((start, at));
    }
    groups
}

fn missing_source(pages: &[(usize, Option<usize>)], mapped: impl Fn(usize) -> bool) -> Option<usize> {
    let mut will: std::collections::HashMap<usize, bool> = std::collections::HashMap::new();
    for &(to, from) in pages {
        if let Some(from) = from
            && !will.get(&from).copied().unwrap_or_else(|| mapped(from))
        {
            return Some(from);
        }
        will.insert(to, from.is_some());
    }
    None
}

fn scatter(wanted: &[(usize, usize)]) -> bool {
    if let Some(&(to, page)) = wanted.first() {
        low_hit_said("XMemMapPhysicalPagesScatter (side by side)", to, wanted.len() * PAGE, format_args!("first page {page:#x}, {} pages", wanted.len()));
    }
    let mut ok = true;
    let mut at = 0;
    while at < wanted.len() {
        let _busy = Busy::begin();
        let mut costed = Costed::begin(None);
        let mut ops: Vec<Op> = Vec::new();
        let next: Vec<(usize, usize)> = wanted[at..].iter().take(GROUP).map(|w| (w.0, PAGE)).collect();
        let (_changing, mut physical) = remapping_and_views(&next);
        if let Some(costed) = &mut costed {
            costed.waited = costed.started.elapsed().as_nanos() as u64;
        }
        {
            let table = page_table();
            let mut touched = std::collections::HashSet::new();
            for &(to, page) in &wanted[at..] {
                if ops.len() == GROUP || !touched.insert(to) {
                    break;
                }
                let slice = table.pages.get(&page).cloned();
                if page != 0 && slice.is_none() {
                    tracing::warn!(page, "XMemMapPhysicalPagesScatter: unknown page");
                    ok = false;
                }
                ops.push(Op::new(to, slice));
                at += 1;
            }
        }
        if let Some(costed) = &mut costed {
            costed.pages = Some(ops.len());
        }
        ok &= change(&mut physical, ops);
    }
    ok
}

const GROUP: usize = 64;

fn side_by_side() -> usize {
    if soft_views() != 0 {
        return 1;
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    if let Some(on) = leila_gpu::switched("LEILA_MAP_THREADS") {
        return if on { 8 } else { 1 };
    }
    match asked_threads() {
        Some(n) => n,
        None if BUSY.2.load(Ordering::Relaxed) => WIDE,
        None => 1,
    }
}

const WIDE: usize = 16;

fn asked_threads() -> Option<usize> {
    static ASKED: LazyLock<Option<usize>> = LazyLock::new(|| {
        match std::env::var("LEILA_MAP_THREADS") {
            Ok(v) if v.trim() == "auto" => None,
            v => Some(v.ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8).clamp(1, 32)),
        }
    });
    *ASKED
}

static BUSY: (Mutex<Option<std::time::Instant>>, AtomicU64, std::sync::atomic::AtomicBool) =
    (Mutex::new(None), AtomicU64::new(0), std::sync::atomic::AtomicBool::new(false));

struct Busy(std::time::Instant);

impl Busy {
    fn begin() -> Busy {
        Busy(std::time::Instant::now())
    }
}

fn busy_after(was: bool, spent: std::time::Duration, window: std::time::Duration) -> bool {
    spent * if was { 20 } else { 4 } > window
}

impl Drop for Busy {
    fn drop(&mut self) {
        const WINDOW: std::time::Duration = std::time::Duration::from_millis(250);
        let now = std::time::Instant::now();
        let all = BUSY.1.fetch_add((now - self.0).as_nanos() as u64, Ordering::Relaxed) + (now - self.0).as_nanos() as u64;
        let mut began = BUSY.0.lock().unwrap_or_else(|e| e.into_inner());
        let window = now - *began.get_or_insert(self.0);
        if window < WINDOW {
            return;
        }
        *began = Some(now);
        BUSY.1.store(0, Ordering::Relaxed);
        let was = BUSY.2.load(Ordering::Relaxed);
        let is = busy_after(was, std::time::Duration::from_nanos(all), window);
        if was != is {
            BUSY.2.store(is, Ordering::Relaxed);
            static SAID: AtomicU64 = AtomicU64::new(0);
            if asked_threads().is_none() && SAID.fetch_add(1, Ordering::Relaxed) < 200 {
                tracing::info!(
                    "title pages are mapped by {} (LEILA_MAP_THREADS): {:.0} ms of the last {:.0} ms went into mapping calls",
                    if is { "several threads" } else { "the caller alone" },
                    all as f64 / 1e6,
                    window.as_secs_f64() * 1e3
                );
            }
        }
    }
}

struct Op {
    at: usize,
    slice: Option<Slice>,
    had: bool,
    own: bool,
}

impl Op {
    fn new(at: usize, slice: Option<Slice>) -> Op {
        Op { at, slice, had: false, own: false }
    }

    fn run(&self) -> bool {
        if self.had {
            let gone = counted(Call::Unmap, || unsafe {
                UnmapViewOfFile2(
                    GetCurrentProcess(),
                    MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at as *mut c_void },
                    MEM_PRESERVE_PLACEHOLDER,
                )
            });
            if gone == 0 {
                return false;
            }
            views_counted(leila_gpu::memcalls::Fix::ViewsUnmapped);
        }
        let Some(slice) = &self.slice else {
            return true;
        };
        show(self.at, PAGE, slice, self.own)
    }
}

fn change(physical: &mut Physical, mut ops: Vec<Op>) -> bool {
    for op in &mut ops {
        let there = physical
            .views
            .range(..=op.at)
            .next_back()
            .filter(|(base, view)| op.at < **base + view.0)
            .map(|(base, view)| (*base, view.0));
        match there {
            Some((base, PAGE)) if base == op.at => {
                if let Some((size, slice)) = physical.views.remove(&op.at) {
                    shown_mut().forget(op.at, size, &slice);
                }
                real_gone(op.at);
                leila_gpu::title_memory_unmapping(op.at, PAGE);
                physical.holes.remove(&op.at);
                if unlazy(op.at) {
                    count(Soft::Gone, 1);
                    if op.slice.is_none() {
                        physical.holes.insert(op.at, PAGE);
                        leila_gpu::stream_retire::record_unmapped(op.at, PAGE);
                    }
                    op.own = true;
                    continue;
                }
                (op.had, op.own) = (true, lean());
            }
            Some(_) => {
                unmap(physical, op.at, PAGE);
            }
            None => {}
        }
        if op.had {
            continue;
        }
        op.own = physical.holes.remove(&op.at) == Some(PAGE) && lean();
        if op.slice.is_some() && !op.own {
            split(op.at, PAGE);
            op.own = true;
        }
    }
    let done = pool::all(ops);
    let mut ok = true;
    for (op, done) in done {
        match op.slice {
            Some(slice) if done => {
                shown_mut().note(op.at, PAGE, &slice);
                leila_gpu::title_memory_remapped(op.at, PAGE);
                leila_gpu::title_memory_view(op.at, PAGE, slice.section.handle as usize, (slice.index * PAGE) as u64);
                real_noted(op.at, PAGE, &slice);
                leila_gpu::stream_retire::record_mapped(
                    op.at,
                    PAGE,
                    leila_gpu::stream_retire::PoolClass::GpuPrimary,
                    leila_gpu::stream_retire::next_alloc_id(),
                );
                physical.views.insert(op.at, (PAGE, slice));
            }
            None if op.had && done => {
                physical.holes.insert(op.at, PAGE);
                leila_gpu::stream_retire::record_unmapped(op.at, PAGE);
            }
            _ => ok &= done,
        }
    }
    ok
}

mod pool {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};

    use super::{Op, side_by_side};

    struct Batch {
        ops: Vec<(Op, AtomicBool)>,
        next: AtomicUsize,
        left: AtomicUsize,
        over: (Mutex<bool>, Condvar),
    }

    impl Batch {
        fn work(&self) {
            loop {
                let i = self.next.fetch_add(1, Ordering::Relaxed);
                let Some((op, done)) = self.ops.get(i) else {
                    return;
                };
                done.store(op.run(), Ordering::Release);
                if self.left.fetch_sub(1, Ordering::AcqRel) == 1 {
                    *self.over.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    self.over.1.notify_all();
                }
            }
        }
    }

    struct Pool {
        batches: Mutex<VecDeque<Arc<Batch>>>,
        more: Condvar,
    }

    fn pool() -> &'static Pool {
        static POOL: OnceLock<Pool> = OnceLock::new();
        static STARTED: std::sync::Once = std::sync::Once::new();
        let pool = POOL.get_or_init(|| Pool { batches: Mutex::default(), more: Condvar::new() });
        STARTED.call_once(|| {
            let started = (1..super::asked_threads().unwrap_or(super::WIDE).max(side_by_side()))
                .filter(|i| std::thread::Builder::new().name(format!("mapping {i}")).spawn(|| serve(pool)).is_ok())
                .count();
            tracing::info!(started, "threads that map pages side by side (LEILA_MAP_THREADS=1: none)");
        });
        pool
    }

    fn serve(pool: &Pool) {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
        };
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
        let mut batches = pool.batches.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let Some(batch) = batches.front().cloned() else {
                batches = pool.more.wait(batches).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            if batch.next.load(Ordering::Relaxed) >= batch.ops.len() {
                if batches.front().is_some_and(|b| Arc::ptr_eq(b, &batch)) {
                    batches.pop_front();
                }
                continue;
            }
            drop(batches);
            batch.work();
            batches = pool.batches.lock().unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(super) fn all(ops: Vec<Op>) -> Vec<(Op, bool)> {
        if ops.len() < 3 {
            return ops
                .into_iter()
                .map(|op| {
                    let done = op.run();
                    (op, done)
                })
                .collect();
        }
        let n = ops.len();
        let batch = Arc::new(Batch {
            ops: ops.into_iter().map(|op| (op, AtomicBool::new(false))).collect(),
            next: AtomicUsize::new(0),
            left: AtomicUsize::new(n),
            over: Default::default(),
        });
        let pool = pool();
        pool.batches.lock().unwrap_or_else(|e| e.into_inner()).push_back(batch.clone());
        if n > side_by_side() {
            pool.more.notify_all();
        } else {
            (1..n).for_each(|_| pool.more.notify_one());
        }
        batch.work();
        let mut over = batch.over.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*over {
            over = batch.over.1.wait(over).unwrap_or_else(|e| e.into_inner());
        }
        drop(over);
        batch
            .ops
            .iter()
            .map(|(op, done)| {
                let op = Op { at: op.at, slice: op.slice.clone(), had: op.had, own: op.own };
                (op, done.load(Ordering::Acquire))
            })
            .collect()
    }
}

fn map(physical: &mut Physical, base: usize, len: usize, slice: Slice) -> bool {
    map_as(physical, base, len, slice, false)
}

fn map_as(physical: &mut Physical, base: usize, len: usize, slice: Slice, quiet: bool) -> bool {
    let own = physical.holes.remove(&base) == Some(len) && lean();
    if !show_as(base, len, &slice, own, quiet) {
        return false;
    }
    shown_mut().note(base, len, &slice);
    leila_gpu::title_memory_remapped(base, len);
    leila_gpu::title_memory_view(base, len, slice.section.handle as usize, (slice.index * PAGE) as u64);
    real_noted(base, len, &slice);
    leila_gpu::stream_retire::record_mapped(
        base,
        len,
        leila_gpu::stream_retire::PoolClass::GpuPrimary,
        leila_gpu::stream_retire::next_alloc_id(),
    );
    physical.views.insert(base, (len, slice));
    true
}

fn split(base: usize, len: usize) {
    counted(Call::Split, || unsafe {
        VirtualFree(
            base as *mut c_void,
            len,
            MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
        )
    });
}

fn show(base: usize, len: usize, slice: &Slice, own: bool) -> bool {
    show_as(base, len, slice, own, false)
}

fn show_as(base: usize, len: usize, slice: &Slice, own: bool, quiet: bool) -> bool {
    let map_view = || {
        counted(Call::Map, || unsafe {
            MapViewOfFile3(
                slice.section.handle,
                GetCurrentProcess(),
                base as *const c_void,
                (slice.index * PAGE) as u64,
                len,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        })
    };
    let mut view = if own { map_view() } else { MEMORY_MAPPED_VIEW_ADDRESS { Value: std::ptr::null_mut() } };
    if view.Value as usize != base {
        split(base, len);
        view = map_view();
    }
    if view.Value as usize != base {
        if quiet {
            return false;
        }
        tracing::warn!(
            address = format_args!("{base:#x}"),
            len,
            error = %std::io::Error::last_os_error(),
            "mapping physical pages failed (not a placeholder?)"
        );
        return false;
    }
    if !slice.section.commit_shown(slice.index, base, len) {
        unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) };
        return false;
    }
    true
}

fn commit(base: usize, len: usize) -> bool {
    if on_wine() {
        return true;
    }
    if !unsafe { VirtualAlloc(base as *const c_void, len, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
        return true;
    }
    let freed = leila_gpu::trim_spare_chunks();
    if freed > 0
        && !unsafe { VirtualAlloc(base as *const c_void, len, MEM_COMMIT, PAGE_READWRITE) }
            .is_null()
    {
        let freed_mb = freed / (1024 * 1024);
        static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !LOGGED.swap(true, Ordering::Relaxed) {
            tracing::info!(freed_mb, "physical pages committed after spare scratch freed");
        }
        return true;
    }
    commit_refused(len, "physical pages", std::io::Error::last_os_error());
    false
}

fn commit_refused(len: usize, what: &str, error: std::io::Error) {
    if error.raw_os_error() == Some(ERROR_COMMITMENT_LIMIT as i32) {
        leila_loader::log_crash(&commit_limit_message(
            len,
            what,
            &error,
            system_commit().as_ref(),
        ));
    } else {
        tracing::warn!(len, %error, "committing {what} failed");
    }
}

pub(crate) fn report_allocator_refusal(len_bytes: usize) {
    leila_loader::log_crash(&allocator_refusal_message(
        len_bytes,
        system_commit().as_ref(),
    ));
}

fn system_commit() -> Option<PERFORMANCE_INFORMATION> {
    let mut info = PERFORMANCE_INFORMATION {
        cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
        ..Default::default()
    };
    (unsafe { K32GetPerformanceInfo(&mut info, info.cb) } != 0).then_some(info)
}

fn commit_limit_message(
    len: usize,
    what: &str,
    error: &std::io::Error,
    info: Option<&PERFORMANCE_INFORMATION>,
) -> String {
    refusal_message(
        format_args!(
            "Windows commit limit reached while committing {len} bytes of {what}: {error}"
        ),
        info,
    )
}

fn allocator_refusal_message(len_bytes: usize, info: Option<&PERFORMANCE_INFORMATION>) -> String {
    refusal_message(
        format_args!("the host allocator refused {len_bytes} bytes of APU heap memory"),
        info,
    )
}

fn refusal_message(
    refusal: std::fmt::Arguments<'_>,
    info: Option<&PERFORMANCE_INFORMATION>,
) -> String {
    let mut message = format!("Leila: {refusal}.\n");
    if let Some(info) = info {
        use std::fmt::Write;

        let committed = info.CommitTotal * info.PageSize / MIB;
        let limit = info.CommitLimit * info.PageSize / MIB;
        let _ = writeln!(
            message,
            "System commit: {committed} MiB of {limit} MiB in use."
        );
    }
    message.push_str(
        "Close other applications or increase the Windows paging file size, then retry.\n",
    );
    message
}

fn unmap(physical: &mut Physical, base: usize, len: usize) {
    if len == 0 {
        return;
    }
    let end = base + len;
    let first = physical
        .views
        .range(..=base)
        .next_back()
        .filter(|(at, (size, _))| *at + size > base)
        .map(|(at, _)| *at);
    let hit: Vec<usize> = first
        .into_iter()
        .chain(physical.views.range(base + 1..end).map(|(at, _)| *at))
        .collect();
    for at in hit {
        let Some((size, slice)) = physical.views.remove(&at) else {
            continue;
        };
        real_gone(at);
        shown_mut().forget(at, size, &slice);
        if at < base || at + size > end {
            leila_gpu::title_memory_splitting(at, size);
        }
        leila_gpu::title_memory_unmapping(at, size);
        if unlazy(at) {
            count(Soft::Gone, 1);
            let un_from = at.max(base);
            let un_to = (at + size).min(end);
            if un_to > un_from {
                leila_gpu::stream_retire::record_unmapped(un_from, un_to - un_from);
            }
            if at >= base && at + size <= end {
                physical.holes.insert(at, size);
            }
            if at < base {
                map_lazy(physical, at, base - at, slice.clone(), None);
            }
            if at + size > end {
                let index = slice.index + (end - at) / PAGE;
                map_lazy(physical, end, at + size - end, Slice { index, ..slice }, None);
            }
            continue;
        }
        let gone = counted(Call::Unmap, || unsafe {
            UnmapViewOfFile2(
                GetCurrentProcess(),
                MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: at as *mut c_void,
                },
                MEM_PRESERVE_PLACEHOLDER,
            )
        });
        if gone != 0 {
            views_counted(leila_gpu::memcalls::Fix::ViewsUnmapped);
            let un_from = at.max(base);
            let un_to = (at + size).min(end);
            if un_to > un_from {
                leila_gpu::stream_retire::record_unmapped(un_from, un_to - un_from);
            }
            if at >= base && at + size <= end {
                physical.holes.insert(at, size);
            }
        }
        if at < base {
            views_counted(leila_gpu::memcalls::Fix::ViewsRemainder);
            map(physical, at, base - at, slice.clone());
        }
        if at + size > end {
            views_counted(leila_gpu::memcalls::Fix::ViewsRemainder);
            let index = slice.index + (end - at) / PAGE;
            map(physical, end, at + size - end, Slice { index, ..slice });
        }
    }
}

fn lazy_views() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let on = std::env::var_os("LEILA_LAZY_VIEWS").is_some_and(|v| v == "1");
        if on {
            leila_gpu::use_lazy_views(materialize);
            tracing::info!("title pages are mapped on the host when first touched (LEILA_LAZY_VIEWS=1)");
        }
        on
    });
    *ON
}

const SOFT_POOL: u8 = 1;
const SOFT_COPIES: u8 = 2;

fn soft_views() -> u8 {
    static ON: LazyLock<u8> = LazyLock::new(|| {
        let which = match std::env::var("LEILA_SOFT_VIEWS").as_deref().map(str::trim) {
            Ok("1") => SOFT_POOL | SOFT_COPIES,
            Ok("pool") => SOFT_POOL,
            Ok("copies") => SOFT_COPIES,
            _ => 0,
        };
        if which != 0 {
            use_soft_views();
            let said = std::thread::Builder::new().name("leila-soft-views".into()).spawn(|| {
                let mut before = ([0; SOFT_FIELDS], [0; 2]);
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(10));
                    if let Some(line) = soft_line(&mut before, 10) {
                        tracing::info!("{line}");
                    }
                }
            });
            tracing::info!(
                pool = which & SOFT_POOL != 0,
                copies = which & SOFT_COPIES != 0,
                line = said.is_ok(),
                "title views are kept in the books alone until the title's CPU touches them (LEILA_SOFT_VIEWS)"
            );
        }
        which
    });
    *ON
}

fn use_soft_views() {
    leila_gpu::use_soft_views(leila_gpu::SoftViews {
        materialize: |at, len| materialize_for(at, len, Touch::Asked),
        fault: |at, code| materialize_for(at, 1, Touch::Fault(code)),
        read: soft_read,
        runs: soft_runs,
    });
}

static LAZY: LazyLock<RwLock<BTreeMap<usize, (usize, Slice)>>> = LazyLock::new(Default::default);

static LAZY_N: AtomicUsize = AtomicUsize::new(0);

static LAZY_AT: [std::sync::atomic::AtomicU32; 1 << 12] = [const { std::sync::atomic::AtomicU32::new(0) }; 1 << 12];

const LAZY_PIECE: u32 = 28;

fn lazy_at(base: usize, len: usize, there: bool) {
    for piece in base >> LAZY_PIECE..=(base + len.max(1) - 1) >> LAZY_PIECE {
        match LAZY_AT.get(piece) {
            Some(n) if there => n.fetch_add(1, Ordering::AcqRel),
            Some(n) => n.fetch_sub(1, Ordering::AcqRel),
            None => break,
        };
    }
}

fn maybe_lazy(at: usize, len: usize) -> bool {
    if LAZY_N.load(Ordering::Acquire) == 0 {
        return false;
    }
    let (first, last) = (at >> LAZY_PIECE, at.saturating_add(len.max(1) - 1) >> LAZY_PIECE);
    last - first >= 16 || last >= LAZY_AT.len() || LAZY_AT[first..=last].iter().any(|n| n.load(Ordering::Acquire) != 0)
}

#[derive(Clone, Copy)]
enum Soft {
    Noted = 0,
    Gone = 1,
    Real = 2,
    NotedPool = 3,
    NotedCopies = 4,
    FaultTitle = 5,
    FaultOther = 6,
    Asked = 7,
    TitleCall = 8,
    Reads = 9,
    ReadBytes = 10,
}

const SOFT_FIELDS: usize = 11;

static SOFT_N: [AtomicU64; SOFT_FIELDS] = [const { AtomicU64::new(0) }; SOFT_FIELDS];

fn count(what: Soft, n: u64) {
    SOFT_N[what as usize].fetch_add(n, Ordering::Relaxed);
}

fn soft_since(before: &mut [u64; SOFT_FIELDS]) -> [u64; SOFT_FIELDS] {
    let now: [u64; SOFT_FIELDS] = std::array::from_fn(|i| SOFT_N[i].load(Ordering::Relaxed));
    let since = std::array::from_fn(|i| now[i].wrapping_sub(before[i]));
    *before = now;
    since
}

static LAST_FAULT: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];

fn soft_line(before: &mut ([u64; SOFT_FIELDS], [u64; 2]), seconds: u64) -> Option<String> {
    let n = soft_since(&mut before.0);
    let guards = leila_gpu::soft_view_guards();
    let guarded = [guards[0].wrapping_sub(before.1[0]), guards[1].wrapping_sub(before.1[1])];
    before.1 = guards;
    let now = LAZY_N.load(Ordering::Relaxed);
    if n.iter().all(|&n| n == 0) && now == 0 {
        return None;
    }
    let of = |what: Soft| n[what as usize];
    let image = crate::runtime::main_image().unwrap_or(0);
    let last = |i: usize| {
        let (at, code) = (LAST_FAULT[i].load(Ordering::Relaxed), LAST_FAULT[i + 1].load(Ordering::Relaxed));
        match (at, i) {
            (0, _) => String::new(),
            (_, 0) => format!(" (the last at {at:#x}, code title+{:#x})", code.wrapping_sub(image)),
            _ => format!(" (the last at {at:#x}, code {code:#x})"),
        }
    };
    Some(format!(
        "title views kept in the books alone (LEILA_SOFT_VIEWS), last {seconds} s: {} noted with no view of the host's ({} by the title's mapping calls, {} by page-mapping copies), \
         {} let go untouched (no map, no unmap); {} made views of the host's: {} by a fault of the title's code{}, {} by a fault of other code{}, \
         {} asked for by the GPU side, {} by a call of the title's; {} reads of the GPU side served from the pages ({} MB); \
         guarded in the books: {} blocks, {} more as other views of guarded pages; {now} such views now",
        of(Soft::Noted),
        of(Soft::NotedPool),
        of(Soft::NotedCopies),
        of(Soft::Gone),
        of(Soft::Real),
        of(Soft::FaultTitle),
        last(0),
        of(Soft::FaultOther),
        last(2),
        of(Soft::Asked),
        of(Soft::TitleCall),
        of(Soft::Reads),
        of(Soft::ReadBytes) >> 20,
        guarded[0],
        guarded[1],
    ))
}

fn unlazy(at: usize) -> bool {
    if LAZY_N.load(Ordering::Acquire) == 0 {
        return false;
    }
    let gone = LAZY.write().unwrap_or_else(|e| e.into_inner()).remove(&at);
    if let Some((size, _)) = &gone {
        lazy_at(at, *size, false);
        LAZY_N.fetch_sub(1, Ordering::AcqRel);
    }
    gone.is_some()
}

fn map_lazy(physical: &mut Physical, base: usize, len: usize, slice: Slice, who: Option<Soft>) -> bool {
    if slice.section.window(slice.index, len / PAGE).is_none() {
        views_counted(leila_gpu::memcalls::Fix::ViewsLazyFellBack);
        return map(physical, base, len, slice);
    }
    let own = physical.holes.remove(&base) == Some(len);
    if !own {
        split(base, len);
        if !one_placeholder_there(base, len) {
            views_counted(leila_gpu::memcalls::Fix::ViewsLazyFellBack);
            return map(physical, base, len, slice);
        }
    }
    lazy_at(base, len, true);
    match LAZY.write().unwrap_or_else(|e| e.into_inner()).insert(base, (len, slice.clone())) {
        Some((before, _)) => lazy_at(base, before, false),
        None => {
            LAZY_N.fetch_add(1, Ordering::AcqRel);
        }
    }
    shown_mut().note(base, len, &slice);
    leila_gpu::title_memory_remapped(base, len);
    leila_gpu::title_memory_view(base, len, slice.section.handle as usize, (slice.index * PAGE) as u64);
    leila_gpu::stream_retire::record_mapped(
        base,
        len,
        leila_gpu::stream_retire::PoolClass::GpuPrimary,
        leila_gpu::stream_retire::next_alloc_id(),
    );
    physical.views.insert(base, (len, slice));
    if let Some(who) = who {
        count(Soft::Noted, 1);
        count(who, 1);
    }
    true
}

fn place(physical: &mut Physical, base: usize, len: usize, slice: Slice, lazy: Option<Soft>) -> bool {
    match lazy {
        Some(who) => map_lazy(physical, base, len, slice, Some(who)),
        None => map(physical, base, len, slice),
    }
}

fn soft_read(at: usize, to: *mut u8, len: usize) -> (bool, usize) {
    if len == 0 {
        return (false, len);
    }
    let mut len = len;
    if window_reads() {
        match real_read(at, to, len) {
            (true, n) => return (true, n),
            (false, n) => len = n.max(1),
        }
    }
    if !maybe_lazy(at, len) {
        return (false, len);
    }
    let found = {
        let lazy = LAZY.read().unwrap_or_else(|e| e.into_inner());
        match lazy.range(..=at).next_back().filter(|(base, view)| at < **base + view.0) {
            Some((&base, (size, slice))) => Ok((base, *size, slice.clone())),
            None => Err(lazy.range(at..).next().map_or(len, |(&next, _)| (next - at).min(len))),
        }
    };
    let (base, size, slice) = match found {
        Ok(view) => view,
        Err(n) => return (false, n),
    };
    let n = (base + size - at).min(len);
    let (first, within) = ((at - base) / PAGE, (at - base) % PAGE);
    let Some(window) = slice.section.window(slice.index + first, (within + n).div_ceil(PAGE)) else {
        materialize_for(at, n, Touch::Asked);
        return (false, n);
    };
    unsafe { std::ptr::copy_nonoverlapping((window + within) as *const u8, to, n) };
    count(Soft::Reads, 1);
    count(Soft::ReadBytes, n as u64);
    (true, n)
}

fn window_reads() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let on = std::env::var_os("LEILA_VIEW_READ_WINDOW").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                soft_views = soft_views() != 0,
                "the GPU side reads the title's page views through the sections' own views (LEILA_VIEW_READ_WINDOW=1; works with LEILA_SOFT_VIEWS set)"
            );
        }
        on
    });
    *ON
}

static REAL: LazyLock<RwLock<BTreeMap<usize, (usize, Slice)>>> = LazyLock::new(Default::default);

static REAL_N: AtomicUsize = AtomicUsize::new(0);

fn real_noted(base: usize, len: usize, slice: &Slice) {
    if !window_reads() || len == 0 {
        return;
    }
    let before = REAL.write().unwrap_or_else(|e| e.into_inner()).insert(base, (len, slice.clone()));
    if before.is_none() {
        REAL_N.fetch_add(1, Ordering::AcqRel);
    }
}

fn real_gone(at: usize) {
    if REAL_N.load(Ordering::Acquire) == 0 {
        return;
    }
    if REAL.write().unwrap_or_else(|e| e.into_inner()).remove(&at).is_some() {
        REAL_N.fetch_sub(1, Ordering::AcqRel);
    }
}

fn real_read(at: usize, to: *mut u8, len: usize) -> (bool, usize) {
    if REAL_N.load(Ordering::Acquire) == 0 {
        return (false, len);
    }
    let (base, size, slice) = {
        let real = REAL.read().unwrap_or_else(|e| e.into_inner());
        match real.range(..=at).next_back().filter(|(base, view)| at < **base + view.0) {
            Some((&base, (size, slice))) => (base, *size, slice.clone()),
            None => return (false, real.range(at..).next().map_or(len, |(&next, _)| (next - at).min(len))),
        }
    };
    let n = (base + size - at).min(len);
    if leila_gpu::title_memory_card_owned(at, n) {
        return (false, n);
    }
    let (first, within) = ((at - base) / PAGE, (at - base) % PAGE);
    let Some(window) = slice.section.window(slice.index + first, (within + n).div_ceil(PAGE)) else {
        return (false, n);
    };
    unsafe { std::ptr::copy_nonoverlapping((window + within) as *const u8, to, n) };
    leila_gpu::memcalls::fix(leila_gpu::memcalls::Fix::ViewsReadWindow, 1);
    leila_gpu::memcalls::fix(leila_gpu::memcalls::Fix::ViewsReadWindowBytes, n as u64);
    (true, n)
}

fn soft_runs(at: usize, len: usize) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    if len == 0 || !maybe_lazy(at, len) {
        return runs;
    }
    let end = at.saturating_add(len);
    let lazy = LAZY.read().unwrap_or_else(|e| e.into_inner());
    let first = lazy.range(..=at).next_back().filter(|(base, view)| **base + view.0 > at).map(|(&base, view)| (base, view.0));
    let rest = lazy.range(at.saturating_add(1)..end.max(at.saturating_add(1))).map(|(&base, view)| (base, view.0));
    for (base, size) in first.into_iter().chain(rest) {
        let (from, to) = (base.max(at), (base + size).min(end));
        match runs.last_mut() {
            Some((start, bytes)) if *start + *bytes == from => *bytes += to - from,
            _ => runs.push((from, to - from)),
        }
    }
    runs
}

#[derive(Clone, Copy)]
enum Touch {
    Fault(usize),
    Asked,
    TitleCall,
}

fn title_code(code: usize) -> bool {
    static SIZE: AtomicUsize = AtomicUsize::new(0);
    let Some(base) = crate::runtime::main_image() else {
        return false;
    };
    let mut size = SIZE.load(Ordering::Relaxed);
    if size == 0 {
        size = unsafe {
            let pe = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
            ((pe + 0x50) as *const u32).read_unaligned() as usize
        };
        SIZE.store(size, Ordering::Relaxed);
    }
    (base..base + size).contains(&code)
}

fn one_placeholder_there(base: usize, len: usize) -> bool {
    use leila_gpu::memcalls::sys::VirtualQuery;
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let n = unsafe { VirtualQuery(base as *const c_void, &mut info, size_of_val(&info)) };
    n != 0
        && info.State == MEM_RESERVE
        && info.AllocationBase as usize == base
        && info.BaseAddress as usize == base
        && info.RegionSize == len
}

fn materialize(at: usize, len: usize) -> bool {
    materialize_for(at, len, Touch::Asked)
}

fn materialize_for(at: usize, len: usize, touch: Touch) -> bool {
    if !maybe_lazy(at, len.max(1)) {
        return false;
    }
    let end = at.saturating_add(len.max(1));
    let overlapping = |lazy: &BTreeMap<usize, (usize, Slice)>| -> Vec<usize> {
        lazy.range(..end).rev().take_while(|&(&base, view)| base + view.0 > at).map(|(&base, _)| base).collect()
    };
    {
        let lazy = LAZY.read().unwrap_or_else(|e| e.into_inner());
        if lazy.is_empty() || overlapping(&lazy).is_empty() {
            return false;
        }
    }
    if HOLDING.get() {
        return false;
    }
    let physical = physical();
    let bases = overlapping(&LAZY.read().unwrap_or_else(|e| e.into_inner()));
    let mut all = !bases.is_empty();
    for base in bases {
        let Some((size, slice)) = physical.views.get(&base).cloned() else {
            unlazy(base);
            all = false;
            continue;
        };
        let made = show(base, size, &slice, true);
        unlazy(base);
        if made {
            real_noted(base, size, &slice);
        }
        leila_gpu::title_memory_made_real(base, size);
        count(Soft::Real, 1);
        match touch {
            Touch::Fault(code) => {
                let title = title_code(code);
                count(if title { Soft::FaultTitle } else { Soft::FaultOther }, 1);
                let last = if title { 0 } else { 2 };
                LAST_FAULT[last].store(at, Ordering::Relaxed);
                LAST_FAULT[last + 1].store(code, Ordering::Relaxed);
            }
            Touch::Asked => count(Soft::Asked, 1),
            Touch::TitleCall => count(Soft::TitleCall, 1),
        }
        all &= made;
    }
    drop(physical);
    all
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct WorkingSet {
    pub title_limit: usize,
    pub title_used: usize,
    pub tools_limit: usize,
    pub tools_used: usize,
    pub stack_used: u32,
    pub physical_pages: u32,
    pub gpu_optimal_limit: usize,
    pub gpu_optimal_used: usize,
    pub tools_gpu_optimal_limit: usize,
    pub tools_gpu_optimal_used: usize,
    pub kernel_pool_used: u32,
    pub kernel_pool_limit: u32,
}

fn title_memory() -> (usize, usize) {
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    let (gpu_optimal, standard) = leila_gpu::console::current().title_memory();
    let limit = gpu_optimal + standard - TRANSFERRED.load(Ordering::Relaxed);
    let own = title_memory_own().then(leila_gpu::procmem::title_own).flatten();
    (limit, title_used(counters.PagefileUsage, own, limit, title_memory_mode()))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TitleMemory {
    Kept,
    Process,
    Own,
}

fn title_memory_mode() -> TitleMemory {
    static MODE: OnceLock<TitleMemory> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LEILA_TITLE_MEMORY").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Ok("own") => TitleMemory::Own,
        Ok("process") => TitleMemory::Process,
        _ => TitleMemory::Kept,
    })
}

fn title_memory_own() -> bool {
    static OWN: OnceLock<bool> = OnceLock::new();
    *OWN.get_or_init(|| std::env::var("LEILA_TITLE_MEMORY").is_ok_and(|v| v.trim().eq_ignore_ascii_case("own")))
}

fn title_used(process_commit: usize, own: Option<u64>, limit: usize, mode: TitleMemory) -> usize {
    let kept = || process_commit.min(limit / 100 * 85);
    match (mode, own) {
        (TitleMemory::Own, Some(own)) => usize::try_from(own).unwrap_or(usize::MAX),
        (TitleMemory::Process, _) => process_commit,
        _ => kept(),
    }
}

pub extern "system" fn GlobalMemoryStatusEx(status: *mut MEMORYSTATUSEX) -> BOOL {
    if unsafe { windows_sys::Win32::System::SystemInformation::GlobalMemoryStatusEx(status) } == 0 {
        return 0;
    }
    let (limit, used) = title_memory();
    let status = unsafe { &mut *status };
    title_memory_status(status, limit as u64, used as u64);
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        tracing::info!(
            total_mb = status.ullTotalPhys >> 20,
            available_mb = status.ullAvailPhys >> 20,
            load = status.dwMemoryLoad,
            "the title asks the system's memory status"
        );
    });
    1
}

fn title_memory_status(status: &mut MEMORYSTATUSEX, limit: u64, used: u64) {
    let available = limit.saturating_sub(used);
    status.ullTotalPhys = limit;
    status.ullAvailPhys = available;
    status.dwMemoryLoad = (limit.min(used) * 100).checked_div(limit).unwrap_or(100) as u32;
    status.ullTotalPageFile = status.ullTotalPageFile.max(limit);
}

pub extern "system" fn XMemGetWorkingSetStatistics(_which: u32, out: *mut WorkingSet) -> BOOL {
    if out.is_null() {
        return 0;
    }
    let (title_limit, title_used) = title_memory();
    let stats = WorkingSet {
        title_limit,
        title_used,
        gpu_optimal_limit: leila_gpu::console::current().title_memory().0,
        ..Default::default()
    };
    static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let asked = ASKED.fetch_add(1, Ordering::Relaxed);
    if asked.is_multiple_of(1024) {
        tracing::info!(
            asked = asked + 1,
            which = _which,
            limit_mb = stats.title_limit >> 20,
            used_mb = stats.title_used >> 20,
            "the title asks how much memory it uses"
        );
    }
    static PEAK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let peak = PEAK
        .fetch_max(title_used, Ordering::Relaxed)
        .max(title_used);
    unsafe { out.write(stats) };
    if has_working_set_tail(super::xgameruntime::runtime_build()) {
        unsafe {
            out.add(1)
                .cast::<WorkingSetTail>()
                .write_unaligned(WorkingSetTail::with_peak(peak))
        };
    }
    1
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WorkingSetTail {
    pub direct_storage_used: u32,
    pub frame_preserve_bytes: u32,
    pub title_used_peak: usize,
    pub gpu_page_table_bytes: u32,
    pub cpu_page_table_bytes: u32,
    pub reserved: [usize; 2],
}

impl WorkingSetTail {
    fn with_peak(peak: usize) -> WorkingSetTail {
        WorkingSetTail {
            title_used_peak: peak,
            ..Default::default()
        }
    }
}

pub const WORKING_SET_TAIL_BUILD: u64 = (26100 << 32) | 9661;

fn has_working_set_tail(build: u64) -> bool {
    build >= WORKING_SET_TAIL_BUILD
}

pub extern "system" fn XMemTransferMemory(kind: u32, size: usize) -> BOOL {
    const TITLE_TO_SYSTEM: u32 = 0;
    tracing::info!(kind, size, "XMemTransferMemory");
    if size == 0 {
        return 1;
    }
    let Some(size) = size.checked_next_multiple_of(2 * MIB) else {
        return 0;
    };
    let standard = leila_gpu::console::current().title_memory().1;
    let moved = kind == TITLE_TO_SYSTEM
        && TRANSFERRED
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |t| {
                t.checked_add(size).filter(|&t| t <= standard)
            })
            .is_ok();
    moved.into()
}

extern "system" fn title_virtual_free(address: *mut c_void, size: usize, kind: u32) -> BOOL {
    const MEM_COALESCE_PLACEHOLDERS: u32 = 1;
    materialize_for(address as usize, size, Touch::TitleCall);
    if kind & (MEM_PRESERVE_PLACEHOLDER | MEM_COALESCE_PLACEHOLDERS) != 0 && in_private_heap(address as usize, size) {
        return 1;
    }
    if kind & (MEM_PRESERVE_PLACEHOLDER | MEM_COALESCE_PLACEHOLDERS) == 0 {
        leila_gpu::title_memory_freed(address as usize, size);
    }
    let ok = unsafe { VirtualFree(address, size, kind) };
    if ok != 0 && kind & (MEM_PRESERVE_PLACEHOLDER | MEM_COALESCE_PLACEHOLDERS) == 0 {
        leila_gpu::stream_retire::record_unmapped(address as usize, size);
    }
    if ok != 0
        && kind & MEM_COALESCE_PLACEHOLDERS != 0
        && let Some((page_at, page_size)) = page_aligned_range(address as usize, size)
    {
        leila_gpu::title_memory_gpu_writable(page_at, page_size);
    }
    ok
}

extern "system" fn title_virtual_query(address: *const c_void, out: *mut MEMORY_BASIC_INFORMATION, size: usize) -> usize {
    use leila_gpu::memcalls::sys::VirtualQuery;
    materialize_for(address as usize, 1, Touch::TitleCall);
    unsafe { VirtualQuery(address, out, size) }
}

extern "system" fn title_virtual_protect(address: *const c_void, size: usize, protect: u32, old: *mut u32) -> BOOL {
    use leila_gpu::memcalls::sys::{MEMORY_BASIC_INFORMATION, VirtualProtect, VirtualQuery};
    leila_gpu::title_memory_freeing(address as usize, size.max(1));
    materialize_for(address as usize, size, Touch::TitleCall);
    let cpu = protect & HOST_PROTECTION;
    let ok = if cpu != 0 {
        unsafe { VirtualProtect(address, size, cpu, old) }
    } else {
        if !old.is_null() {
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            if unsafe { VirtualQuery(address, &mut info, size_of_val(&info)) } != 0 {
                unsafe { *old = info.Protect };
            }
        }
        1
    };
    note_gpu_protection(address as usize, size, protect);
    ok
}

static HYSTERESIS: Mutex<BTreeMap<(u32, bool), usize>> = Mutex::new(BTreeMap::new());

pub extern "system" fn XMemGetAllocationHysteresis(kind: u32, large: BOOL) -> usize {
    let hysteresis = HYSTERESIS.lock().unwrap_or_else(|e| e.into_inner());
    hysteresis.get(&(kind, large != 0)).copied().unwrap_or(0)
}

pub extern "system" fn XMemSetAllocationHysteresis(kind: u32, large: BOOL, size: usize) -> BOOL {
    let mut hysteresis = HYSTERESIS.lock().unwrap_or_else(|e| e.into_inner());
    hysteresis.insert((kind, large != 0), size);
    1
}

pub extern "system" fn XMemPreallocateFreeSpace(_kind: u32, _large: BOOL) -> BOOL {
    1
}

pub extern "system" fn XMemCreateWin32Heap(flags: u64, _base: *mut c_void) -> HANDLE {
    use leila_gpu::memcalls::sys::{
        HEAP_CREATE_ENABLE_EXECUTE, HEAP_GENERATE_EXCEPTIONS, HEAP_NO_SERIALIZE, HeapCreate,
    };
    let known = HEAP_NO_SERIALIZE | HEAP_GENERATE_EXCEPTIONS | HEAP_CREATE_ENABLE_EXECUTE;
    unsafe { HeapCreate(flags as u32 & known, 0, 0) }
}

pub extern "system" fn XMemGetTitleHeap() -> *mut c_void {
    unsafe { leila_gpu::memcalls::sys::GetProcessHeap() }
}

static HEAP_NAMES: Mutex<BTreeMap<usize, String>> = Mutex::new(BTreeMap::new());

pub extern "system" fn XMemSetWin32HeapName(heap: HANDLE, name: *const u8, size: usize) -> BOOL {
    if heap.is_null() || name.is_null() {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(name, size) };
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let name = String::from_utf8_lossy(&bytes[..end]).into_owned();
    HEAP_NAMES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(heap as usize, name);
    1
}

pub extern "system" fn XMemGetWin32HeapName(
    heap: HANDLE,
    buffer: *mut u8,
    size: usize,
    length: *mut usize,
) -> BOOL {
    let names = HEAP_NAMES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(name) = names.get(&(heap as usize)) else {
        return 0;
    };
    let needed = name.len() + 1;
    if !length.is_null() {
        unsafe { length.write(needed) };
    }
    if buffer.is_null() || size < needed {
        return 0;
    }
    unsafe {
        buffer.copy_from_nonoverlapping(name.as_ptr(), name.len());
        buffer.add(name.len()).write(0);
    }
    1
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MemOption {
    pub option: u32,
    pub value: u64,
}

pub extern "system" fn XMemSetOption(option: MemOption) {
    tracing::info!(
        option = option.option,
        value = option.value,
        "XMemSetOption: logged only"
    );
}

pub extern "system" fn XMemGetWriteWatch(
    flags: u32,
    base: *mut c_void,
    size: usize,
    addresses: *mut *mut c_void,
    count: *mut usize,
    granularity: *mut u32,
) -> u32 {
    unsafe {
        leila_gpu::memcalls::sys::GetWriteWatch(
            flags,
            base,
            size,
            addresses,
            count,
            granularity,
        )
    }
}

pub extern "system" fn XMemResetWriteWatch(base: *mut c_void, size: usize) -> u32 {
    unsafe { leila_gpu::memcalls::sys::ResetWriteWatch(base, size) }
}

pub(crate) fn module() -> HleModule {
    let soft = std::env::var_os("LEILA_SOFT_VIEWS").is_some_and(|v| v != "0");
    let asks = [crate::HleExport { name: "VirtualQuery", address: title_virtual_query as *const () as usize }];
    HleModule {
        name: "xmem",
        dlls: &[
            "xmem.dll",
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-memory-*",
            "api-ms-win-core-sysinfo-*",
        ],
        exports: [
            crate::HleExport { name: "VirtualFree", address: title_virtual_free as *const () as usize },
            crate::HleExport { name: "VirtualProtect", address: title_virtual_protect as *const () as usize },
        ]
        .into_iter()
        .chain(soft.then_some(asks).into_iter().flatten())
        .chain([
            hle_export!(XMemAlloc),
            hle_export!(XMemFree),
            hle_export!(XMemAllocDefault),
            hle_export!(XMemFreeDefault),
            hle_export!(XMemIsToolsMemAvailable),
            hle_export!(XMemAllocatePhysicalPages),
            hle_export!(XMemFreePhysicalPages),
            hle_export!(XMemMapPhysicalPages),
            hle_export!(XMemMapPhysicalPagesScatter),
            hle_export!(XMemVirtualAlloc),
            hle_export!(XMemVirtualQuery),
            hle_export!(XMemGetWorkingSetStatistics),
            hle_export!(XMemTransferMemory),
            hle_export!(XMemGetAllocationHysteresis),
            hle_export!(XMemSetAllocationHysteresis),
            hle_export!(XMemPreallocateFreeSpace),
            hle_export!(XMemCreateWin32Heap),
            hle_export!(XMemGetTitleHeap),
            hle_export!(XMemSetWin32HeapName),
            hle_export!(XMemGetWin32HeapName),
            hle_export!(XMemSetOption),
            hle_export!(XMemGetWriteWatch),
            hle_export!(XMemResetWriteWatch),
            hle_export!(GlobalMemoryStatusEx),
        ])
        .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(address: *const c_void) -> BasicInformation {
        let mut info: BasicInformation = unsafe { std::mem::zeroed() };
        let process = unsafe { GetCurrentProcess() };
        assert_eq!(XMemVirtualQuery(process, address, &mut info), 1);
        info
    }

    #[test]
    fn our_own_search_takes_the_first_aligned_room_in_the_window() {
        const M2: usize = 2 << 20;
        let regions = [
            (0x1_0000_0000, 0x1000_0000, false),
            (0x1_1000_0000, 0x10_0000, true),
            (0x1_1010_0000, 0x1000_0000, false),
            (0x1_2010_0000, 0x4000_0000, true),
        ];
        let fit = |from, highest, size, align| first_fit(regions, from, highest, size, align);
        assert_eq!(fit(0x1_0000_0000, usize::MAX, 0x2000_0000, PAGE), Some(0x1_2010_0000));
        assert_eq!(fit(0x1_0000_0000, usize::MAX, 0x2000_0000, 0), Some(0x1_2010_0000));
        assert_eq!(fit(0x1_0000_0000, usize::MAX, 0x2000_0000, M2), Some(0x1_2020_0000));
        assert_eq!(fit(0x1_0000_0000, usize::MAX, 0x8_0000, PAGE), Some(0x1_1000_0000));
        assert_eq!(fit(0x1_0000_0000, usize::MAX, 0x8000_0000, PAGE), None);
        assert_eq!(fit(0x1_0000_0000, 0x1_2010_0000 + 0x2000_0000 - 1, 0x2000_0000, PAGE), Some(0x1_2010_0000));
        assert_eq!(fit(0x1_0000_0000, 0x1_2010_0000 + 0x1000_0000 - 1, 0x2000_0000, PAGE), None);
        assert_eq!(fit(0x1_2010_0000 + PAGE, usize::MAX, 0x2000_0000, PAGE), Some(0x1_2011_0000));
    }

    #[test]
    fn our_own_search_places_reservations_in_the_window() {
        const M2: usize = 2 << 20;
        let (lowest, highest) = address_range(0);
        let release = |p: *mut c_void| {
            assert!(unsafe { VirtualFree(p, 0, MEM_RELEASE) } != 0);
        };
        let reserve = |size| reserve_first_fit(lowest, highest, size, M2, MEM_RESERVE, PAGE_NOACCESS);
        let a = reserve(8 * M2).expect("room in the title's window");
        let at = a as usize;
        assert!(at >= lowest && at + 8 * M2 - 1 <= highest && at.is_multiple_of(M2), "{at:#x}");
        assert_eq!(regions(at, at).next(), Some((at, 8 * M2, false)));
        assert!(reserve_first_fit(at, at + 8 * M2 - 1, M2, M2, MEM_RESERVE, PAGE_NOACCESS).is_none());
        let b = reserve(8 * M2).expect("more room in the title's window");
        assert!(b as usize >= at + 8 * M2 || (b as usize) + 8 * M2 <= at, "{b:p} overlaps {a:p}");
        release(b);
        release(a);
    }

    #[test]
    fn pages_from_one_constant_page_join_into_one_range() {
        let p = PAGE as u64;
        let (to, pool) = (0x10_0000_0000u64, 0x20_0000_0000u64);
        let joined = aliases_of(&[
            (to, pool, p),
            (to + p, pool, p),
            (to + 2 * p, pool, p),
            (to + 3 * p, pool + p, p),
            (to + 4 * p, 0, p),
            (to + 5 * p, 0, p),
            (to + 6 * p, pool, 2 * p),
            (to + 8 * p, pool, p),
        ]);
        let got: Vec<(usize, usize, usize, bool)> = joined.iter().map(|a| (a.to, a.from, a.len, a.constant)).collect();
        let (to, pool) = (to as usize, pool as usize);
        assert_eq!(
            got,
            [
                (to, pool, 3 * PAGE, true),
                (to + 3 * PAGE, pool + PAGE, PAGE, false),
                (to + 4 * PAGE, 0, PAGE, false),
                (to + 5 * PAGE, 0, PAGE, false),
                (to + 6 * PAGE, pool, 2 * PAGE, false),
                (to + 8 * PAGE, pool, PAGE, false),
            ]
        );
    }

    #[test]
    fn title_memory_stays_within_the_by_address_directory() {
        for field in 0..8u64 {
            let (lowest, highest) = address_range(field << 12);
            assert_eq!(lowest, 1 << 32);
            assert!(highest < 1 << TITLE_TOP_BITS, "field {field}: highest {highest:#x}");
        }
        assert_eq!(address_range(ADDRESS_32BIT), (0, u32::MAX as usize));
    }

    #[test]
    fn alloc_honours_alignment_and_frees() {
        for (field, align) in [(0, 16), (4, 16), (0xc, 4096), (0x10, 64 * 1024)] {
            let attributes = field << ALIGNMENT_SHIFT | 1 << 29;
            let p = XMemAlloc(100, attributes);
            assert!(!p.is_null());
            assert_eq!(p as usize % align, 0, "field {field:#x}");
            unsafe { p.cast::<u8>().write_bytes(0xab, 100) };
            XMemFree(p, attributes);
        }
        let p = XMemAlloc(4096, ALLOC_32BIT);
        assert!(!p.is_null() && (p as usize) < 1 << 32);
        XMemFree(p, ALLOC_32BIT);
    }

    #[test]
    fn graphics_memory_types_are_title_graphics_memory() {
        let reserved = |p: *mut c_void| virtual_blocks().contains(&(p as usize));
        let watched = |p: *mut c_void, size: usize| {
            let (mut found, mut count, mut granularity) = ([0usize; 4], 4, 0);
            let ok = unsafe {
                leila_gpu::memcalls::sys::GetWriteWatch(
                    0,
                    p,
                    size,
                    found.as_mut_ptr().cast(),
                    &mut count,
                    &mut granularity,
                )
            };
            ok == 0 && count > 0
        };
        for (memory_type, alignment, page_size) in [(0x1, 0x4, 0), (0xA, 0x13, 0), (0x9, 0x10, 2)] {
            let attributes = memory_type << MEMORY_TYPE_SHIFT
                | alignment << ALIGNMENT_SHIFT
                | page_size << PAGE_SIZE_SHIFT;
            let p = XMemAllocDefault(3000, attributes);
            assert!(!p.is_null(), "type {memory_type:#x}");
            assert_eq!(p as usize % (1 << alignment), 0, "type {memory_type:#x}");
            if page_size == 2 {
                assert_eq!(p as usize % (2 * MIB), 0, "2 MiB pages");
            }
            let (lowest, highest) = address_range(GRAPHICS);
            assert!((lowest..highest).contains(&(p as usize)), "{p:p}");
            let info = query(p);
            assert_eq!((info.host.State, info.host.AllocationBase), (MEM_COMMIT, p));
            assert_eq!(info.flags, GRAPHICS);
            unsafe { p.cast::<u8>().write_bytes(0xab, 3000) };
            assert!(watched(p, 3000), "write-watched");
            assert!(reserved(p));
            XMemFreeDefault(p, 0);
            assert!(!reserved(p));
        }
        let heap = XMemAllocDefault(3000, 0x4 << ALIGNMENT_SHIFT);
        assert!(!heap.is_null() && !reserved(heap));
        assert_ne!(query(heap).host.AllocationBase, heap, "inside a heap block");
        XMemFreeDefault(heap, 0x4 << ALIGNMENT_SHIFT);
        assert!(XMemAllocDefault(16, 1 << MEMORY_TYPE_SHIFT | 0x16 << ALIGNMENT_SHIFT).is_null());
    }

    #[test]
    fn large_default_allocations_honour_write_watch_switch() {
        use leila_gpu::memcalls::sys::{GetWriteWatch, MEM_FREE};

        let size = MIB + 17;
        let watched = std::env::var_os("LEILA_WATCH_LARGE_XMEM").is_none_or(|v| v != "0");
        let (lowest, highest) = address_range(0);
        assert!(lowest >= 1 << 32);
        for (field, align) in [(0, 16), (16, 64 << 10), (21, 2 * MIB)] {
            let attributes = field << ALIGNMENT_SHIFT;
            let p = XMemAllocDefault(size, attributes);
            assert!(!p.is_null(), "field {field:#x}");
            assert_eq!(p as usize % align, 0, "field {field:#x}");
            let header = unsafe { p.cast::<u8>().sub(HEADER).cast::<AllocHeader>().read() };
            assert!(header.layout.align() >= HEADER);
            assert_eq!(header.layout.size() - header.layout.align(), size);
            assert_eq!(header.reservation.is_null(), !watched);

            unsafe {
                p.cast::<u8>().write(0xab);
                p.cast::<u8>().add(size - 1).write(0xcd);
            }
            if !watched {
                XMemFreeDefault(p, attributes);
                continue;
            }

            let base = query(p).host.AllocationBase;
            assert_eq!(header.reservation, base);
            let reserved = header.layout.size().next_multiple_of(PAGE);
            assert!(base as usize >= lowest && base as usize >= 1 << 32, "field {field:#x} base {base:p}");
            assert!(base as usize + reserved - 1 <= highest, "field {field:#x} base {base:p}");
            assert!(p as usize >= lowest && p as usize + size - 1 <= highest, "field {field:#x} p {p:p}");
            assert!(p as usize - HEADER >= base as usize, "field {field:#x}");
            let last = p as usize + size - 1;
            let from = (p as usize) & !(PAGE - 1);
            let to = (last + 1).next_multiple_of(PAGE);
            let (mut found, mut count, mut granularity) = ([0usize; 4], 4, 0);
            let result = unsafe {
                GetWriteWatch(
                    0, from as *const _, to - from, found.as_mut_ptr().cast(), &mut count,
                    &mut granularity,
                )
            };
            assert_eq!(result, 0, "field {field:#x}");
            let granularity = granularity as usize;
            assert!(granularity.is_power_of_two());
            for at in [p as usize, last] {
                assert!(found[..count].contains(&(at / granularity * granularity)), "field {field:#x}");
            }

            XMemFreeDefault(p, attributes);
            assert_eq!(query(base).host.State, MEM_FREE, "field {field:#x}");
        }
    }

    #[test]
    fn virtual_alloc_meets_console_constraints() {
        const GPU_READ_WRITE: u32 = 0x2000;
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            4 * MIB,
            PAGES_2M | MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | 7 << 12,
            PAGE_READWRITE | GPU_READ_WRITE,
        );
        assert!(!p.is_null());
        assert_eq!(p as usize % (2 * MIB), 0);
        assert!((p as usize) < 1 << 40);
        let info = query(p);
        assert_eq!(info.host.State, MEM_COMMIT);
        assert_eq!(info.host.Protect, PAGE_READWRITE);
        assert_eq!(info.flags & GRAPHICS, GRAPHICS);
        let (mut found, mut count, mut granularity) = ([0usize; 4], 4, 0);
        let watched = unsafe {
            leila_gpu::memcalls::sys::GetWriteWatch(
                0,
                p,
                4 * MIB,
                found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        };
        assert_eq!(watched, 0);
        assert_ne!(unsafe { VirtualFree(p, 0, MEM_RELEASE) }, 0);
        assert_eq!(query(p).flags, 0);
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            16 << 30,
            MEM_RESERVE,
            GRAPHICS,
            PAGE_NOACCESS,
        );
        assert!(!p.is_null() && (p as usize) >= 1 << 32, "{p:p}");
        assert!((p as usize) + (16 << 30) <= 1 << 40, "{p:p}");
        assert_ne!(unsafe { VirtualFree(p, 0, MEM_RELEASE) }, 0);
        for _ in 0..8 {
            let p = XMemVirtualAlloc(
                std::ptr::null_mut(),
                64 << 10,
                MEM_RESERVE | MEM_COMMIT,
                GRAPHICS | ALIGN_2M,
                PAGE_READWRITE,
            );
            assert!(!p.is_null());
            assert_eq!(p as usize % (2 * MIB), 0, "{p:p}");
            assert_ne!(unsafe { VirtualFree(p, 0, MEM_RELEASE) }, 0);
        }
    }

    #[test]
    fn explicit_placeholder_reserves_splits_and_replaces() {
        use leila_gpu::memcalls::sys::MEM_FREE;

        let asked = PAGE_READWRITE | PAGE_GRAPHICS_READWRITE;
        let base = XMemVirtualAlloc(std::ptr::null_mut(), 2 * PAGE, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, GRAPHICS, asked);
        assert!(!base.is_null(), "placeholder reserve failed: {}", io::Error::last_os_error());
        let reserved = query(base).host;
        assert_eq!(reserved.State, MEM_RESERVE);
        assert_eq!(reserved.AllocationProtect, PAGE_NOACCESS);

        assert_ne!(title_virtual_free(base, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER), 0);
        let tail = base.wrapping_byte_add(PAGE);
        assert_eq!(query(tail).host.State, MEM_RESERVE);
        let mapped = XMemVirtualAlloc(base, PAGE, MEM_RESERVE | MEM_COMMIT | MEM_REPLACE_PLACEHOLDER, GRAPHICS, asked);
        assert_eq!(mapped, base);
        let committed = query(mapped).host;
        assert_eq!(committed.State, MEM_COMMIT);
        assert_eq!(committed.Protect, PAGE_READWRITE);
        unsafe {
            mapped.cast::<u32>().write(7);
            assert_eq!(mapped.cast::<u32>().read(), 7);
        }

        assert_ne!(title_virtual_free(mapped, 0, MEM_RELEASE), 0);
        assert_ne!(title_virtual_free(tail, 0, MEM_RELEASE), 0);
        assert_eq!(query(base).host.State, MEM_FREE);
        assert_eq!(query(tail).host.State, MEM_FREE);
    }

    #[test]
    fn memory_status_agrees_with_the_working_set() {
        let status = |length: u32| {
            let mut s: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
            s.dwLength = length;
            (GlobalMemoryStatusEx(&mut s), s)
        };
        let size = size_of::<MEMORYSTATUSEX>() as u32;
        assert_eq!(status(size - 8).0, 0, "dwLength is checked");
        let agreed = (0..100).any(|_| {
            let (mut before, mut after) = (WorkingSet::default(), WorkingSet::default());
            XMemGetWorkingSetStatistics(0, &mut before);
            let (ok, s) = status(size);
            XMemGetWorkingSetStatistics(0, &mut after);
            assert_eq!(ok, 1);
            assert!(s.ullAvailPhys <= s.ullTotalPhys && s.dwMemoryLoad <= 100);
            assert!(s.ullTotalPageFile >= s.ullTotalPhys);
            assert!(s.ullAvailPageFile <= s.ullTotalPageFile);
            before.title_limit == after.title_limit && s.ullTotalPhys == before.title_limit as u64
        });
        assert!(agreed);

        let mut s: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        s.ullTotalPageFile = 64 << 30;
        s.ullAvailPageFile = 1 << 30;
        title_memory_status(&mut s, 10 << 30, 4 << 30);
        let physical = (s.ullTotalPhys, s.ullAvailPhys, s.dwMemoryLoad);
        assert_eq!(physical, (10 << 30, 6 << 30, 40));
        let page_file = (s.ullTotalPageFile, s.ullAvailPageFile);
        assert_eq!(page_file, (64 << 30, 1 << 30));
        s.ullTotalPageFile = 8 << 30;
        s.ullAvailPageFile = 7 << 30;
        title_memory_status(&mut s, 10 << 30, 4 << 30);
        let page_file = (s.ullTotalPageFile, s.ullAvailPageFile);
        assert_eq!(page_file, (10 << 30, 7 << 30));
        title_memory_status(&mut s, 10 << 30, 27 << 30);
        assert_eq!((s.ullAvailPhys, s.dwMemoryLoad), (0, 100));
    }

    #[test]
    fn the_title_is_told_its_own_memory_when_asked() {
        let (limit, process, own) = (7776u64 << 20, 29750usize << 20, 1300u64 << 20);
        let limit_bytes = limit as usize;
        assert_eq!(title_used(process, None, limit_bytes, TitleMemory::Process), process, "the process's commit, as before");
        assert_eq!(title_used(process, Some(own), limit_bytes, TitleMemory::Own), own as usize);
        assert_eq!(title_used(process, None, limit_bytes, TitleMemory::Kept), process.min(limit_bytes / 100 * 85));
        assert_eq!(title_used(process, None, limit_bytes, TitleMemory::Own), process.min(limit_bytes / 100 * 85));
        assert_eq!(title_used(1 << 20, None, limit_bytes, TitleMemory::Kept), 1 << 20, "under the limit: as it is");
        assert!(title_used(usize::MAX, Some(own), limit_bytes, TitleMemory::Kept) < limit_bytes);
        let mut s: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        title_memory_status(&mut s, limit, process as u64);
        assert_eq!((s.ullAvailPhys, s.dwMemoryLoad), (0, 100), "the process's commit: no room at all");
        title_memory_status(&mut s, limit, title_used(process, Some(own), limit as usize, TitleMemory::Own) as u64);
        assert_eq!((s.ullAvailPhys >> 20, s.dwMemoryLoad), (6476, 16), "its own: the room it has");
    }

    #[test]
    fn transfers_shrink_the_title_budget() {
        let mut before = WorkingSet::default();
        assert_eq!(XMemGetWorkingSetStatistics(0x2000_0001, &mut before), 1);
        assert!(before.title_used > 0);
        assert_eq!(XMemTransferMemory(0, 128 * MIB - 1), 1);
        assert_eq!(XMemTransferMemory(2, MIB), 0, "no tools memory");
        let standard = leila_gpu::console::current().title_memory().1;
        assert_eq!(XMemTransferMemory(0, standard), 0, "over budget");
        let mut after = WorkingSet::default();
        XMemGetWorkingSetStatistics(0x2000_0001, &mut after);
        assert_eq!(before.title_limit - after.title_limit, 128 * MIB);
    }

    #[test]
    fn statistics_have_the_console_layout() {
        assert_eq!(size_of::<WorkingSet>(), 0x50);
        assert_eq!(size_of::<BasicInformation>(), 0x40);
        assert_eq!(std::mem::offset_of!(WorkingSet, gpu_optimal_limit), 0x28);
    }

    #[test]
    fn commit_limit_report_includes_request_and_system_commit() {
        let error = std::io::Error::from_raw_os_error(ERROR_COMMITMENT_LIMIT as i32);
        let info = PERFORMANCE_INFORMATION {
            CommitTotal: 512,
            CommitLimit: 768,
            PageSize: 4096,
            ..Default::default()
        };
        let report = commit_limit_message(4 * MIB, "physical pages", &error, Some(&info));
        assert!(report.contains("4194304 bytes of physical pages"));
        assert!(report.contains("2 MiB of 3 MiB in use"));
        let fallback = commit_limit_message(4 * MIB, "virtual memory", &error, None);
        assert!(fallback.contains("4194304 bytes of virtual memory"));
        for report in [&report, &fallback] {
            assert!(report.contains("os error 1455"));
            assert!(report.contains("Windows paging file size"));
        }
        assert!(!fallback.contains("System commit:"));
    }

    #[test]
    fn the_32_bit_heap_gets_its_slices_in_address_order() {
        let base = XMemVirtualAlloc(std::ptr::null_mut(), 4 * PAGE, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, GRAPHICS | ADDRESS_32BIT, PAGE_NOACCESS);
        assert!(!base.is_null() && (base as usize) < 1 << 32);
        assert!(LOW_RESERVATIONS.lock().unwrap().iter().any(|r| r.0 == base as usize), "the reservation is known");
        let pages = allocate(4);
        let index = |number: usize| page_table().pages.get(&number).map(|s| s.index);
        let at = |page: usize| base.wrapping_byte_add(page * PAGE);
        arrange(at(2) as usize, &pages[..2]);
        assert_eq!(XMemMapPhysicalPages(at(2), 2, pages.as_ptr()), at(2));
        arrange(base as usize, &pages[2..]);
        assert_eq!(XMemMapPhysicalPages(base, 2, pages[2..].as_ptr()), base);
        assert_eq!([index(pages[0]), index(pages[1]), index(pages[2]), index(pages[3])], [Some(2), Some(3), Some(0), Some(1)]);
        arrange(base as usize, &pages[..2]);
        assert_eq!(index(pages[0]), Some(2));
        unsafe { at(3).cast::<u32>().write(7) };
        assert_eq!(XMemMapPhysicalPages(base, 4, std::ptr::null()), base);
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    #[test]
    fn page_numbers_freed_are_given_again_past_the_title_s_21_bits() {
        let mut table = Pages {
            next_page: PAGE_LIMIT - 2 * FRAMES,
            pages: HashMap::new(),
        };
        assert_eq!(table.take(2), Some(PAGE_LIMIT - 2 * FRAMES));
        assert_eq!(table.next_page, PAGE_LIMIT);
        assert_eq!(table.take(3), Some(FIRST_PAGE));
        assert_eq!(table.take(usize::MAX), None);
        let mut table = Pages {
            next_page: PAGE_LIMIT - 2 * FRAMES,
            pages: HashMap::new(),
        };
        assert_eq!(table.take(3), Some(FIRST_PAGE));
        assert_eq!(table.next_page, PAGE_LIMIT);
        assert_eq!(table.take(1), Some(FIRST_PAGE), "from the free runs, not past them");
        let f = |k: usize| FIRST_PAGE + k * FRAMES;
        assert_eq!(free_run([f(0), f(1), f(3)], FRAMES), Some(f(2)));
        assert_eq!(free_run([f(0), f(1), f(3)], 2 * FRAMES), Some(f(4)));
        assert_eq!(free_run([], PAGE_LIMIT - FIRST_PAGE), Some(FIRST_PAGE));
        assert_eq!(free_run([f(0)], PAGE_LIMIT - FIRST_PAGE), None);
        assert_eq!(free_run([], PAGE_LIMIT - FIRST_PAGE + FRAMES), None);
        let p = free_run([PAGE_LIMIT - FRAMES], FRAMES).unwrap();
        assert_eq!((p >> 4 & 0x1f_ffff) << 4, p);
    }

    fn files_in(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn file_backed_pages_alias_data_and_the_last_view_owns_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let section = Arc::new(Section::new(2 * PAGE, 2, Some(dir.path())).unwrap());
        assert!(!section.native_gpu_importable());
        assert_eq!(files_in(dir.path()), 1);

        let slice = Slice {
            section: section.clone(),
            index: 0,
        };
        let mut first = View::map(&slice, 2).unwrap();
        let mut alias = View::map(&slice, 2).unwrap();
        first.bytes()[PAGE + 19] = 0x5a;
        assert_eq!(alias.bytes()[PAGE + 19], 0x5a);

        drop(slice);
        drop(section);
        drop(first);
        assert_eq!(files_in(dir.path()), 1, "the alias still owns the section");
        alias.bytes()[31] = 7;
        drop(alias);
        assert_eq!(files_in(dir.path()), 0, "the final view releases the backing file");
    }

    #[test]
    fn file_backed_retained_window_accepts_directstorage_writes() {
        let dir = tempfile::tempdir().unwrap();
        let section = Arc::new(Section::new(2 * PAGE, 2, Some(dir.path())).unwrap());
        let slice = Slice {
            section: section.clone(),
            index: 0,
        };
        let base = section.window(0, 2).expect("retained section window");
        let mut retained = PageWindow {
            view: Window::Kept(base, section.clone()),
            within: PAGE - 4,
            len: 8,
        };
        let mut alias = View::map(&slice, 2).unwrap();
        drop(slice);
        drop(section);

        retained.bytes().copy_from_slice(b"storage!");
        assert_eq!(&alias.bytes()[PAGE - 4..PAGE + 4], b"storage!");
        drop(alias);
        assert_eq!(files_in(dir.path()), 1, "the retained DirectStorage window owns the section");
        drop(retained);
        assert_eq!(files_in(dir.path()), 0);
    }

    #[test]
    fn file_backing_lives_until_the_final_page_token() {
        let dir = tempfile::tempdir().unwrap();
        let section = Arc::new(Section::new(PAGE, 1, Some(dir.path())).unwrap());
        let token = Slice {
            section: section.clone(),
            index: 0,
        };
        drop(section);
        assert_eq!(files_in(dir.path()), 1);
        drop(token);
        assert_eq!(files_in(dir.path()), 0);
    }

    #[test]
    fn invalid_backing_directory_fails_without_a_pagefile_retry() {
        let dir = tempfile::tempdir().unwrap();
        let not_a_directory = dir.path().join("regular-file");
        std::fs::write(&not_a_directory, []).unwrap();
        assert!(Section::new(PAGE, 1, Some(&not_a_directory)).is_err());
        assert!(not_a_directory.is_file());
    }

    #[test]
    fn allocator_refusal_report_names_apu_heap_and_system_commit() {
        let info = PERFORMANCE_INFORMATION {
            CommitTotal: 512,
            CommitLimit: 768,
            PageSize: 4096,
            ..Default::default()
        };
        let report = allocator_refusal_message(4 * MIB, Some(&info));
        assert!(report.contains("host allocator refused 4194304 bytes of APU heap memory"));
        assert!(report.contains("System commit: 2 MiB of 3 MiB in use"));
        assert!(report.contains("Windows paging file size"));
        let fallback = allocator_refusal_message(4 * MIB, None);
        assert!(fallback.contains("4194304 bytes of APU heap memory"));
        assert!(!fallback.contains("System commit:"));
    }

    #[test]
    fn physical_pages_map_alias_and_unmap() {
        let mut pages = [0usize; 3];
        let mut n = 3;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        assert_eq!(n, 3);
        for p in pages {
            assert_eq!((p >> 4 & 0x1f_ffff) << 4, p);
        }
        let reserve = || {
            XMemVirtualAlloc(
                std::ptr::null_mut(),
                3 * PAGE,
                MEM_RESERVE | PAGES_64K,
                0,
                PAGE_READWRITE,
            )
        };
        let (a, b) = (reserve(), reserve());
        assert!(!a.is_null() && !b.is_null());
        let at = |p: *mut c_void, page: usize| p.wrapping_byte_add(page * PAGE);
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);

        assert_eq!(
            XMemMapPhysicalPages(at(b, 1), 1, pages[2..].as_ptr()),
            at(b, 1)
        );
        unsafe {
            at(a, 2).cast::<u8>().write(7);
            assert_eq!(at(b, 1).cast::<u8>().read(), 7);
            a.cast::<u8>().write(1);
        }
        assert!(write_physical(&pages[2..], 1, &[9]));
        assert_eq!(unsafe { at(b, 1).cast::<u8>().add(1).read() }, 9);

        assert_eq!(
            XMemMapPhysicalPages(at(a, 1), 1, std::ptr::null()),
            at(a, 1)
        );
        assert_eq!(query(at(a, 1)).host.State, MEM_RESERVE);
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(query(at(a, 2)).host.State, MEM_COMMIT);
        assert_eq!(unsafe { at(a, 2).cast::<u8>().read() }, 7);

        let addresses = [at(a, 1)];
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 1, pages.as_ptr()),
            1
        );
        assert_eq!(unsafe { at(a, 1).cast::<u8>().read() }, 1);
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 1, [0usize].as_ptr()),
            1
        );
        assert_eq!(query(at(a, 1)).host.State, MEM_RESERVE);
        assert!(map_alias(b as u64, at(a, 2) as u64, PAGE as u64));
        assert_eq!(unsafe { b.cast::<u8>().read() }, 7);
        assert!(map_alias(b as u64, 0, PAGE as u64));
        assert_eq!(query(b).host.State, MEM_RESERVE);
        assert!(!map_alias(b as u64, at(a, 1) as u64, PAGE as u64));
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
        assert_eq!(XMemIsToolsMemAvailable(), 0);
    }

    #[test]
    fn a_remap_that_cannot_be_served_changes_nothing() {
        let mut pages = [0usize; 3];
        let mut n = 3;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 3 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        let b = XMemVirtualAlloc(std::ptr::null_mut(), 3 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(!a.is_null() && !b.is_null());
        let at = |p: *mut c_void, page: usize| p.wrapping_byte_add(page * PAGE);
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        unsafe {
            a.cast::<u8>().write(11);
            at(a, 1).cast::<u8>().write(22);
        }
        let unknown = 0x7ff_fff0usize;
        let bad = [pages[2], unknown];
        assert!(XMemMapPhysicalPages(a, 2, bad.as_ptr()).is_null());
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(query(at(a, 1)).host.State, MEM_COMMIT);
        assert_eq!(unsafe { (a.cast::<u8>().read(), at(a, 1).cast::<u8>().read()) }, (11, 22));
        assert_eq!(XMemMapPhysicalPages(b, 1, pages[2..].as_ptr()), b);
        unsafe { b.cast::<u8>().write(33) };
        assert!(!map_alias(b as u64, at(a, 1) as u64, 2 * PAGE as u64));
        assert_eq!(query(b).host.State, MEM_COMMIT);
        assert_eq!(unsafe { b.cast::<u8>().read() }, 33);
        assert!(map_alias(at(a, 1) as u64, a as u64, 2 * PAGE as u64));
        let shown = unsafe { (a.cast::<u8>().read(), at(a, 1).cast::<u8>().read(), at(a, 2).cast::<u8>().read()) };
        assert_eq!(shown, (11, 11, 22));
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    #[test]
    fn a_source_counts_as_the_entries_before_it_leave_it() {
        let mapped = |page: usize| page == 0x10000;
        assert_eq!(missing_source(&[(0x30000, Some(0x10000))], mapped), None);
        assert_eq!(missing_source(&[(0x30000, Some(0x20000))], mapped), Some(0x20000));
        assert_eq!(missing_source(&[(0x20000, Some(0x10000)), (0x30000, Some(0x20000))], mapped), None);
        assert_eq!(missing_source(&[(0x10000, None), (0x30000, Some(0x10000))], mapped), Some(0x10000));
    }

    #[test]
    fn batched_copies_that_cannot_be_served_change_nothing() {
        if side_by_side() <= 1 {
            return;
        }
        let mut pages = [0usize; 2];
        let mut n = 2;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 3 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        let b = XMemVirtualAlloc(std::ptr::null_mut(), 3 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(!a.is_null() && !b.is_null());
        let at = |p: *mut c_void, page: usize| p.wrapping_byte_add(page * PAGE) as u64;
        assert_eq!(XMemMapPhysicalPages(a, 1, pages.as_ptr()), a);
        assert_eq!(XMemMapPhysicalPages(b, 1, pages[1..].as_ptr()), b);
        unsafe {
            a.cast::<u8>().write(44);
            b.cast::<u8>().write(55);
        }
        assert!(!map_aliases(&[(at(b, 1), at(a, 0), PAGE as u64), (at(b, 0), at(a, 1), PAGE as u64)]));
        assert_eq!(query(b).host.State, MEM_COMMIT);
        assert_eq!(query(at(b, 1) as *mut c_void).host.State, MEM_RESERVE);
        assert_eq!(unsafe { b.cast::<u8>().read() }, 55);
        assert!(map_aliases(&[(at(b, 1), at(a, 0), PAGE as u64), (at(b, 2), at(b, 1), PAGE as u64)]));
        let shown = unsafe { ((at(b, 1) as *const u8).read(), (at(b, 2) as *const u8).read()) };
        assert_eq!(shown, (44, 44));
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    #[test]
    fn lazy_views_are_mapped_when_touched() {
        leila_gpu::use_lazy_views(materialize);
        let mut pages = [0usize; 3];
        let mut n = 3;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let reserve = || XMemVirtualAlloc(std::ptr::null_mut(), 3 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        let (a, b, c, d) = (reserve(), reserve(), reserve(), reserve());
        let at = |p: *mut c_void, page: usize| p.wrapping_byte_add(page * PAGE);
        let lazy = |p: *mut c_void| LAZY.read().unwrap().contains_key(&(p as usize));
        let host = |p: *mut c_void| {
            use leila_gpu::memcalls::sys::VirtualQuery;
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            unsafe { VirtualQuery(p, &mut info, size_of_val(&info)) };
            info.State
        };
        assert_eq!(map_pages(a, 3, pages.as_ptr(), false), a);
        for k in 0..3 {
            unsafe { at(a, k).cast::<u8>().write(20 + k as u8) };
        }

        assert_eq!(map_pages(b, 3, pages.as_ptr(), true), b);
        assert!(lazy(b));
        assert_eq!(host(b), MEM_RESERVE);
        assert_eq!(physical().views.get(&(b as usize)).map(|v| v.0), Some(3 * PAGE));
        assert_eq!(unsafe { at(b, 1).cast::<u8>().read_volatile() }, 21);
        assert!(!lazy(b));
        assert_eq!(host(at(b, 2)), MEM_COMMIT);
        unsafe { at(b, 2).cast::<u8>().write_volatile(42) };
        assert_eq!(unsafe { at(a, 2).cast::<u8>().read() }, 42);

        assert_eq!(map_pages(c, 3, pages.as_ptr(), true), c);
        assert!(lazy(c));
        assert_eq!(map_pages(c, 3, std::ptr::null(), true), c);
        assert!(!lazy(c));
        assert!(!physical().views.contains_key(&(c as usize)));
        assert_eq!(host(c), MEM_RESERVE);
        assert_eq!(map_pages(c, 3, pages.as_ptr(), false), c);
        assert_eq!(unsafe { c.cast::<u8>().read() }, 20);

        assert_eq!(map_pages(d, 3, pages.as_ptr(), true), d);
        assert_eq!(map_pages(at(d, 1), 1, std::ptr::null(), true), at(d, 1));
        assert!(lazy(d) && lazy(at(d, 2)));
        assert!(!physical().views.contains_key(&(at(d, 1) as usize)));
        assert!(materialize(at(d, 2) as usize, 1));
        assert!(!lazy(at(d, 2)) && lazy(d));
        assert_eq!(unsafe { at(d, 2).cast::<u8>().read() }, 42);
        assert_eq!(host(at(d, 1)), MEM_RESERVE);
        let mut info: BasicInformation = unsafe { std::mem::zeroed() };
        assert_eq!(XMemVirtualQuery(unsafe { GetCurrentProcess() }, d, &mut info), 1);
        assert_eq!(info.host.State, MEM_COMMIT);
        assert!(!lazy(d));
        assert!(!materialize(d as usize, PAGE));

        for p in [a, b, c, d] {
            map_pages(p, 3, std::ptr::null(), true);
        }
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    #[test]
    fn views_in_the_books_alone_are_read_from_their_pages() {
        use_soft_views();
        let counted = |what: Soft| SOFT_N[what as usize].load(Ordering::Relaxed);
        let before = [Soft::Noted, Soft::NotedPool, Soft::NotedCopies, Soft::Gone, Soft::Real, Soft::FaultOther, Soft::Reads].map(counted);
        let mut pages = [0usize; 4];
        let mut n = 4;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let reserve = || XMemVirtualAlloc(std::ptr::null_mut(), 4 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        let (pool, heap) = (reserve(), reserve());
        let lazy = |at: usize| LAZY.read().unwrap().contains_key(&at);
        let host = |at: usize| {
            use leila_gpu::memcalls::sys::VirtualQuery;
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            unsafe { VirtualQuery(at as *const c_void, &mut info, size_of_val(&info)) };
            info.State
        };
        let read = |at: usize, len: usize| {
            let mut out = vec![0xeeu8; len];
            let answer = soft_read(at, out.as_mut_ptr(), len);
            (answer, out)
        };
        let alias = |to: usize, from: usize| alias_as(to as u64, from as u64, PAGE as u64, false, true);
        for k in 0..4 {
            assert_eq!(map_pages((pool + k * PAGE) as *mut c_void, 1, pages[k..].as_ptr(), true) as usize, pool + k * PAGE);
            assert!(write_physical(&pages[k..k + 1], 0, &vec![k as u8 + 1; PAGE]));
        }
        for (to, from) in [(0, 2), (1, 0), (2, 3)] {
            assert!(alias(heap + to * PAGE, pool + from * PAGE));
        }
        for k in 0..4 {
            assert!(lazy(pool + k * PAGE));
            assert_eq!(host(pool + k * PAGE), MEM_RESERVE);
            assert_eq!(lazy(heap + k * PAGE), k < 3);
            assert_eq!(host(heap + k * PAGE), MEM_RESERVE);
        }
        assert_eq!(soft_runs(heap, 4 * PAGE), [(heap, 3 * PAGE)]);
        assert_eq!(soft_runs(heap + PAGE / 2, PAGE), [(heap + PAGE / 2, PAGE)]);
        assert!(soft_runs(heap + 3 * PAGE, PAGE).is_empty());
        for (k, byte) in [(0, 3), (1, 1), (2, 4)] {
            let ((from_pages, n), out) = read(heap + k * PAGE, 3 * PAGE);
            assert!(from_pages);
            assert_eq!(n, PAGE);
            assert!(out[..PAGE].iter().all(|&b| b == byte) && out[PAGE..].iter().all(|&b| b == 0xee), "page {k}");
        }
        let (answer, out) = read(heap + PAGE - 4, 8);
        assert_eq!((answer, &out[..]), ((true, 4), &[3, 3, 3, 3, 0xee, 0xee, 0xee, 0xee][..]));
        assert_eq!(read(heap + 3 * PAGE, PAGE).0, (false, PAGE));
        assert!((0..3).all(|k| lazy(heap + k * PAGE) && host(heap + k * PAGE) == MEM_RESERVE));
        assert!(alias(heap, pool + PAGE));
        assert!(lazy(heap) && host(heap) == MEM_RESERVE);
        assert_eq!(read(heap, 1), ((true, 1), vec![2]));
        assert!(alias_as((heap + PAGE) as u64, 0, PAGE as u64, false, true));
        assert!(!lazy(heap + PAGE) && !physical().views.contains_key(&(heap + PAGE)));
        assert_eq!(soft_runs(heap, 4 * PAGE), [(heap, PAGE), (heap + 2 * PAGE, PAGE)]);
        assert_eq!(read(heap + PAGE, 2 * PAGE).0, (false, PAGE));
        assert_eq!(unsafe { ((heap + 2 * PAGE) as *const u8).read_volatile() }, 4);
        assert!(!lazy(heap + 2 * PAGE));
        assert_eq!(host(heap + 2 * PAGE), MEM_COMMIT);
        unsafe { ((heap + 2 * PAGE) as *mut u8).write_volatile(77) };
        assert_eq!(read(pool + 3 * PAGE, 2), ((true, 2), vec![77, 4]));
        assert_eq!(read(heap + 2 * PAGE, 1).0, (false, 1));
        assert_eq!(map_pages((pool + 3 * PAGE) as *mut c_void, 1, std::ptr::null(), true) as usize, pool + 3 * PAGE);
        assert!(!lazy(pool + 3 * PAGE));
        assert_eq!(unsafe { ((heap + 2 * PAGE) as *const u8).read_volatile() }, 77);
        let after = [Soft::Noted, Soft::NotedPool, Soft::NotedCopies, Soft::Gone, Soft::Real, Soft::FaultOther, Soft::Reads].map(counted);
        for (i, least) in [8, 4, 4, 3, 1, 1, 6].into_iter().enumerate() {
            assert!(after[i] - before[i] >= least, "count {i}: {} to {}", before[i], after[i]);
        }
        let line = soft_line(&mut ([0; SOFT_FIELDS], [0; 2]), 10).expect("something to say");
        assert!(line.contains("noted with no view of the host's") && line.contains("by a fault of other code (the last at"), "{line}");
        assert!(alias_as(heap as u64, 0, 4 * PAGE as u64, false, true));
        map_pages(pool as *mut c_void, 4, std::ptr::null(), true);
        assert_eq!(host(heap + 2 * PAGE), MEM_RESERVE);
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    #[test]
    fn a_reader_in_place_faults_into_a_lazy_view_while_a_mapping_waits() {
        leila_gpu::use_lazy_views(materialize);
        let mut pages = [0usize; 2];
        let mut n = 2;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let reserve = || XMemVirtualAlloc(std::ptr::null_mut(), 2 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        let (a, b, c) = (reserve(), reserve(), reserve());
        assert_eq!(map_pages(a as *mut c_void, 2, pages.as_ptr(), false) as usize, a);
        unsafe { (a as *mut u8).write(9) };
        assert_eq!(map_pages(b as *mut c_void, 2, pages.as_ptr(), true) as usize, b);
        let (reading, read) = (std::sync::Barrier::new(2), std::sync::atomic::AtomicU8::new(0));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let _reading = leila_gpu::title_memory_reading();
                reading.wait();
                std::thread::sleep(std::time::Duration::from_millis(50));
                read.store(unsafe { (b as *const u8).read_volatile() }, std::sync::atomic::Ordering::Relaxed);
            });
            reading.wait();
            assert_eq!(map_pages(c as *mut c_void, 2, pages.as_ptr(), true) as usize, c);
        });
        assert_eq!(read.load(std::sync::atomic::Ordering::Relaxed), 9);
        for p in [a, b, c] {
            map_pages(p as *mut c_void, 2, std::ptr::null(), true);
        }
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    #[test]
    fn a_copy_of_consecutive_pages_shows_them_through_one_view() {
        let mut pages = [0usize; 4];
        let mut n = 4;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let reserve = || XMemVirtualAlloc(std::ptr::null_mut(), 4 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        let (a, b, c) = (reserve(), reserve(), reserve());
        let at = |p: *mut c_void, page: usize| p.wrapping_byte_add(page * PAGE);
        let order = [pages[0], pages[1], pages[2]];
        assert_eq!(XMemMapPhysicalPages(a, 3, order.as_ptr()), a);
        assert_eq!(XMemMapPhysicalPages(at(a, 3), 1, pages[3..].as_ptr()), at(a, 3));
        for k in 0..4 {
            unsafe { at(a, k).cast::<u8>().write(10 + k as u8) };
        }
        let runs = {
            let physical = physical();
            let slices: Vec<Slice> = (0..4).map(|k| physical.slice_at(at(a, k) as usize).unwrap()).collect();
            runs_of(&slices)
        };
        assert_eq!(runs, vec![4]);
        for (to, in_one) in [(b, false), (c, true)] {
            assert!(alias_as(to as u64, a as u64, 4 * PAGE as u64, in_one, false));
            for k in 0..4 {
                assert_eq!(unsafe { at(to, k).cast::<u8>().read() }, 10 + k as u8);
            }
        }
        assert_eq!(physical().views.get(&(c as usize)).map(|v| v.0), Some(4 * PAGE));
        assert_eq!(physical().views.get(&(b as usize)).map(|v| v.0), Some(PAGE));
        assert!(map_alias(b as u64, at(a, 1) as u64, PAGE as u64));
        assert!(alias_as(b as u64, a as u64, 4 * PAGE as u64, true, false));
        assert_eq!(physical().views.get(&(b as usize)).map(|v| v.0), Some(4 * PAGE));
        for k in 0..4 {
            assert_eq!(unsafe { at(b, k).cast::<u8>().read() }, 10 + k as u8);
        }
        assert!(map_alias(at(c, 1) as u64, 0, PAGE as u64));
        assert_eq!(query(at(c, 1)).host.State, MEM_RESERVE);
        for k in [0, 2, 3] {
            assert_eq!(unsafe { at(c, k).cast::<u8>().read() }, 10 + k as u8);
        }
        assert!(XMemMapPhysicalPages(at(a, 2), 1, std::ptr::null()) == at(a, 2));
        assert!(!alias_as(c as u64, a as u64, 4 * PAGE as u64, true, false));
        assert_eq!(query(at(c, 1)).host.State, MEM_RESERVE);
        for k in [0, 2, 3] {
            assert_eq!(query(at(c, k)).host.State, MEM_COMMIT);
            assert_eq!(unsafe { at(c, k).cast::<u8>().read() }, 10 + k as u8);
        }
        for p in [a, b, c] {
            XMemMapPhysicalPages(p, 4, std::ptr::null());
        }
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    #[test]
    fn a_remap_with_an_unknown_page_leaves_the_pages_it_showed() {
        let mut pages = [0usize; 2];
        let mut n = 2;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        unsafe {
            a.cast::<u8>().write(0x5a);
            a.wrapping_byte_add(PAGE).cast::<u8>().write(0xa5);
        }
        assert_eq!(XMemFreePhysicalPages(1, pages[1..].as_ptr()), 1);
        assert!(XMemMapPhysicalPages(a, 2, pages.as_ptr()).is_null());
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(query(a.wrapping_byte_add(PAGE)).host.State, MEM_COMMIT);
        unsafe {
            assert_eq!(a.cast::<u8>().read(), 0x5a);
            assert_eq!(a.wrapping_byte_add(PAGE).cast::<u8>().read(), 0xa5);
        }
        assert_eq!(XMemMapPhysicalPages(a, 2, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(1, pages[..1].as_ptr()), 1);
    }

    #[test]
    fn a_failed_alias_leaves_the_destination_it_showed() {
        let mut pages = [0usize; 1];
        let mut n = 1;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        let b = XMemVirtualAlloc(
            std::ptr::null_mut(),
            PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        let empty = XMemVirtualAlloc(
            std::ptr::null_mut(),
            PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null() && !b.is_null() && !empty.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 1, pages.as_ptr()), a);
        assert_eq!(XMemMapPhysicalPages(b, 1, pages.as_ptr()), b);
        unsafe {
            a.cast::<u8>().write(0x11);
            b.cast::<u8>().write(0x77);
        }
        assert!(!map_alias(b as u64, empty as u64, PAGE as u64));
        assert_eq!(query(b).host.State, MEM_COMMIT);
        assert_eq!(unsafe { b.cast::<u8>().read() }, 0x77);
        assert_eq!(XMemMapPhysicalPages(a, 1, std::ptr::null()), a);
        assert_eq!(XMemMapPhysicalPages(b, 1, std::ptr::null()), b);
        assert_eq!(XMemFreePhysicalPages(1, pages.as_ptr()), 1);
    }

    #[test]
    fn an_alias_of_a_page_over_itself_keeps_it() {
        let mut pages = [0usize; 1];
        let mut n = 1;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 1, pages.as_ptr()), a);
        unsafe { a.cast::<u8>().write(0x5a) };
        assert!(map_alias(a as u64, a as u64, PAGE as u64));
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(unsafe { a.cast::<u8>().read() }, 0x5a);
        assert_eq!(XMemMapPhysicalPages(a, 1, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(1, pages.as_ptr()), 1);
    }

    #[test]
    fn an_alias_that_shifts_over_its_source_keeps_both_pages() {
        let mut pages = [0usize; 2];
        let mut n = 2;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            3 * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        unsafe {
            a.cast::<u8>().write(0x11);
            a.wrapping_byte_add(PAGE).cast::<u8>().write(0x22);
        }
        assert!(map_alias(
            a.wrapping_byte_add(PAGE) as u64,
            a as u64,
            (2 * PAGE) as u64
        ));
        unsafe {
            assert_eq!(a.wrapping_byte_add(PAGE).cast::<u8>().read(), 0x11);
            assert_eq!(a.wrapping_byte_add(2 * PAGE).cast::<u8>().read(), 0x22);
        }
        assert_eq!(XMemMapPhysicalPages(a, 3, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    #[test]
    fn a_read_in_place_never_meets_the_gap_of_a_remapping() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut pages = [0usize; 3];
        let mut n = 3;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            3 * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);
        unsafe {
            a.cast::<u8>().write(1);
            a.wrapping_byte_add(PAGE).cast::<u8>().write(1);
        }
        let first = a as usize;
        let (swapped, swapped_again) = ([pages[1], pages[0], pages[2]], [pages[0], pages[2], pages[1]]);
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let reader = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut reads = 0u64;
                while reads == 0 || !stop.load(Ordering::Relaxed) {
                    let _reading = leila_gpu::title_memory_reading();
                    assert_eq!(unsafe { (first as *const u8).read_volatile() }, 1);
                    reads += 1;
                }
                reads
            })
        };
        for _ in 0..2000 {
            assert_eq!(XMemMapPhysicalPages(a, 3, swapped.as_ptr()), a);
            assert_eq!(XMemMapPhysicalPages(a, 3, swapped_again.as_ptr()), a);
        }
        stop.store(true, Ordering::Relaxed);
        assert!(reader.join().expect("the reader never faulted") > 0);
        assert_eq!(XMemMapPhysicalPages(a, 3, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    #[test]
    fn a_read_by_range_waits_only_for_a_remapping_that_meets_it() {
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        leila_gpu::set_range_lock(true);
        let mut pages = [0usize; 6];
        let mut n = 6;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 6 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(!a.is_null());
        let (x, y) = (a as usize, a as usize + 3 * PAGE);
        assert_eq!(XMemMapPhysicalPages(x as *mut c_void, 3, pages.as_ptr()) as usize, x);
        assert_eq!(XMemMapPhysicalPages(y as *mut c_void, 3, pages[3..].as_ptr()) as usize, y);
        unsafe {
            (x as *mut u8).write(1);
            ((y + PAGE + 5) as *mut u8).write(2);
        }
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let refused = std::sync::Arc::new(AtomicU64::new(0));
        let apart = {
            let (stop, refused) = (stop.clone(), refused.clone());
            std::thread::spawn(move || {
                let mut reads = 0u64;
                while reads == 0 || !stop.load(Ordering::Relaxed) {
                    let Some(_reading) = leila_gpu::title_memory_reading_of_now(x, 3 * PAGE) else {
                        refused.fetch_add(1, Ordering::Relaxed);
                        continue;
                    };
                    assert_eq!(unsafe { (x as *const u8).read_volatile() }, 1);
                    reads += 1;
                }
                reads
            })
        };
        let meeting = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut reads = 0u64;
                while reads == 0 || !stop.load(Ordering::Relaxed) {
                    let _reading = leila_gpu::title_memory_reading_of(y + PAGE + 5, 1);
                    assert_eq!(unsafe { ((y + PAGE + 5) as *const u8).read_volatile() }, 2);
                    reads += 1;
                }
                reads
            })
        };
        for _ in 0..2000 {
            assert_eq!(XMemMapPhysicalPages(y as *mut c_void, 3, pages[3..].as_ptr()) as usize, y);
        }
        stop.store(true, Ordering::Relaxed);
        assert!(apart.join().expect("the reader apart never faulted") > 0);
        assert!(meeting.join().expect("the reader of the remapped view never faulted") > 0);
        assert_eq!(refused.load(Ordering::Relaxed), 0, "a read apart from the remapping had to wait");
        assert_eq!(XMemMapPhysicalPages(a, 6, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(6, pages.as_ptr()), 1);
    }

    #[test]
    fn a_title_thread_goes_on_using_the_rest_of_a_view() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let pages = allocate(4);
        for _ in 0..200 {
            let a = XMemVirtualAlloc(
                std::ptr::null_mut(),
                4 * PAGE,
                MEM_RESERVE | PAGES_64K,
                0,
                PAGE_READWRITE,
            );
            assert!(!a.is_null());
            assert_eq!(XMemMapPhysicalPages(a, 4, pages.as_ptr()), a);
            let (first, stop) = (a as usize, AtomicBool::new(false));
            unsafe { (first as *mut u64).write_volatile(0) };
            std::thread::scope(|s| {
                let title = s.spawn(|| {
                    let mut n = 0u64;
                    unsafe {
                        while !stop.load(Ordering::Relaxed) {
                            assert_eq!((first as *const u64).read_volatile(), n);
                            n += 1;
                            (first as *mut u64).write_volatile(n);
                        }
                    }
                    n
                });
                while !title.is_finished() && unsafe { (first as *const u64).read_volatile() } < 100 {}
                for page in [3, 2, 1] {
                    let at = a.wrapping_byte_add(page * PAGE);
                    assert_eq!(XMemMapPhysicalPages(at, 1, std::ptr::null()), at);
                    assert_eq!(XMemMapPhysicalPages(at, 1, pages[page..].as_ptr()), at);
                }
                stop.store(true, Ordering::Relaxed);
                assert!(title.join().expect("the title's thread never faulted") > 0);
            });
            assert_eq!(XMemMapPhysicalPages(a, 4, std::ptr::null()), a);
        }
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    #[test]
    fn a_scatter_of_many_pages_is_what_one_after_the_other_is() {
        const N: usize = 200;
        let pages = allocate(N);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 2 * N * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        let at = |k: usize| (a + k * PAGE) as *mut c_void;
        let first = |k: usize| at(k).cast::<u64>();
        for round in 0..4_usize {
            let to: Vec<*mut c_void> = (0..N).map(|i| at((i + 7 * round) % N)).collect();
            assert_eq!(XMemMapPhysicalPagesScatter(to.as_ptr(), N, pages.as_ptr()), 1);
            for i in 0..N {
                unsafe {
                    if round > 0 {
                        assert_eq!(first((i + 7 * round) % N).read(), (1000 * (round - 1) + i) as u64);
                    }
                    first((i + 7 * round) % N).write((1000 * round + i) as u64);
                }
            }
        }
        let half = (N / 2 * PAGE) as u64;
        let (from, to) = (a as u64, at(N) as u64);
        assert!(map_aliases(&[(to, from, half), (to + half, to, half)]));
        for k in 0..N / 2 {
            unsafe {
                assert_eq!(first(N + k).read(), first(k).read());
                assert_eq!(first(N + N / 2 + k).read(), first(k).read());
                first(N + k).write(5);
                assert_eq!(first(k).read(), 5);
            }
        }
        let to = [at(0), at(1), at(0), at(2), at(3), at(0)];
        let what = [pages[5], pages[6], 0, 0, pages[7], pages[8]];
        assert_eq!(XMemMapPhysicalPagesScatter(to.as_ptr(), 6, what.as_ptr()), 1);
        assert_eq!(query(at(2)).host.State, MEM_RESERVE);
        unsafe {
            first(0).write(77);
            assert_eq!(XMemMapPhysicalPagesScatter([at(2), at(4), at(6)].as_ptr(), 3, [pages[8]; 3].as_ptr()), 1);
            assert_eq!((first(2).read(), first(4).read(), first(6).read()), (77, 77, 77));
        }
        assert_eq!(XMemMapPhysicalPagesScatter([at(0), at(1)].as_ptr(), 2, [pages[0], 1].as_ptr()), 0);
        assert_eq!(XMemMapPhysicalPages(at(0), 4, std::ptr::null()), at(0));
        unsafe { VirtualFree(at(0), 4 * PAGE, MEM_RELEASE | 1  ) };
        assert_eq!(XMemMapPhysicalPages(at(0), 4, pages.as_ptr()), at(0));
        assert!(map_aliases(&[(a as u64, 0, (2 * N * PAGE) as u64)]));
        assert!((0..2 * N).all(|k| query(at(k)).host.State == MEM_RESERVE));
        assert!(physical().views.range(a..a + 2 * N * PAGE).next().is_none());
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
    }

    #[test]
    fn a_batched_copy_with_an_unknown_source_leaves_every_destination_it_showed() {
        let physical_pages = allocate(4);
        let reserve = |n: usize| {
            XMemVirtualAlloc(
                std::ptr::null_mut(),
                n * PAGE,
                MEM_RESERVE | PAGES_64K,
                0,
                PAGE_READWRITE,
            )
        };
        let (pool, heap, empty) = (reserve(1), reserve(3), reserve(1));
        assert!(!pool.is_null() && !heap.is_null() && !empty.is_null());
        assert_eq!(XMemMapPhysicalPages(pool, 1, physical_pages[..1].as_ptr()), pool);
        assert_eq!(XMemMapPhysicalPages(heap, 3, physical_pages[1..].as_ptr()), heap);
        let at = |k: usize| heap.wrapping_byte_add(k * PAGE);
        unsafe {
            pool.cast::<u8>().write(0x5a);
            at(0).cast::<u8>().write(0x11);
            at(1).cast::<u8>().write(0x22);
            at(2).cast::<u8>().write(0x33);
        }
        let pages = [
            (heap as usize, Some(pool as usize)),
            (at(1) as usize, Some(heap as usize)),
            (at(2) as usize, Some(empty as usize)),
        ];
        assert!(!map_aliases_by_page(&pages));
        for k in 0..3 {
            assert_eq!(query(at(k)).host.State, MEM_COMMIT);
            assert_eq!(unsafe { at(k).cast::<u8>().read() }, [0x11, 0x22, 0x33][k]);
        }
        assert_eq!(XMemMapPhysicalPages(heap, 3, std::ptr::null()), heap);
        assert_eq!(XMemMapPhysicalPages(pool, 1, std::ptr::null()), pool);
        assert_eq!(XMemFreePhysicalPages(4, physical_pages.as_ptr()), 1);
    }

    #[test]
    fn pages_mapped_again_hold_what_they_held() {
        let pages = allocate(3);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 8 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(!a.is_null());
        let at = |k: usize| a.wrapping_byte_add(k * PAGE);
        for round in 0..6_usize {
            for (k, page) in pages.iter().enumerate() {
                let to = at((round + 2 * k) % 8);
                assert_eq!(XMemMapPhysicalPages(to, 1, page), to);
                let first = to.cast::<u64>();
                unsafe {
                    if round > 0 {
                        assert_eq!(first.read(), (round * 16 + k - 16) as u64);
                        assert_eq!(first.add(PAGE / 8 - 1).read(), k as u64);
                    }
                    first.write((round * 16 + k) as u64);
                    first.add(PAGE / 8 - 1).write(k as u64);
                }
            }
            for k in 0..pages.len() {
                let to = at((round + 2 * k) % 8);
                assert_eq!(XMemMapPhysicalPages(to, 1, std::ptr::null()), to);
                assert_eq!(query(to).host.State, MEM_RESERVE);
            }
            if round == 3 {
                unsafe {
                    VirtualFree(a, 8 * PAGE, MEM_RELEASE | 1  )
                };
            }
        }
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    #[test]
    fn mapping_no_pages_changes_nothing() {
        let pages = allocate(2);
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        unsafe { a.cast::<u8>().write(5) };
        let second = a.wrapping_byte_add(PAGE);

        for at in [a, second, a.wrapping_byte_add(2 * PAGE)] {
            assert_eq!(XMemMapPhysicalPages(at, 0, pages.as_ptr()), at);
            assert_eq!(XMemMapPhysicalPages(at, 0, std::ptr::null()), at);
            assert!(map_alias(at as u64, a as u64, 0));
            assert!(map_alias(at as u64, 0, 0));
        }

        let view = physical().views.get(&(a as usize)).map(|v| v.0);
        assert_eq!(view, Some(2 * PAGE));
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(query(second).host.State, MEM_COMMIT);
        assert_eq!(unsafe { a.cast::<u8>().read() }, 5);

        assert_eq!(XMemMapPhysicalPages(second, 1, std::ptr::null()), second);
        assert_eq!(query(second).host.State, MEM_RESERVE);
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(XMemMapPhysicalPages(a, 1, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    #[test]
    #[ignore = "a benchmark"]
    fn map_bench() {
        use std::sync::atomic::AtomicU64;
        use std::time::{Duration, Instant};
        let pages = allocate(1024);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 1024 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        for mapping in [false, true] {
            let (done, waited, worst, maps) =
                (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
            let until = Instant::now() + Duration::from_secs(3);
            std::thread::scope(|s| {
                if mapping {
                    s.spawn(|| {
                        let at: Vec<*mut c_void> = (0..256).map(|i| (a + i * PAGE) as *mut c_void).collect();
                        while Instant::now() < until {
                            assert_eq!(XMemMapPhysicalPagesScatter(at.as_ptr(), 256, pages.as_ptr()), 1);
                            assert_eq!(XMemMapPhysicalPagesScatter(at.as_ptr(), 256, std::ptr::null()), 1);
                            maps.fetch_add(512, Ordering::Relaxed);
                        }
                    });
                }
                for t in 0..24 {
                    let (pages, done, waited, worst) = (&pages, &done, &waited, &worst);
                    s.spawn(move || {
                        let mut i = 256 + t * 16;
                        while Instant::now() < until {
                            let page = &pages[i..=i];
                            i = if i == 256 + t * 16 + 15 { 256 + t * 16 } else { i + 1 };
                            let began = Instant::now();
                            assert!(pages_known(page, 0, PAGE));
                            let mut window = page_window(page, 0, PAGE).unwrap();
                            let looked = began.elapsed();
                            window.bytes().fill(t as u8);
                            let began = Instant::now();
                            pages_written(page, 0, PAGE);
                            let took = (looked + began.elapsed()).as_nanos() as u64;
                            waited.fetch_add(took, Ordering::Relaxed);
                            worst.fetch_max(took, Ordering::Relaxed);
                            done.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                }
            });
            let n = done.load(Ordering::Relaxed).max(1);
            println!(
                "mapping {mapping}: {:.0} requests/s, {:.1} us of each on lookups and notices (worst {:.1} ms); {:.0} maps/s",
                n as f64 / 3.0,
                waited.load(Ordering::Relaxed) as f64 / n as f64 / 1e3,
                worst.load(Ordering::Relaxed) as f64 / 1e6,
                maps.load(Ordering::Relaxed) as f64 / 3.0
            );
        }
        assert_eq!(XMemFreePhysicalPages(1024, pages.as_ptr()), 1);
    }

    fn allocate(n: usize) -> Vec<usize> {
        let (mut pages, mut given) = (vec![0; n], n);
        assert_eq!(
            XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()),
            1
        );
        assert_eq!(given, n);
        pages
    }

    fn page_bytes(page: usize) -> Vec<u8> {
        let slice = page_table().pages.get(&page).cloned().expect("known page");
        View::map(&slice, 1).expect("mapped").bytes().to_vec()
    }

    fn protection(at: *mut c_void) -> u32 {
        use leila_gpu::memcalls::sys::VirtualQuery;
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        assert!(unsafe { VirtualQuery(at, &mut info, size_of_val(&info)) } != 0);
        info.Protect
    }

    #[test]
    fn a_mapping_of_the_same_pages_is_left_alone() {
        use leila_gpu::memcalls::sys::{PAGE_READONLY, VirtualProtect};
        let pages = allocate(3);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 3 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(!a.is_null());
        let saved = REMAP_SAVED[0].load(Ordering::Relaxed);
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        assert!(REMAP_SAVED[0].load(Ordering::Relaxed) >= saved, "a first mapping is a mapping");
        let mut old = 0;
        assert!(unsafe { VirtualProtect(a, 2 * PAGE, PAGE_READONLY, &mut old) } != 0);
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        assert_eq!(protection(a), PAGE_READONLY);
        assert!(REMAP_SAVED[0].load(Ordering::Relaxed) > saved, "and was counted");
        assert_eq!(XMemMapPhysicalPagesScatter([a].as_ptr(), 1, pages.as_ptr()), 1);
        assert_eq!(protection(a), PAGE_READONLY);
        let b = XMemVirtualAlloc(std::ptr::null_mut(), 3 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(map_alias(b as u64, a as u64, 2 * PAGE as u64));
        assert!(unsafe { VirtualProtect(b, PAGE, PAGE_READONLY, &mut old) } != 0);
        assert!(map_alias(b as u64, a as u64, 2 * PAGE as u64));
        assert_eq!(protection(b), PAGE_READONLY);
        assert_eq!(XMemMapPhysicalPages(a, 2, pages[1..].as_ptr()), a);
        assert_eq!(protection(a), PAGE_READWRITE);
        assert!(unsafe { VirtualProtect(b, PAGE, PAGE_READONLY, &mut old) } != 0);
        assert_eq!(XMemMapPhysicalPages(b, 2, [pages[0], pages[2]].as_ptr()), b);
        assert_eq!(protection(b), PAGE_READWRITE);
        assert_eq!(unsafe { b.wrapping_byte_add(PAGE).cast::<u8>().read() }, page_bytes(pages[2])[0]);
        assert!(XMemMapPhysicalPages(b, 1, [usize::MAX].as_ptr()).is_null());
        for at in [a, b] {
            assert_eq!(XMemMapPhysicalPages(at, 3, std::ptr::null()), at);
        }
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    #[test]
    fn runs_group_consecutive_pages_of_one_allocation() {
        let (a, b) = (allocate(3), allocate(1));
        let lengths = |pages: &[usize], offset, len| {
            runs(pages, offset, len).map(|r| r.iter().map(|&(_, n)| n).collect::<Vec<_>>())
        };
        assert_eq!(lengths(&a, 0, 3 * PAGE), Some(vec![3]));
        assert_eq!(lengths(&a, PAGE + 5, 10), Some(vec![1]));
        assert_eq!(lengths(&a, PAGE - 1, 2), Some(vec![2]));
        assert_eq!(lengths(&a, 0, 0), Some(vec![]));
        assert_eq!(
            lengths(&[a[0], a[2], a[1]], 0, 3 * PAGE),
            Some(vec![1, 1, 1])
        );
        assert_eq!(lengths(&[a[1], a[2], b[0]], 0, 3 * PAGE), Some(vec![2, 1]));
        assert_eq!(lengths(&[b[0], a[1]], 0, 2 * PAGE), Some(vec![1, 1]));
        assert_eq!(lengths(&a, 0, 3 * PAGE + 1), None);
        assert_eq!(lengths(&[a[0], 0x10], 0, 2 * PAGE), None);
        assert_eq!(lengths(&a, usize::MAX, 2), None);
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn writes_cross_runs_and_allocations() {
        let (a, b) = (allocate(2), allocate(1));
        let pages = [a[0], a[1], b[0]];
        let data: Vec<u8> = (0..2 * PAGE + 64).map(|i| (i * 7 % 251) as u8).collect();
        let offset = PAGE - 32;
        assert!(!write_physical(&pages, offset, &data));
        assert!(write_physical(&pages, offset, &data[..2 * PAGE]));
        let seen: Vec<u8> = pages.iter().flat_map(|&p| page_bytes(p)).collect();
        assert!(seen[..offset].iter().all(|&b| b == 0), "before the offset");
        assert_eq!(seen[offset..offset + 2 * PAGE], data[..2 * PAGE]);
        assert!(seen[offset + 2 * PAGE..].iter().all(|&b| b == 0), "after");
        assert!(
            !write_physical(&[a[0], 0x10], 0, &data[..PAGE + 1]),
            "unknown page"
        );
        assert_eq!(XMemFreePhysicalPages(2, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn pages_say_where_they_are_mapped() {
        let pages = allocate(3);
        let reserve = |n: usize| {
            let at = XMemVirtualAlloc(std::ptr::null_mut(), n * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
            assert!(!at.is_null());
            at
        };
        let (a, b) = (reserve(3), reserve(4));
        assert!(shown_at(&pages, 0, 3 * PAGE).is_empty(), "mapped nowhere");
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);
        let second = b.wrapping_byte_add(PAGE);
        assert_eq!(XMemMapPhysicalPages(second, 2, pages[1..].as_ptr()), second);
        let (a, second) = (a as usize, second as usize);
        let sorted = |mut runs: Vec<(usize, usize)>| {
            runs.sort_unstable();
            runs
        };
        assert_eq!(shown_at(&pages, 0, PAGE), vec![(a, PAGE)]);
        assert_eq!(shown_at(&pages, 0x4000, 0x3000), vec![(a + 0x4000, 0x3000)]);
        assert_eq!(
            shown_at(&pages, PAGE + 1, PAGE),
            sorted(vec![(a + PAGE + 1, PAGE), (second + 1, PAGE)])
        );
        let middle = (a + PAGE) as *mut c_void;
        assert_eq!(XMemMapPhysicalPages(middle, 1, std::ptr::null()), middle);
        assert_eq!(
            shown_at(&pages, 0, 3 * PAGE),
            sorted(vec![(a, PAGE), (a + 2 * PAGE, PAGE), (second, 2 * PAGE)])
        );
        assert!(shown_at(&pages, 0, 3 * PAGE + 1).is_empty());
        for (at, n) in [(a, 3), (second, 2)] {
            let at = at as *mut c_void;
            assert_eq!(XMemMapPhysicalPages(at, n, std::ptr::null()), at);
        }
        assert!(shown_at(&pages, 0, 3 * PAGE).is_empty());
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    #[test]
    fn mapping_is_busy_from_a_quarter_of_the_time_to_a_twentieth() {
        let ms = std::time::Duration::from_millis;
        assert!(!busy_after(false, ms(60), ms(250)) && busy_after(false, ms(70), ms(250)));
        assert!(busy_after(true, ms(15), ms(250)) && !busy_after(true, ms(12), ms(250)));
        assert!(!busy_after(true, ms(5), ms(4000)));
    }

    #[test]
    fn page_windows_cover_one_run_in_place() {
        let (a, b) = (allocate(3), allocate(1));
        let mut window = page_window(&a, PAGE + 3, PAGE).expect("one run");
        assert_eq!(window.bytes().len(), PAGE);
        window.bytes().fill(0x5a);
        drop(window);
        let (second, third) = (page_bytes(a[1]), page_bytes(a[2]));
        assert!(second[..3].iter().all(|&b| b == 0));
        assert!(second[3..].iter().all(|&b| b == 0x5a));
        assert!(third[..3].iter().all(|&b| b == 0x5a));
        assert!(third[3..].iter().all(|&b| b == 0));
        assert!(page_window(&[a[0], b[0]], 0, PAGE + 1).is_none());
        assert!(page_window(&[a[1], a[0]], 0, PAGE + 1).is_none());
        assert!(page_window(&[0x10], 0, 1).is_none());
        assert!(page_window(&[a[0], b[0]], 0, PAGE).is_some());
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn gpu_protection_page_alignment() {
        assert_eq!(page_aligned_range(0, 0x1000), None);
        assert_eq!(page_aligned_range(0x1_0000, 0), None);
        assert_eq!(page_aligned_range(0x1_0000, 0x1000), Some((0x1_0000, 0x1000)));
        assert_eq!(page_aligned_range(0x1_0123, 1), Some((0x1_0000, 0x1000)));
        assert_eq!(page_aligned_range(0x1_0f00, 0x200), Some((0x1_0000, 0x2000)));
        assert_eq!(page_aligned_range(usize::MAX - 0x10, 0x100), None);
    }

    #[test]
    fn gpu_protection_clears_ro_on_rw_or_plain_protect() {
        assert_eq!(classify_gpu_protection(PAGE_READWRITE | PAGE_GRAPHICS_READONLY), GpuProtection::ReadOnly);
        assert_eq!(classify_gpu_protection(PAGE_READWRITE | PAGE_GRAPHICS_EXECUTE_READ), GpuProtection::ReadOnly);
        assert_eq!(classify_gpu_protection(PAGE_READWRITE | PAGE_GRAPHICS_READWRITE), GpuProtection::Clear);
        assert_eq!(classify_gpu_protection(PAGE_READWRITE | PAGE_GRAPHICS_EXECUTE_READWRITE), GpuProtection::Clear);
        assert_eq!(
            classify_gpu_protection(PAGE_READWRITE | PAGE_GRAPHICS_READONLY | PAGE_GRAPHICS_READWRITE),
            GpuProtection::Clear
        );
        assert_eq!(classify_gpu_protection(PAGE_READWRITE), GpuProtection::Clear);
        assert_eq!(classify_gpu_protection(PAGE_NOACCESS | PAGE_GRAPHICS_NOACCESS), GpuProtection::Keep);
    }
}

#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(BasicInformation, 64, { host: 0, flags: 48, tag_code: 56, tag: 60 });
        assert_layout!(WorkingSet, 80, {
            title_limit: 0, title_used: 8, tools_limit: 16, tools_used: 24, stack_used: 32,
            physical_pages: 36, gpu_optimal_limit: 40, gpu_optimal_used: 48,
            tools_gpu_optimal_limit: 56, tools_gpu_optimal_used: 64, kernel_pool_used: 72,
            kernel_pool_limit: 76,
        });
        assert_layout!(MemOption, 16, { option: 0, value: 8 });
        assert_layout!(WorkingSetTail, 40, {
            direct_storage_used: 0, frame_preserve_bytes: 4, title_used_peak: 8,
            gpu_page_table_bytes: 16, cpu_page_table_bytes: 20, reserved: 24,
        });
    }

    #[test]
    fn heaps_and_hysteresis_are_answered() {
        assert_eq!(XMemGetAllocationHysteresis(7, 1), 0);
        assert_eq!(XMemSetAllocationHysteresis(7, 1, 4 << 20), 1);
        assert_eq!(XMemGetAllocationHysteresis(7, 1), 4 << 20);
        assert_eq!(XMemGetAllocationHysteresis(7, 0), 0);
        assert_eq!(XMemPreallocateFreeSpace(7, 1), 1);

        let heap = XMemCreateWin32Heap(0, std::ptr::null_mut());
        assert!(!heap.is_null());
        let mut length = 0;
        let mut name = [0xffu8; 8];
        let get = |size, name: &mut [u8; 8], length: &mut usize| {
            XMemGetWin32HeapName(heap, name.as_mut_ptr(), size, length)
        };
        assert_eq!(get(8, &mut name, &mut length), 0);
        assert_eq!(XMemSetWin32HeapName(heap, c"Audio".as_ptr().cast(), 6), 1);
        assert_eq!(get(3, &mut name, &mut length), 0);
        assert_eq!(length, 6);
        assert_eq!(get(8, &mut name, &mut length), 1);
        assert_eq!(&name[..6], b"Audio\0");
        let destroyed = unsafe { leila_gpu::memcalls::sys::HeapDestroy(heap) };
        assert_ne!(destroyed, 0);

        assert!(!XMemGetTitleHeap().is_null());
        XMemSetOption(MemOption {
            option: 1,
            value: 1,
        });
        let mut plain = [0u8; 64];
        let refused = XMemResetWriteWatch(plain.as_mut_ptr().cast(), plain.len());
        assert_ne!(refused, 0);
    }

    #[test]
    fn the_longer_working_set_follows_the_runtime_build() {
        assert!(has_working_set_tail(WORKING_SET_TAIL_BUILD));
        assert!(has_working_set_tail((26100 << 32) | 10000));
        assert!(!has_working_set_tail((26100 << 32) | 7901));
        assert!(!has_working_set_tail(0));
        let tail = WorkingSetTail::with_peak(5 << 30);
        assert_eq!(tail.title_used_peak, 5 << 30);
        assert_eq!(tail.direct_storage_used, 0);
    }
}
