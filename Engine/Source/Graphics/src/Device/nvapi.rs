use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE, D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT, D3D12_HEAP_DESC,
    D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0,
    ID3D12Device, ID3D12Heap,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{GUID, Interface, PCSTR, w};

const ID_INITIALIZE: u32 = 0x0150_E828;
const ID_QUERY_CPU_VISIBLE_VIDMEM: u32 = 0x2632_2BC3;
const ID_CREATE_HEAP2: u32 = 0x924B_E9D6;

const NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM: u32 = 1;

pub(crate) const MIN_EXPANDED_BAR_BYTES: u64 = 256 << 20;

static ASKED: AtomicBool = AtomicBool::new(false);

static STATUS: Mutex<Option<String>> = Mutex::new(None);

pub fn ask(on: bool) {
    ASKED.store(on, Ordering::Relaxed);
}

pub(crate) fn note_status(text: impl Into<String>) {
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = Some(text.into());
}

pub fn status() -> String {
    if let Some(s) = STATUS.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return s.clone();
    }
    if cvv_asked() {
        "enabled (awaiting GPU probe)".to_owned()
    } else {
        "off (default)".to_owned()
    }
}

#[repr(C)]
struct NvHeapParams {
    version: u32,
    nv_heap_flags: u32,
}

const NV_HEAP_PARAMS_VER1: u32 = (size_of::<NvHeapParams>() as u32) | (1 << 16);

const _: () = assert!(size_of::<NvHeapParams>() == 8);
const _: () = assert!(NV_HEAP_PARAMS_VER1 == 0x0001_0008);

type QueryInterfaceFn = unsafe extern "C" fn(u32) -> *mut c_void;
type InitializeFn = unsafe extern "C" fn() -> i32;
type QueryCvvFn = unsafe extern "C" fn(*mut c_void, *mut u64, *mut u64) -> i32;
type CreateHeap2Fn =
    unsafe extern "C" fn(*mut c_void, *const D3D12_HEAP_DESC, *const NvHeapParams, *const GUID, *mut *mut c_void) -> i32;

struct NvApi {
    query_cvv: QueryCvvFn,
    create_heap2: CreateHeap2Fn,
}

fn parse_env_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

pub(crate) fn small_bar_most() -> u64 {
    static MOST: OnceLock<Option<u64>> = OnceLock::new();
    let asked = *MOST.get_or_init(|| std::env::var("LEILA_CVV_SMALL").ok().map(|text| small_bar_bytes(Some(&text))));
    asked.unwrap_or_else(crate::cardwindow::small_share)
}

const SMALL_BAR_BYTES: u64 = 64 << 20;

const SMALL_BAR_TRY: u64 = 4 << 20;

fn small_bar_bytes(value: Option<&str>) -> u64 {
    let Some(value) = value else { return 0 };
    match value.trim().parse::<u64>() {
        Ok(mib @ 16..=224) => mib << 20,
        _ if parse_env_bool(value) == Some(true) => SMALL_BAR_BYTES,
        _ => 0,
    }
}

static SMALL_TAKEN: AtomicU64 = AtomicU64::new(0);

static SMALL_FULL: AtomicBool = AtomicBool::new(false);

pub(crate) fn small_bar_full() {
    if !SMALL_FULL.swap(true, Ordering::Relaxed) {
        tracing::info!(
            taken_mib = SMALL_TAKEN.load(Ordering::Relaxed) >> 20,
            "small BAR (LEILA_CVV_SMALL): full; no more is asked for, what comes next stays in the PC's memory"
        );
    }
}

pub(crate) fn small_bar_take(size: u64) -> bool {
    !SMALL_FULL.load(Ordering::Relaxed) && take_within(&SMALL_TAKEN, size, small_bar_most())
}

fn take_within(taken: &AtomicU64, size: u64, most: u64) -> bool {
    let Some(size) = heap_size_bytes(size) else { return false };
    taken
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |t| t.checked_add(size).filter(|&t| t <= most))
        .is_ok()
}

pub(crate) fn small_bar_give(size: u64) {
    if let Some(size) = heap_size_bytes(size) {
        SMALL_TAKEN.fetch_sub(size, Ordering::Relaxed);
    }
}

pub(crate) struct SmallBarBytes(pub(crate) u64);

impl Drop for SmallBarBytes {
    fn drop(&mut self) {
        small_bar_give(self.0);
    }
}

fn cvv_asked() -> bool {
    full_asked() || small_bar_most() > 0
}

pub(crate) fn full_asked() -> bool {
    if let Ok(v) = std::env::var("LEILA_CVV")
        && let Some(parsed) = parse_env_bool(&v)
    {
        return parsed;
    }
    ASKED.load(Ordering::Relaxed)
}

fn api() -> Option<&'static NvApi> {
    static API: OnceLock<Option<NvApi>> = OnceLock::new();
    API.get_or_init(|| {
        unsafe {
            let dll = LoadLibraryExW(w!("nvapi64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let qi_raw = GetProcAddress(dll, PCSTR::from_raw(c"nvapi_QueryInterface".as_ptr().cast()))?;
            let qi = std::mem::transmute::<unsafe extern "system" fn() -> isize, QueryInterfaceFn>(qi_raw);

            let init_raw = qi(ID_INITIALIZE);
            let query_raw = qi(ID_QUERY_CPU_VISIBLE_VIDMEM);
            let heap2_raw = qi(ID_CREATE_HEAP2);
            if init_raw.is_null() || query_raw.is_null() || heap2_raw.is_null() {
                tracing::warn!("nvapi64.dll is missing required CVV entry points");
                return None;
            }
            let init = std::mem::transmute::<*mut c_void, InitializeFn>(init_raw);
            let init_status = init();
            if init_status != 0 {
                tracing::warn!(status = init_status, "NvAPI_Initialize failed");
                return None;
            }
            Some(NvApi {
                query_cvv: std::mem::transmute::<*mut c_void, QueryCvvFn>(query_raw),
                create_heap2: std::mem::transmute::<*mut c_void, CreateHeap2Fn>(heap2_raw),
            })
        }
    })
    .as_ref()
}

fn heap_size_bytes(size: u64) -> Option<u64> {
    let align = u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT);
    size.max(1).checked_next_multiple_of(align)
}

