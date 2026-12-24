use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

#[inline]
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_INPLACE");
        if on {
            tracing::info!("in place (LEILA_INPLACE): cache write-backs and transient releases of the fed graphics heap are copied where they lie");
        }
        on
    })
}

fn kept() -> bool {
    on() || crate::heapfeed::in_place_wanted()
}

pub(crate) const WINDOW: u64 = 256 << 20;

struct Section {
    size: u64,
    whole: bool,
    heap: Option<Option<ID3D12Heap>>,
    windows: HashMap<u64, Option<ID3D12Resource>>,
}

static SECTIONS: Mutex<BTreeMap<usize, Section>> = Mutex::new(BTreeMap::new());

fn sections() -> std::sync::MutexGuard<'static, BTreeMap<usize, Section>> {
    SECTIONS.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn section_made(handle: usize, size: u64, whole: bool) {
    if !kept() {
        return;
    }
    let old = sections().insert(handle, Section { size, whole, heap: None, windows: HashMap::new() });
    if let Some(old) = old {
        let_go(old);
    }
}

pub fn section_gone(handle: usize) {
    if !kept() {
        return;
    }
    let gone = sections().remove(&handle);
    if let Some(gone) = gone {
        STATS[GONE].fetch_add(1, Ordering::Relaxed);
        let_go(gone);
    }
}

fn let_go(section: Section) {
    let buffers: Vec<ID3D12Resource> = section.windows.into_values().flatten().collect();
    let heap = section.heap.flatten();
    if heap.is_some() || !buffers.is_empty() {
        crate::host::retire((buffers, heap));
    }
}

pub(crate) fn open(device: &ID3D12Device, handle: usize) -> windows::core::Result<ID3D12Heap> {
    unsafe { device.cast::<ID3D12Device3>()?.OpenExistingHeapFromFileMapping(HANDLE(handle as *mut std::ffi::c_void)) }
}

pub(crate) fn place(device: &ID3D12Device, heap: &ID3D12Heap, offset: u64, size: u64) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER,
        ..Default::default()
    };
    let mut placed: Option<ID3D12Resource> = None;
    unsafe { device.CreatePlacedResource(heap, offset, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut placed)? };
    placed.ok_or_else(windows::core::Error::empty)
}

pub(crate) fn windows_of(offset: u64, len: u64, size: u64) -> impl Iterator<Item = (u64, u64, u64, u64)> {
    let end = (offset + len).min(size);
    let mut at = offset;
    std::iter::from_fn(move || {
        if at >= end {
            return None;
        }
        let w = at / WINDOW;
        let from = w * WINDOW;
        let stop = end.min(from + WINDOW);
        let piece = (w, at - from, stop - at, size.min(from + WINDOW) - from);
        at = stop;
        Some(piece)
    })
}

pub(crate) struct Source {
    pub(crate) at: usize,
    pub(crate) len: u64,
    pub(crate) buffer: ID3D12Resource,
    pub(crate) offset: u64,
}

const NOT_SHOWN: usize = 0;
const NOT_WHOLE: usize = 1;
const HEAP_REFUSED: usize = 2;
const PLACE_REFUSED: usize = 3;
const NO_HOST: usize = 4;
const IN_PLACE: usize = 5;
const IN_PLACE_BYTES: usize = 6;
const SNAPSHOT: usize = 7;
const SNAPSHOT_BYTES: usize = 8;
const HEAPS: usize = 9;
const PLACED: usize = 10;
const GONE: usize = 11;

static STATS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];

fn stats_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_INPLACE_STATS"))
}

#[inline]
fn fallback(why: usize, len: usize) -> bool {
    if stats_on() {
        STATS[why].fetch_add(1, Ordering::Relaxed);
        STATS[SNAPSHOT].fetch_add(1, Ordering::Relaxed);
        STATS[SNAPSHOT_BYTES].fetch_add(len as u64, Ordering::Relaxed);
    }
    false
}

#[inline]
pub(crate) fn counted_in_place(len: u64) {
    if stats_on() {
        STATS[IN_PLACE].fetch_add(1, Ordering::Relaxed);
        STATS[IN_PLACE_BYTES].fetch_add(len, Ordering::Relaxed);
    }
}

pub(crate) fn largest_section(at: usize, len: usize) -> Option<u64> {
    let mut runs = Vec::new();
    if !crate::titleviews::runs(at, len, &mut runs) {
        return None;
    }
    let sections = sections();
    runs.iter().try_fold(0, |most, run| sections.get(&run.0).filter(|s| s.whole).map(|s| most.max(s.size)))
}

