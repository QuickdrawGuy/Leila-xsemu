use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

use crate::inplace::{Placed, PlacementBacking, cover, native_stretch};

const K64: u64 = 64 << 10;

const LOW: u64 = 1 << 32;

const MOST: u64 = 512 << 20;

fn parse_mode(raw: Option<&str>) -> Option<bool> {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("1" | "true" | "on") => Some(true),
        Some("0" | "false" | "off") => Some(false),
        _ => None,
    }
}

fn is_ampere_adapter_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.contains("rtx 30") || lower.contains("cmp ") || lower.contains("a100") || lower.contains("a40") || lower.contains("a6000") || lower.contains("a10") {
        return true;
    }
    if lower.contains("nvidia") {
        for token in ["ga102", "ga103", "ga104", "ga106", "ga107"] {
            if lower.contains(token) {
                return true;
            }
        }
    }
    false
}

fn resolve_port_mode(raw: Option<&str>, adapter_name: Option<&str>) -> bool {
    match parse_mode(raw) {
        Some(explicit) => explicit,
        None => !adapter_name.is_some_and(is_ampere_adapter_name),
    }
}

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LEILA_PORT_CONSTANTS").ok();
        let adapter_name = leila_shader::emit::host::hardware_adapter().map(|(_, name, _)| name);
        resolve_port_mode(raw.as_deref(), adapter_name.as_deref())
    })
}

struct Region {
    start: u64,
    end: u64,
    section: usize,
    heap: ID3D12Heap,
    view: std::sync::Arc<crate::inplace::SectionView>,
}

unsafe impl Send for Region {}

static REGIONS: Mutex<Vec<Region>> = Mutex::new(Vec::new());

static BOUNDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

static STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];
const TWIN_REFUSED: usize = 8;

pub(crate) fn wanted(at: u64, len: u64) -> bool {
    on() && at.checked_add(len).is_some_and(|end| end <= LOW && len > 0) || len > 0 && crate::heap_twin::contains(at, len)
}

pub(crate) fn place_for(start: u64, len: u64, window: bool) -> Option<Placed> {
    if !wanted(start, len) {
        return None;
    }
    let host = crate::host::host()?;
    match place_in(&host.device, start, len) {
        Ok(placed) => {
            crate::inplace::counted(window, len);
            static TWIN_PLACEMENTS: AtomicU64 = AtomicU64::new(0);
            let (count, message) = match placed.backing {
                PlacementBacking::TitleMemory => (&STATS[2], "renderer port 1: title memory in place, read and written by the card where the title has it"),
                PlacementBacking::HeapTwin => (&TWIN_PLACEMENTS, "renderer port 1: buffer placed in the GPU_UPLOAD graphics heap twin, updated by CPU copies"),
            };
            let n = count.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 32 || n.is_power_of_two() {
                tracing::info!(
                    start = format_args!("{start:#x}"),
                    len,
                    window,
                    "{message}"
                );
            }
            Some(placed)
        }
        Err((at, why)) => {
            let message = if at == TWIN_REFUSED {
                "renderer port 1: GPU_UPLOAD graphics heap twin refused a buffer, a regular copy instead"
            } else {
                let reason = match at {
                    3 | 4 => crate::residency::NoDirect::NotOpenable,
                    5 | 6 => crate::residency::NoDirect::HostRefused,
                    _ => crate::residency::NoDirect::HostUnavailable,
                };
                crate::residency::direct_refused(len, reason);
                "renderer port 1: title memory not in place, a copy as before"
            };
            let n = STATS[at].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(start = format_args!("{start:#x}"), len, window, why, "{message}");
            }
            None
        }
    }
}

