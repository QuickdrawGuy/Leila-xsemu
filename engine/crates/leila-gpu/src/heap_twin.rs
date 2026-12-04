use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

pub(crate) fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_HEAP_TWIN").is_some_and(|v| v == "1"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    pub(crate) total: usize,
    pub(crate) prefix: usize,
    pub(crate) kind: u32,
}

static LAYOUT: OnceLock<Layout> = OnceLock::new();

pub(crate) fn set_layout(layout: Layout) {
    let _ = LAYOUT.set(layout);
}

pub(crate) fn wanted() -> Option<Layout> {
    if !asked() {
        return None;
    }
    LAYOUT.get().copied()
}

struct Twin {
    start: usize,
    end: usize,
    mapped: usize,
    buffer: ID3D12Resource,
    gpu: u64,
    heap: ID3D12Heap,
    used: Vec<AtomicBool>,
    after: Mutex<Vec<u64>>,
}

unsafe impl Send for Twin {}
unsafe impl Sync for Twin {}

const CHUNK: usize = 2 << 20;
const PIECE: usize = 16;

static TWIN: OnceLock<Twin> = OnceLock::new();
static RANGE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

static STATS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

#[inline]
pub(crate) fn active() -> bool {
    RANGE[1].load(Relaxed) != 0
}

pub(crate) fn allocation_bytes() -> u64 {
    TWIN.get().map_or(0, |t| (t.end - t.start) as u64)
}

#[inline]
fn inside(start: u64, end: u64, at: u64, len: u64) -> bool {
    end != 0 && at >= start && at.checked_add(len).is_some_and(|e| e <= end)
}

#[inline]
fn of(at: u64, len: u64) -> Option<&'static Twin> {
    if !inside(RANGE[0].load(Relaxed), RANGE[1].load(Relaxed), at, len) {
        return None;
    }
    TWIN.get()
}

#[inline]
pub(crate) fn contains(at: u64, len: u64) -> bool {
    active() && inside(RANGE[0].load(Relaxed), RANGE[1].load(Relaxed), at, len)
}

pub(crate) fn start_of(at: u64) -> Option<u64> {
    contains(at, 1).then(|| RANGE[0].load(Relaxed))
}

pub(crate) fn heap_private(at: usize, len: usize) {
    let Some(layout) = wanted() else { return };
    if len <= layout.prefix {
        return;
    }
    if let Err(why) = make(at + layout.prefix, at + len) {
        tracing::warn!(why, "no twin of the title's graphics heap: its copies are made as for other memory (LEILA_HEAP_TWIN)");
    }
}

fn make(start: usize, end: usize) -> Result<(), String> {
    let host = crate::host::host().ok_or("no host device")?;
    if !host.mapped_card_memory() {
        return Err("the driver has no GPU upload heaps".into());
    }
    if !crate::watch::can_track(start, end, false) {
        return Err("the kernel does not watch its writes".into());
    }
    let len = end - start;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: len as u64,
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    unsafe { host.device.CreateHeap(&desc, &mut heap) }.map_err(|e| format!("no GPU upload heap of {} MB: {e}", len >> 20))?;
    let heap = heap.ok_or("no heap")?;
    let buffer = place_plain(&host.device, &heap, 0, len as u64).map_err(|e| format!("no buffer: {e}"))?;
    let mut data: *mut std::ffi::c_void = std::ptr::null_mut();
    let none = D3D12_RANGE { Begin: 0, End: 0 };
    unsafe { buffer.Map(0, Some(&none), Some(&mut data)) }.map_err(|e| format!("not mapped: {e}"))?;
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    crate::host::name(&buffer, || format!("twin of the title's graphics heap {start:#x}+{len:#x}"));
    let chunks = len.div_ceil(CHUNK);
    let twin = Twin {
        start,
        end,
        mapped: data as usize,
        buffer,
        gpu,
        heap,
        used: (0..chunks).map(|_| AtomicBool::new(false)).collect(),
        after: Mutex::new(vec![0; chunks]),
    };
    if TWIN.set(twin).is_err() {
        return Err("a twin is made already".into());
    }
    RANGE[0].store(start as u64, SeqCst);
    RANGE[1].store(end as u64, SeqCst);
    ahead();
    tracing::info!(
        start = format_args!("{start:#x}"),
        mb = len >> 20,
        gpu = format_args!("{gpu:#x}"),
        "the title's graphics heap: a twin in the card's memory, written by the CPU before submissions (LEILA_HEAP_TWIN)"
    );
    Ok(())
}

