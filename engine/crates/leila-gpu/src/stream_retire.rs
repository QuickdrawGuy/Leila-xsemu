use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

pub const STREAM_PAGE: usize = 64 << 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PoolClass {
    Unknown = 0,
    CpuOnly = 1,
    GpuPrimary = 2,
    WriteCombined = 3,
    Coherent = 4,
}

impl PoolClass {
    pub const COUNT: usize = 5;

    pub fn from_gdkx(mem_type: u32, protect: u32) -> Self {
        const PAGE_WRITECOMBINE: u32 = 0x0400;
        const PAGE_GRAPHICS_NOACCESS: u32 = 0x0800;
        const PAGE_GRAPHICS_READONLY: u32 = 0x1000;
        const PAGE_GRAPHICS_READWRITE: u32 = 0x2000;
        const PAGE_GRAPHICS_EXECUTE: u32 = 0x4000;
        const PAGE_GRAPHICS_EXECUTE_READ: u32 = 0x8000;
        const PAGE_GRAPHICS_EXECUTE_READWRITE: u32 = 0x1_0000;
        const PAGE_GRAPHICS_COHERENT: u32 = 0x2_0000;
        const ANY_GPU_ACCESS: u32 = PAGE_GRAPHICS_READONLY
            | PAGE_GRAPHICS_READWRITE
            | PAGE_GRAPHICS_EXECUTE
            | PAGE_GRAPHICS_EXECUTE_READ
            | PAGE_GRAPHICS_EXECUTE_READWRITE;

        if protect & PAGE_GRAPHICS_COHERENT != 0 {
            return PoolClass::Coherent;
        }
        if protect & PAGE_WRITECOMBINE != 0 && (protect & ANY_GPU_ACCESS) != 0 {
            return PoolClass::WriteCombined;
        }
        if (protect & ANY_GPU_ACCESS) != 0 {
            return PoolClass::GpuPrimary;
        }
        if mem_type == 0x21 && (protect & (ANY_GPU_ACCESS | PAGE_GRAPHICS_NOACCESS)) == 0 {
            return PoolClass::CpuOnly;
        }
        PoolClass::Unknown
    }
}

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_STREAM_RETIRE"))
}

#[derive(Clone, Copy, Debug)]
struct PageEntry {
    class: PoolClass,
    #[allow(dead_code)]
    generation: u64,
    #[allow(dead_code)]
    alloc_id: u64,
}

#[derive(Default)]
struct Ledger {
    pages: HashMap<usize, PageEntry>,
    live_by_class: [u64; PoolClass::COUNT],
    peak_live_pages: u64,
    map_events: u64,
    unmap_events: u64,
}

static LEDGER: OnceLock<RwLock<Ledger>> = OnceLock::new();
static GENERATION: AtomicU64 = AtomicU64::new(1);
static NEXT_ALLOC_ID: AtomicU64 = AtomicU64::new(1);

fn ledger() -> &'static RwLock<Ledger> {
    LEDGER.get_or_init(|| RwLock::new(Ledger::default()))
}

static UNMAPPED_QUEUE: OnceLock<Mutex<VecDeque<(u64, u64)>>> = OnceLock::new();
#[derive(Default)]
struct DeferredQueue {
    queue: VecDeque<(u64, u64)>,
    seen: HashSet<(u64, u64)>,
}

static DEFERRED_QUEUE: OnceLock<Mutex<DeferredQueue>> = OnceLock::new();

const MAX_QUEUE_LEN: usize = 16_384;

fn unmapped_queue() -> &'static Mutex<VecDeque<(u64, u64)>> {
    UNMAPPED_QUEUE.get_or_init(|| Mutex::new(VecDeque::with_capacity(1024)))
}

fn deferred_queue() -> &'static Mutex<DeferredQueue> {
    DEFERRED_QUEUE.get_or_init(|| Mutex::new(DeferredQueue::default()))
}