pub(crate) fn place_in(device: &ID3D12Device, start: u64, len: u64) -> Result<Placed, (usize, String)> {
    let at = start & !(K64 - 1);
    let end = (start + len.max(1)).next_multiple_of(K64);
    if crate::heap_twin::contains(at, end - at) {
        return crate::heap_twin::place(device, at, end, start).map_err(|e| (TWIN_REFUSED, e.to_string()));
    }
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let i = match regions.iter().position(|r| r.start <= at && end <= r.end) {
        Some(i) => i,
        None => {
            let region = open_region(device, at, end)?;
            regions.push(region);
            let n = regions.len() - 1;
            let r = &regions[n];
            STATS[0].fetch_add(1, Ordering::Relaxed);
            STATS[1].fetch_add(r.end - r.start, Ordering::Relaxed);
            bounds(&regions);
            n
        }
    };
    let region = &regions[i];
    let buffer = crate::inplace::place(device, &region.heap, at - region.start, end - at).map_err(|e| (6, format!("no buffer placed in the region: {e}")))?;
    let gpu = unsafe { buffer.GetGPUVirtualAddress() } + (start - at);
    Ok(Placed {
        buffer, heap: region.heap.clone(), backing: PlacementBacking::TitleMemory,
        gpu, bias: start - at, keep: Some(region.view.clone()),
    })
}

fn open_region(device: &ID3D12Device, at: u64, end: u64) -> Result<Region, (usize, String)> {
    let Some(stretch) = native_stretch(at as usize, (end - at) as usize) else {
        let c = cover(at as usize, (end - at) as usize);
        if c == crate::inplace::Cover::Scattered {
            tracing::info!(layout = %crate::inplace::cover_layout(at as usize, (end - at) as usize), "renderer port 1: the scattered stretch's views");
        }
        return Err((3, format!("not one native-import-eligible stretch of a section: {c:?}")));
    };
    let (mut first, mut bytes, mut offset) = (stretch.first as u64, stretch.bytes as u64, stretch.offset);
    if first < LOW && first + bytes > LOW {
        bytes = LOW.saturating_sub(first);
    }
    if bytes > MOST {
        offset += at - first;
        (first, bytes) = (at, end - at);
    }
    if bytes > MOST {
        return Err((3, format!("{bytes:#x} bytes, over the most of a region")));
    }
    if first > at || first + bytes < end || offset % K64 != 0 {
        return Err((3, format!("the stretch {first:#x}+{bytes:#x} does not hold it")));
    }
    let section = stretch.section as usize;
    let Some(view) = crate::inplace::SectionView::map(section, offset, bytes as usize) else {
        return Err((5, format!("no view of the stretch: {bytes:#x} bytes at offset {offset:#x}")));
    };
    if !crate::inplace::committed(view.base(), bytes as usize) {
        return Err((4, "pages of the stretch are not committed".to_owned()));
    }
    match crate::inplace::open(device, crate::inplace::From::Part(view.base(), bytes as usize)) {
        Ok(heap) => {
            tracing::info!(
                start = format_args!("{first:#x}"),
                bytes,
                section = format_args!("{:p}", stretch.section),
                offset = format_args!("{offset:#x}"),
                view = format_args!("{:#x}", view.base()),
                "renderer port 1: a stretch of the title's graphics memory opened as a host heap through a view of ours"
            );
            Ok(Region { start: first, end: first + bytes, section, heap, view })
        }
        Err(e) => Err((5, format!("refused by the host: {e}"))),
    }
}

fn bounds(regions: &[Region]) {
    let lo = regions.iter().map(|r| r.start).min().unwrap_or(0);
    let hi = regions.iter().map(|r| r.end).max().unwrap_or(0);
    BOUNDS[0].store(lo, Ordering::Relaxed);
    BOUNDS[1].store(hi, Ordering::Relaxed);
}

pub(crate) fn forget(at: usize, len: usize) {
    let (at, end) = (at as u64, (at as u64).saturating_add(len as u64));
    if BOUNDS[1].load(Ordering::Relaxed) <= at || BOUNDS[0].load(Ordering::Relaxed) >= end {
        return;
    }
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let before = regions.len();
    regions.retain(|r| r.end <= at || r.start >= end);
    STATS[7].fetch_add((before - regions.len()) as u64, Ordering::Relaxed);
    bounds(&regions);
}