pub(crate) fn sources(at: usize, len: usize, out: &mut Vec<Source>) -> bool {
    out.clear();
    thread_local!(static RUNS: std::cell::RefCell<Vec<(usize, u64, usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) });
    RUNS.with_borrow_mut(|runs| {
        if !crate::titleviews::runs(at, len, runs) {
            return fallback(NOT_SHOWN, len);
        }
        let Some(host) = crate::host::host() else {
            return fallback(NO_HOST, len);
        };
        let mut sections = sections();
        for &(handle, offset, a, n) in runs.iter() {
            let Some(section) = sections.get_mut(&handle).filter(|s| s.whole) else {
                out.clear();
                return fallback(NOT_WHOLE, len);
            };
            let heap = section.heap.get_or_insert_with(|| match open(&host.device, handle) {
                Ok(heap) => {
                    STATS[HEAPS].fetch_add(1, Ordering::Relaxed);
                    tracing::info!(
                        megabytes = section.size >> 20,
                        "in place: a section of the title's memory opened as a heap for the copy queue"
                    );
                    Some(heap)
                }
                Err(error) => {
                    refused_once("a section was not opened as a heap; its ranges are copied as before", handle, &error);
                    None
                }
            });
            let Some(heap) = heap.clone() else {
                out.clear();
                return fallback(HEAP_REFUSED, len);
            };
            let mut title = a;
            for (w, off, bytes, window) in windows_of(offset, n as u64, section.size) {
                let buffer = section.windows.entry(w).or_insert_with(|| match place(&host.device, &heap, w * WINDOW, window) {
                    Ok(buffer) => {
                        STATS[PLACED].fetch_add(1, Ordering::Relaxed);
                        Some(buffer)
                    }
                    Err(error) => {
                        refused_once("a buffer was not placed in a section's heap; its ranges are copied as before", handle, &error);
                        None
                    }
                });
                let Some(buffer) = buffer.clone() else {
                    out.clear();
                    return fallback(PLACE_REFUSED, len);
                };
                out.push(Source { at: title, len: bytes, buffer, offset: off });
                title += bytes as usize;
            }
            if title != a + n {
                out.clear();
                return fallback(NOT_WHOLE, len);
            }
        }
        true
    })
}

fn refused_once(what: &str, handle: usize, error: &windows::core::Error) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 4 {
        tracing::warn!(section = format_args!("{handle:#x}"), %error, "in place (LEILA_INPLACE): {what}");
    }
}

pub(crate) fn line(frames: f64) {
    if !kept() || !stats_on() {
        return;
    }
    let s: [f64; 9] = std::array::from_fn(|k| STATS[k].swap(0, Ordering::Relaxed) as f64 / frames);
    let kept: [u64; 3] = [HEAPS, PLACED, GONE].map(|k| STATS[k].load(Ordering::Relaxed));
    tracing::info!(
        "in place (LEILA_INPLACE), a frame, cache write-backs and transient releases of the fed heap: in place {:.1} \
         ranges {:.0} KiB; copied as before {:.1} ranges {:.0} KiB, of them not shown by views {:.1}, not a section committed \
         whole {:.1}, heap refused {:.1}, buffer refused {:.1}, no host {:.1}; so far {} heaps opened, {} buffers placed, {} \
         sections let go",
        s[IN_PLACE],
        s[IN_PLACE_BYTES] / 1024.0,
        s[SNAPSHOT],
        s[SNAPSHOT_BYTES] / 1024.0,
        s[NOT_SHOWN],
        s[NOT_WHOLE],
        s[HEAP_REFUSED],
        s[PLACE_REFUSED],
        s[NO_HOST],
        kept[0],
        kept[1],
        kept[2],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_cut_a_section_at_256_mib_windows() {
        assert_eq!(windows_of(0x1000, 0x2000, 0x4000_0000).collect::<Vec<_>>(), vec![(0, 0x1000, 0x2000, WINDOW)]);
        let u = WINDOW;
        assert_eq!(
            windows_of(u - 0x1000, 0x3000, 4 * u).collect::<Vec<_>>(),
            vec![(0, u - 0x1000, 0x1000, u), (1, 0, 0x2000, u)]
        );
        let size = u + 0x8000;
        assert_eq!(windows_of(u - 0x1000, 0x4000, size).collect::<Vec<_>>(), vec![
            (0, u - 0x1000, 0x1000, u),
            (1, 0, 0x3000, 0x8000)
        ]);
        assert_eq!(windows_of(size, 0x1000, size).collect::<Vec<_>>(), Vec::new());
        assert_eq!(windows_of(0, 0, size).collect::<Vec<_>>(), Vec::new());
    }
}