pub(crate) fn has_expanded_bar(total: u64) -> bool {
    total > MIN_EXPANDED_BAR_BYTES
}

pub(crate) fn whole_card_seen(device: &ID3D12Device) -> bool {
    static SEEN: OnceLock<bool> = OnceLock::new();
    *SEEN.get_or_init(|| {
        let Some(api) = api() else { return false };
        let (mut total, mut free) = (0u64, 0u64);
        let status = unsafe { (api.query_cvv)(device.as_raw(), &raw mut total, &raw mut free) };
        status == 0 && has_expanded_bar(total)
    })
}

pub(crate) fn cpu_visible_vidmem(device: &ID3D12Device) -> Option<u64> {
    static TOTAL: OnceLock<Option<u64>> = OnceLock::new();
    *TOTAL.get_or_init(|| {
        if !cvv_asked() {
            return None;
        }
        let api = api()?;
        let mut total = 0u64;
        let mut free = 0u64;
        let status = unsafe { (api.query_cvv)(device.as_raw(), &raw mut total, &raw mut free) };
        if status != 0 || total == 0 {
            let made = small_bar_most() > 0 && create_cpu_visible_heap(device, SMALL_BAR_TRY).is_ok();
            tracing::warn!(status, total, made, "NvAPI_D3D12_QueryCpuVisibleVidmem unavailable");
            return made.then(small_bar_most);
        }
        tracing::info!(
            total_mib = total >> 20,
            free_mib = free >> 20,
            "NVAPI CPU-visible vidmem"
        );
        Some(total)
    })
}

pub(crate) fn create_cpu_visible_heap(device: &ID3D12Device, size: u64) -> windows::core::Result<ID3D12Heap> {
    let api = api().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    let bytes = heap_size_bytes(size).ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: bytes,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        },
        Alignment: u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT),
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let params = NvHeapParams {
        version: NV_HEAP_PARAMS_VER1,
        nv_heap_flags: NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM,
    };
    let iid = ID3D12Heap::IID;
    let mut raw: *mut c_void = std::ptr::null_mut();
    let status = unsafe { (api.create_heap2)(device.as_raw(), &raw const desc, &raw const params, &raw const iid, &raw mut raw) };
    if status != 0 || raw.is_null() {
        tracing::warn!(status, bytes, "NvAPI_D3D12_CreateHeap2 failed");
        return Err(windows::core::Error::from(E_FAIL));
    }
    Ok(unsafe { ID3D12Heap::from_raw(raw) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_params_layout_and_version_match_nvapi() {
        assert_eq!(size_of::<NvHeapParams>(), 8);
        assert_eq!(NV_HEAP_PARAMS_VER1, 0x0001_0008);
    }

    #[test]
    fn expanded_bar_requires_more_than_256_mib() {
        assert!(!has_expanded_bar(0));
        assert!(!has_expanded_bar(200 << 20));
        assert!(!has_expanded_bar(256 << 20));
        assert!(has_expanded_bar((256 << 20) + 1));
        assert!(has_expanded_bar(16 << 30));
    }

    #[test]
    fn a_small_bar_is_taken_up_to_its_limit_and_given_back() {
        assert_eq!(small_bar_bytes(None), 0);
        assert_eq!(small_bar_bytes(Some("0")), 0);
        assert_eq!(small_bar_bytes(Some("1")), SMALL_BAR_BYTES);
        assert_eq!(small_bar_bytes(Some("64")), 64 << 20);
        assert_eq!(small_bar_bytes(Some("900")), 0);
        assert!((0..=1024u64).all(|n| !has_expanded_bar(small_bar_bytes(Some(&n.to_string())))));
        let taken = AtomicU64::new(0);
        assert!(take_within(&taken, 1, 128 << 10));
        assert_eq!(taken.load(Ordering::Relaxed), 64 << 10);
        assert!(!take_within(&taken, 65 << 10, 128 << 10));
        assert!(take_within(&taken, 64 << 10, 128 << 10));
        assert!(!take_within(&taken, 1, 128 << 10));
        assert!(!take_within(&AtomicU64::new(0), 1, 0));
    }

    #[test]
    fn heap_size_rounds_up_to_placement_alignment() {
        let align = u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT);
        assert_eq!(heap_size_bytes(0), Some(align));
        assert_eq!(heap_size_bytes(1), Some(align));
        assert_eq!(heap_size_bytes(4096), Some(align));
        assert_eq!(heap_size_bytes(align), Some(align));
        assert_eq!(heap_size_bytes(align + 1), Some(2 * align));
        assert_eq!(heap_size_bytes(u64::MAX), None);
    }

    #[test]
    fn env_bool_parses_standard_tokens() {
        assert_eq!(parse_env_bool("1"), Some(true));
        assert_eq!(parse_env_bool("on"), Some(true));
        assert_eq!(parse_env_bool("0"), Some(false));
        assert_eq!(parse_env_bool("off"), Some(false));
        assert_eq!(parse_env_bool(""), None);
    }
}