static SEQ: AtomicU64 = AtomicU64::new(0);
static SYNCED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn title_submits(lists: &[crate::object::This]) {
    if !active() {
        return;
    }
    let seq = SEQ.fetch_add(1, SeqCst) + 1;
    WAKE.1.notify_one();
    for &l in lists {
        if let Some(host) = crate::list::host_list_held(l) {
            host.twin_seq.store(seq, SeqCst);
        }
    }
}

pub(crate) fn stamp() -> u64 {
    if active() { SEQ.load(SeqCst) } else { 0 }
}

static OURS: AtomicBool = AtomicBool::new(false);

pub(crate) fn ours(at: usize, len: usize) {
    if active() && (len == usize::MAX || contains(at as u64, len as u64)) {
        OURS.store(true, SeqCst);
    }
}

pub(crate) fn needed(runs: &[&crate::host::HostList]) -> u64 {
    if !active() {
        return 0;
    }
    runs.iter().map(|r| r.twin_seq.load(SeqCst)).max().unwrap_or(0)
}

fn covered(ours: bool, needed: u64, synced: u64) -> bool {
    !ours && needed != 0 && synced >= needed
}

pub(crate) fn sync(needed: u64) {
    if !active() {
        return;
    }
    let ours = OURS.swap(false, SeqCst);
    if covered(ours, needed, SYNCED.load(SeqCst)) {
        STATS[5].fetch_add(1, Relaxed);
        return;
    }
    let started = std::time::Instant::now();
    let _one = SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if covered(ours, needed, SYNCED.load(SeqCst)) {
        STATS[7].fetch_add(1, Relaxed);
    } else {
        let most = if !ours && needed == 0 { None } else { Some(PIECE) };
        sync_all(true, most);
        STATS[0].fetch_add(1, Relaxed);
    }
    STATS[2].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
}

static SYNC_LOCK: Mutex<()> = Mutex::new(());
static WAKE: (Mutex<()>, std::sync::Condvar) = (Mutex::new(()), std::sync::Condvar::new());

fn sync_all(parallel: bool, most: Option<usize>) -> bool {
    let seq = SEQ.load(SeqCst);
    let Some(t) = TWIN.get() else { return true };
    let all = sync_one(t, parallel, most);
    if all {
        SYNCED.fetch_max(seq, SeqCst);
    }
    all
}

fn ahead() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("leila-heap-twin".into()).spawn(|| {
            loop {
                {
                    let mut g = WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
                    while SEQ.load(SeqCst) <= SYNCED.load(SeqCst) {
                        g = WAKE.1.wait_timeout(g, std::time::Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
                    }
                }
                let started = std::time::Instant::now();
                let all = {
                    let _one = SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    sync_all(false, serial_piece())
                };
                STATS[8].fetch_add(1, Relaxed);
                STATS[9].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
                if !all {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
        });
    });
}

fn chunk_span(start: usize, chunks: usize, at: usize, len: usize) -> (usize, usize) {
    let len = len.max(1);
    let first = (at - start) / CHUNK;
    let last = ((at + len - 1 - start) / CHUNK).min(chunks - 1);
    (first, last)
}

pub(crate) fn note_used(at: u64, len: u64) {
    let Some(t) = of(at, len.max(1)) else { return };
    let (first, last) = chunk_span(t.start, t.used.len(), at as usize, len as usize);
    for used in &t.used[first..=last] {
        used.store(true, SeqCst);
    }
}