pub(crate) static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub fn next_alloc_id() -> u64 {
    NEXT_ALLOC_ID.fetch_add(1, Ordering::Relaxed)
}

pub fn record_mapped(base: usize, len: usize, class: PoolClass, alloc_id: u64) {
    if enabled() {
        note_mapped(base, len, class, alloc_id);
    }
}

fn note_mapped(base: usize, len: usize, class: PoolClass, alloc_id: u64) {
    if base == 0 || len == 0 {
        return;
    }
    let first = base / STREAM_PAGE;
    let last = base.saturating_add(len).div_ceil(STREAM_PAGE);
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
    let mut g = ledger().write().unwrap_or_else(|e| e.into_inner());
    g.map_events += 1;
    for page in first..last {
        if let Some(prev) = g.pages.insert(page, PageEntry { class, generation, alloc_id }) {
            let idx = prev.class as usize;
            g.live_by_class[idx] = g.live_by_class[idx].saturating_sub(1);
        }
        g.live_by_class[class as usize] += 1;
    }
    let total = g.pages.len() as u64;
    if total > g.peak_live_pages {
        g.peak_live_pages = total;
    }
}

pub fn record_unmapped(base: usize, len: usize) {
    if enabled() {
        note_unmapped(base, len);
    }
}

fn note_unmapped(base: usize, len: usize) {
    if base == 0 || len == 0 {
        return;
    }
    let first = base / STREAM_PAGE;
    let last = base.saturating_add(len).div_ceil(STREAM_PAGE);
    let _gen = GENERATION.fetch_add(1, Ordering::Relaxed);
    {
        let mut g = ledger().write().unwrap_or_else(|e| e.into_inner());
        g.unmap_events += 1;
        for page in first..last {
            if let Some(prev) = g.pages.remove(&page) {
                let idx = prev.class as usize;
                g.live_by_class[idx] = g.live_by_class[idx].saturating_sub(1);
            }
        }
    }
    if !enabled() {
        return;
    }
    let from = (first * STREAM_PAGE) as u64;
    let to = (last * STREAM_PAGE) as u64;
    let mut q = unmapped_queue().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(back) = q.back_mut()
        && back.1 == from
        && to.saturating_sub(back.0) <= (64 << 20)
    {
        back.1 = to;
        return;
    }
    if q.len() >= MAX_QUEUE_LEN {
        q.pop_front();
    }
    q.push_back((from, to));
}

pub(crate) fn is_wholly_unmapped(addr: u64, bytes: u64) -> bool {
    let len = bytes.max(1) as usize;
    let base = addr as usize;
    let first = base / STREAM_PAGE;
    let last = base.saturating_add(len).div_ceil(STREAM_PAGE);
    let g = ledger().read().unwrap_or_else(|e| e.into_inner());
    if g.map_events == 0 {
        return false;
    }
    for page in first..last {
        if g.pages.contains_key(&page) {
            return false;
        }
    }
    true
}

pub(crate) fn drain_unmapped(max_ranges: usize) -> Vec<(u64, u64)> {
    let mut out = Vec::with_capacity(max_ranges.min(256));
    {
        let mut dq = deferred_queue().lock().unwrap_or_else(|e| e.into_inner());
        let take = dq.queue.len().min(max_ranges / 2);
        for _ in 0..take {
            if let Some((addr, bytes)) = dq.queue.pop_front() {
                dq.seen.remove(&(addr, bytes));
                out.push((addr, addr.saturating_add(bytes.max(1))));
            }
        }
    }
    {
        let mut uq = unmapped_queue().lock().unwrap_or_else(|e| e.into_inner());
        while out.len() < max_ranges {
            let Some(range) = uq.pop_front() else {
                break;
            };
            out.push(range);
        }
    }
    out
}

pub(crate) fn requeue_deferred(addr: u64, bytes: u64) {
    let mut dq = deferred_queue().lock().unwrap_or_else(|e| e.into_inner());
    if dq.queue.len() < MAX_QUEUE_LEN / 2 && dq.seen.insert((addr, bytes)) {
        dq.queue.push_back((addr, bytes));
    }
}