pub(crate) fn holds_any() -> bool {
    BOUNDS[1].load(Ordering::Relaxed) != 0
}

pub(crate) fn section_gone(section: usize) {
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let before = regions.len();
    regions.retain(|r| r.section != section);
    STATS[7].fetch_add((before - regions.len()) as u64, Ordering::Relaxed);
    bounds(&regions);
}
fn touches(at: usize, len: usize) -> bool {
    let hi = BOUNDS[1].load(Ordering::Relaxed);
    hi != 0 && (at as u64) < hi && (at as u64).saturating_add(len as u64) > BOUNDS[0].load(Ordering::Relaxed)
}

pub(crate) fn filled(src: usize, len: usize) {
    if touches(src, len) {
        STATS[9].fetch_add(1, Ordering::Relaxed);
        STATS[10].fetch_add(len as u64, Ordering::Relaxed);
    }
}

pub(crate) fn copied(dst: usize, src: usize, len: usize) {
    if touches(dst, len) || touches(src, len) {
        STATS[11].fetch_add(1, Ordering::Relaxed);
        STATS[12].fetch_add(len as u64, Ordering::Relaxed);
    }
}

pub(crate) fn log(frames: f64) {
    crate::heap_twin::log(frames);
    if !on() {
        return;
    }
    let s: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
    let per: Vec<f64> = STATS[9..].iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "renderer port 1 (LEILA_PORT_CONSTANTS=1): {} regions of the title's graphics memory in place ({} MB), {} title buffers and windows placed in them \
         (no host copy, nothing sent up or fetched back for them); per frame on the CPU: {:.0} fills read out of them ({:.1} KB), {:.1} buffer copies \
         touching them ({:.1} KB); since the start refused: {} not one stretch of a section, {} not committed, {} by the host, {} no buffer; {} regions \
         forgotten (other pages mapped there)",
        s[0],
        s[1] >> 20,
        s[2],
        per[0],
        per[1] / 1024.0,
        per[2],
        per[3] / 1024.0,
        s[3],
        s[4],
        s[5],
        s[6],
        s[7],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memcalls::sys as mem;

    #[test]
    fn only_memory_below_4_gib_is_wanted_with_the_switch() {
        if !on() {
            assert!(!wanted(0x3431_0000, 0x1000));
        }
        let low = |at: u64, len: u64| at.checked_add(len).is_some_and(|end| end <= LOW && len > 0);
        assert!(low(0x34e1_0000, 0xae0_0000));
        assert!(!low(0xffff_0000, 0x2_0000));
        assert!(!low(0x000e_1c80_0000, 0x1000));
        assert!(!low(u64::MAX, 2));
    }

    #[test]
    fn warp_a_stretch_of_a_reserved_section_is_used_in_place_through_a_view_of_ours() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = crate::inplace::tests::warp() else { return };
        if windows::core::Interface::cast::<ID3D12Device13>(&device).is_err() {
            return;
        }
        const K: usize = 64 << 10;
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let section = mem::CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                mem::PAGE_READWRITE | mem::SEC_RESERVE,
                0,
                8 * K as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            crate::inplace::title_memory_section(section as usize, (8 * K) as u64, true);
            let hole = mem::VirtualAlloc2(process, std::ptr::null(), 8 * K, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0)
                .cast::<u8>();
            assert!(!hole.is_null());
            mem::VirtualFree(hole.cast(), 3 * K, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER);
            let mut views = Vec::new();
            for (page, n) in [(0usize, 3usize), (3, 5)] {
                let view = mem::MapViewOfFile3(section, process, hole.add(page * K).cast(), (page * K) as u64, n * K, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
                assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
                assert!(!mem::VirtualAlloc(view.Value, n * K, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null());
                crate::inplace::title_memory_view(view.Value as usize, n * K, section as usize, (page * K) as u64);
                views.push(view);
            }
            let base = hole as u64;
            let (start, len) = (base + K as u64 + 0x40, 5 * K as u64);
            let placed = place_in(&device, start, len).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(placed.bias, 0x40);
            let mut rig = crate::inplace::Rig::new(&device).unwrap();
            for (i, b) in std::slice::from_raw_parts_mut(start as *mut u8, len as usize).iter_mut().enumerate() {
                *b = (i * 7 + 3) as u8;
            }
            let got = rig.fetch(&placed.buffer, placed.bias, len as usize).unwrap();
            assert!(got == std::slice::from_raw_parts(start as *const u8, len as usize), "the card reads the title's bytes, across both views");
            rig.store(&placed.buffer, placed.bias + 3 * K as u64, &[0x5a; 256]).unwrap();
            assert!(std::slice::from_raw_parts((start + 3 * K as u64) as *const u8, 256).iter().all(|&b| b == 0x5a), "the card's write shows in the title's view");
            let regions = REGIONS.lock().unwrap().len();
            let second = place_in(&device, base + 6 * K as u64, 100).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(REGIONS.lock().unwrap().len(), regions, "one region for the stretch");
            assert_eq!(second.bias, 0);
            let expected: Vec<u8> = std::slice::from_raw_parts(start as *const u8, len as usize).to_vec();
            let mut old = 0;
            assert_ne!(
                mem::VirtualProtect(views[0].Value, 256, mem::PAGE_READONLY, &mut old),
                0,
                "the title's view can be made read-only under the heap"
            );
            assert_ne!(mem::VirtualProtect(views[0].Value, 256, mem::PAGE_READWRITE, &mut old), 0);
            assert_ne!(
                mem::UnmapViewOfFile2(process, views[1], mem::MEM_PRESERVE_PLACEHOLDER),
                0,
                "the title's view can be unmapped under the heap"
            );
            let got = rig.fetch(&placed.buffer, placed.bias, len as usize).unwrap();
            assert!(got == expected, "the card still reads the section's pages after the title's view went");
            crate::port::section_gone(section as usize);
            let got = rig.fetch(&placed.buffer, placed.bias, len as usize).unwrap();
            assert!(got == expected, "the placed buffer keeps its pages");
            drop((placed, second));
            forget(base as usize, 8 * K);
            assert!(mem::UnmapViewOfFile2(process, views[0], mem::MEM_PRESERVE_PLACEHOLDER) != 0, "the title's own view can be unmapped");
            crate::inplace::views_gone(base as usize, 8 * K);
            mem::VirtualFree(hole.cast(), 0, mem::MEM_RELEASE);
            mem::VirtualFree(hole.add(3 * K).cast(), 0, mem::MEM_RELEASE);
            crate::inplace::title_memory_section_gone(section as usize);
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    #[test]
    fn parse_mode_handles_explicit_values_and_defaults_to_none() {
        assert_eq!(parse_mode(Some("1")), Some(true));
        assert_eq!(parse_mode(Some(" true ")), Some(true));
        assert_eq!(parse_mode(Some("ON")), Some(true));
        assert_eq!(parse_mode(Some("0")), Some(false));
        assert_eq!(parse_mode(Some("off")), Some(false));
        assert_eq!(parse_mode(Some("auto")), None);
        assert_eq!(parse_mode(None), None);
    }

    #[test]
    fn resolve_port_mode_disables_default_on_ampere_but_honors_explicit_override() {
        assert!(!resolve_port_mode(None, Some("NVIDIA GeForce RTX 3090")));
        assert!(!resolve_port_mode(Some("auto"), Some("NVIDIA GeForce RTX 3060 Ti")));
        assert!(resolve_port_mode(Some("1"), Some("NVIDIA GeForce RTX 3090")));
        assert!(!resolve_port_mode(Some("0"), Some("NVIDIA GeForce RTX 4090")));
        assert!(resolve_port_mode(None, Some("NVIDIA GeForce RTX 4090")));
    }
}