fn pieces(n: usize, used: impl Fn(usize) -> bool, most: Option<usize>) -> Vec<(usize, usize)> {
    let mut pieces = Vec::new();
    let mut c = 0;
    while c < n {
        if !used(c) {
            c += 1;
            continue;
        }
        let first = c;
        while c < n && most.is_none_or(|m| c - first < m) && used(c) {
            c += 1;
        }
        pieces.push((first, c));
    }
    pieces
}

fn advance(after: &mut [u64], pieces: &[(usize, usize)], done: &[u64]) -> bool {
    let mut all = true;
    for (&(first, end), &now) in pieces.iter().zip(done) {
        match now {
            0 => all = false,
            now => after[first..end].iter_mut().for_each(|a| *a = now),
        }
    }
    all
}

fn serial_piece() -> Option<usize> {
    static PIECE_CHUNKS: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *PIECE_CHUNKS.get_or_init(|| {
        let n = std::env::var("LEILA_TWIN_AHEAD_PIECE").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|&n| n > 0);
        if let Some(n) = n {
            tracing::info!(chunks = n, "the heap twin's write-watch askings cut at {n} chunks of 2 MiB (LEILA_TWIN_AHEAD_PIECE)");
        }
        n
    })
}

fn sync_one(t: &Twin, parallel: bool, most: Option<usize>) -> bool {
    let mut after = t.after.lock().unwrap_or_else(|e| e.into_inner());
    let joined = parallel && most.is_none() && can_join(&after);
    let most = if parallel && !joined { Some(PIECE) } else { most };
    let pieces = pieces(t.used.len(), |c| t.used[c].load(SeqCst), most);
    let done: Vec<AtomicU64> = pieces.iter().map(|_| AtomicU64::new(0)).collect();
    let seen: &[u64] = &after;
    let one = |k: usize| {
        let (first, end) = pieces[k];
        let since = seen[first..end].iter().copied().min().unwrap_or(0);
        let (from, to) = (t.start + first * CHUNK, (t.start + end * CHUNK).min(t.end));
        if let Some(now) = sync_run(t, from, to, since) {
            let now = if joined { now.max(since) } else { now };
            done[k].store(now, SeqCst);
        }
    };
    if parallel && pieces.len() > 1 {
        crate::land::each_view(false, pieces.len(), &one);
    } else {
        (0..pieces.len()).for_each(one);
    }
    let done: Vec<u64> = done.iter().map(|d| d.load(SeqCst)).collect();
    let all = advance(&mut after, &pieces, &done);
    if joined && !all {
        drop(after);
        return sync_one(t, parallel, Some(PIECE));
    }
    all
}

fn can_join(after: &[u64]) -> bool {
    after.len() > PIECE && after.windows(2).all(|pair| pair[0] == pair[1])
}

fn copy_runs(pages: &[usize], parts: &[u16], from: usize, to: usize) -> Vec<(usize, usize)> {
    let page = crate::watch::PAGE;
    let part = page / 16;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (&p, &mask) in pages.iter().zip(parts) {
        for k in (0..16).filter(|k| mask >> k & 1 != 0) {
            let at = p * page + k * part;
            match runs.last_mut() {
                Some((_, e)) if *e == at => *e = at + part,
                _ => runs.push((at, at + part)),
            }
        }
    }
    runs.into_iter()
        .map(|(a, b)| (a.max(from), b.min(to)))
        .filter(|(a, b)| b > a)
        .collect()
}

fn sync_run(t: &Twin, from: usize, to: usize, since: u64) -> Option<u64> {
    let asking = std::time::Instant::now();
    let Some((now, pages)) = crate::watch::writes_after(from, to, false, since) else {
        STATS[3].fetch_add(1, Relaxed);
        return None;
    };
    let parts = crate::watch::parts_written(&pages.iter().map(|&(p, _)| (p, since)).collect::<Vec<_>>());
    STATS[4].fetch_add(asking.elapsed().as_micros() as u64, Relaxed);
    let pages: Vec<usize> = pages.iter().map(|&(p, _)| p).collect();
    let mut copied = 0u64;
    for (a, b) in copy_runs(&pages, &parts, from, to) {
        unsafe { std::ptr::copy_nonoverlapping(a as *const u8, (t.mapped + (a - t.start)) as *mut u8, b - a) };
        copied += ((b - a) / 4096) as u64;
    }
    STATS[1].fetch_add(copied, Relaxed);
    Some(now)
}