pub(crate) fn ledger_snapshot_mib() -> ([f64; PoolClass::COUNT], f64, u64, u64) {
    let g = ledger().read().unwrap_or_else(|e| e.into_inner());
    let to_mib = |pages: u64| (pages as f64 * STREAM_PAGE as f64) / (1024.0 * 1024.0);
    let mut by_class = [0.0; PoolClass::COUNT];
    for i in 0..PoolClass::COUNT {
        by_class[i] = to_mib(g.live_by_class[i]);
    }
    (by_class, to_mib(g.peak_live_pages), g.map_events, g.unmap_events)
}

pub(crate) fn log_summary_if_due() {
    static LAST_MS: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let prev = LAST_MS.load(Ordering::Relaxed);
    if now < prev + 5000
        || LAST_MS
            .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    let (by_class, peak_mib, maps, unmaps) = ledger_snapshot_mib();
    if maps == 0 && unmaps == 0 {
        return;
    }
    let retired = STATS[0].load(Ordering::Relaxed);
    let retired_mb = STATS[1].load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0);
    let deferred = STATS[2].load(Ordering::Relaxed);
    let partial = STATS[3].load(Ordering::Relaxed);
    let drain_us = STATS[4].load(Ordering::Relaxed);
    let ticks = STATS[5].load(Ordering::Relaxed).max(1);
    tracing::info!(
        "stream_retire (LEILA_STREAM_RETIRE={}): live MiB [gpu={:.1}, wc={:.1}, coherent={:.1}, cpu={:.1}, unknown={:.1}] peak={:.1} MiB (maps={maps}, unmaps={unmaps}); retired={retired} ({retired_mb:.1} MiB), deferred_in_flight={deferred}, partial_kept={partial}, avg_drain_us={:.1}",
        u8::from(enabled()),
        by_class[PoolClass::GpuPrimary as usize],
        by_class[PoolClass::WriteCombined as usize],
        by_class[PoolClass::Coherent as usize],
        by_class[PoolClass::CpuOnly as usize],
        by_class[PoolClass::Unknown as usize],
        peak_mib,
        drain_us as f64 / ticks as f64,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_observed_gdkx_pools() {
        assert_eq!(PoolClass::from_gdkx(0x21, 0x4), PoolClass::CpuOnly);
        assert_eq!(PoolClass::from_gdkx(0x03, 0x801), PoolClass::Unknown);
        assert_eq!(PoolClass::from_gdkx(0x183, 0x22004), PoolClass::Coherent);
        assert_eq!(PoolClass::from_gdkx(0x283, 0x2404), PoolClass::WriteCombined);
        assert_eq!(PoolClass::from_gdkx(0x23, 0x2004), PoolClass::GpuPrimary);
        assert_eq!(PoolClass::from_gdkx(0x27, 0x8404), PoolClass::WriteCombined);
        assert_eq!(PoolClass::from_gdkx(0x27, 0x1004), PoolClass::GpuPrimary);
        assert_eq!(PoolClass::from_gdkx(0x0, 0x4), PoolClass::Unknown);
    }

    #[test]
    fn partial_unmap_keeps_multi_page_resource_live() {
        let base = 0x5000_0000usize;
        let id = next_alloc_id();
        note_mapped(base, 3 * STREAM_PAGE, PoolClass::GpuPrimary, id);
        assert!(!is_wholly_unmapped(base as u64, (3 * STREAM_PAGE) as u64));

        note_unmapped(base, STREAM_PAGE);
        assert!(!is_wholly_unmapped(base as u64, (3 * STREAM_PAGE) as u64));
        assert!(is_wholly_unmapped(base as u64, STREAM_PAGE as u64));

        note_unmapped(base + STREAM_PAGE, 2 * STREAM_PAGE);
        assert!(is_wholly_unmapped(base as u64, (3 * STREAM_PAGE) as u64));
    }
}