pub(crate) fn wrote_through(at: usize, len: usize) {
    let Some(t) = of(at as u64, len as u64) else { return };
    unsafe { std::ptr::copy_nonoverlapping(at as *const u8, (t.mapped + (at - t.start)) as *mut u8, len) };
}

pub(crate) fn cbv_align_level() -> u32 {
    static LEVEL: OnceLock<u32> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        let asked: u32 = std::env::var("LEILA_CBV_ALIGN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        if asked > 0 && !self::asked() {
            tracing::warn!(asked, "LEILA_CBV_ALIGN needs LEILA_HEAP_TWIN=1: left off");
            return 0;
        }
        let heap_too = std::env::var("LEILA_CBV_ALIGN_HEAP").is_ok_and(|v| v.trim() == "1");
        level_allowed(asked, heap_too)
    })
}

fn level_allowed(asked: u32, heap_too: bool) -> u32 {
    let level = asked.min(2);
    if level == 2 && !heap_too {
        tracing::warn!(
            "LEILA_CBV_ALIGN=2 runs at 1: at 2 the title's material heap runs out in long play and the title writes outside it (LEILA_CBV_ALIGN_HEAP=1 to test it anyway)"
        );
        return 1;
    }
    level
}

#[cfg(test)]
mod level_tests {
    #[test]
    fn level_two_needs_the_heap_switch() {
        assert_eq!(super::level_allowed(0, false), 0);
        assert_eq!(super::level_allowed(1, false), 1);
        assert_eq!(super::level_allowed(2, false), 1);
        assert_eq!(super::level_allowed(2, true), 2);
        assert_eq!(super::level_allowed(9, true), 2);
    }
}

#[inline]
pub(crate) fn cbv_direct() -> bool {
    active() && cbv_align_level() > 0 && !crate::port_cbv::on()
}

pub(crate) fn constants_at(address: u64, bytes: u64) -> Option<(ID3D12Resource, u64)> {
    let t = of(address, bytes)?;
    note_used(address, bytes);
    Some((t.buffer.clone(), t.gpu + (address - t.start as u64)))
}

pub(crate) fn log(frames: f64) {
    if !active() {
        return;
    }
    let s = STATS.each_ref().map(|s| s.swap(0, Relaxed) as f64 / frames);
    tracing::info!(
        "the twin of the title's graphics heap (LEILA_HEAP_TWIN=1), per frame: {:.1} syncs ({:.1} left out, covered), {:.0} parts of 4 KiB copied ({:.1} MB), {:.2} ms ({:.2} asking the write watch); {:.1} askings the kernel could not answer; {:.1} found covered once waited for; ahead: {:.1} syncs, {:.2} ms",
        s[0],
        s[5],
        s[1],
        s[1] * 4096.0 / (1 << 20) as f64,
        s[2] / 1000.0,
        s[4] / 1000.0,
        s[3],
        s[7],
        s[8],
        s[9] / 1000.0,
    );
}

fn place_plain(device: &ID3D12Device, heap: &ID3D12Heap, offset: u64, size: u64) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut placed: Option<ID3D12Resource> = None;
    unsafe { device.CreatePlacedResource(heap, offset, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut placed)? };
    placed.ok_or_else(windows::core::Error::empty)
}

pub(crate) fn place(device: &ID3D12Device, at: u64, end: u64, start: u64) -> windows::core::Result<crate::inplace::Placed> {
    let t = of(at, end - at).ok_or_else(windows::core::Error::empty)?;
    note_used(at, end - at);
    let buffer = place_plain(device, &t.heap, at - t.start as u64, end - at)?;
    let gpu = unsafe { buffer.GetGPUVirtualAddress() } + (start - at);
    Ok(crate::inplace::Placed {
        buffer, heap: t.heap.clone(), backing: crate::inplace::PlacementBacking::HeapTwin,
        gpu, bias: start - at, keep: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joining_a_large_range_requires_one_prior_epoch() {
        assert!(!can_join(&[41; PIECE]));
        let mut epochs = [41; PIECE + 1];
        assert!(can_join(&epochs));
        epochs[PIECE] = 42;
        assert!(!can_join(&epochs));
        epochs[PIECE] = 0;
        assert!(!can_join(&epochs));
    }

    #[test]
    fn off_unless_asked_and_known() {
        assert!(!active());
        assert!(!contains(0x1000_0000, 0x100));
        assert_eq!(start_of(0x1000_0000), None);
        assert_eq!(stamp(), 0);
        assert_eq!(needed(&[]), 0);
        assert!(!cbv_direct());
        assert_eq!(constants_at(0x1000_0000, 256).map(|(_, gpu)| gpu), None);
    }

    #[test]
    fn ranges_inside() {
        assert!(inside(0x1000, 0x3000, 0x1000, 0x2000));
        assert!(inside(0x1000, 0x3000, 0x2fff, 1));
        assert!(!inside(0x1000, 0x3000, 0x2fff, 2));
        assert!(!inside(0x1000, 0x3000, 0xfff, 1));
        assert!(!inside(0, 0, 0, 0));
        assert!(!inside(0x1000, u64::MAX, u64::MAX - 1, 4));
    }

    #[test]
    fn chunks_of_a_range() {
        let start = 0x1000_0000;
        assert_eq!(chunk_span(start, 8, start, 0), (0, 0));
        assert_eq!(chunk_span(start, 8, start, CHUNK), (0, 0));
        assert_eq!(chunk_span(start, 8, start, CHUNK + 1), (0, 1));
        assert_eq!(chunk_span(start, 8, start + CHUNK - 1, 2), (0, 1));
        assert_eq!(chunk_span(start, 2, start + CHUNK, 4 * CHUNK), (1, 1));
    }

    #[test]
    fn runs_of_used_chunks() {
        let used = [false, true, true, true, false, true, false, false, true, true];
        let at = |c: usize| used[c];
        assert_eq!(pieces(used.len(), at, None), vec![(1, 4), (5, 6), (8, 10)]);
        assert_eq!(pieces(used.len(), at, Some(2)), vec![(1, 3), (3, 4), (5, 6), (8, 10)]);
        assert!(pieces(4, |_| false, None).is_empty());
        assert_eq!(pieces(3, |_| true, Some(1)), vec![(0, 1), (1, 2), (2, 3)]);
    }

    #[test]
    fn askings_advance_only_where_answered() {
        let mut after = vec![3; 6];
        assert!(!advance(&mut after, &[(0, 2), (3, 5)], &[9, 0]));
        assert_eq!(after, vec![9, 9, 3, 3, 3, 3]);
        assert!(advance(&mut after, &[(2, 6)], &[11]));
        assert_eq!(after, vec![9, 9, 11, 11, 11, 11]);
    }

    #[test]
    fn written_parts_become_joined_copies() {
        let page = crate::watch::PAGE;
        let part = page / 16;
        let runs = copy_runs(&[2, 3], &[0b1000_0000_0000_0011, 1], 0, usize::MAX);
        assert_eq!(runs, vec![(2 * page, 2 * page + 2 * part), (2 * page + 15 * part, 3 * page + part)]);
        let runs = copy_runs(&[2], &[u16::MAX], 2 * page + part / 2, 2 * page + part);
        assert_eq!(runs, vec![(2 * page + part / 2, 2 * page + part)]);
        assert!(copy_runs(&[2], &[1], 3 * page, 4 * page).is_empty());
        assert!(copy_runs(&[2], &[0], 0, usize::MAX).is_empty());
    }

    #[test]
    fn a_sync_is_left_out_only_when_covered() {
        assert!(covered(false, 5, 5));
        assert!(covered(false, 5, 7));
        assert!(!covered(false, 5, 4));
        assert!(!covered(true, 5, 9));
        assert!(!covered(false, 0, 9));
    }
}
