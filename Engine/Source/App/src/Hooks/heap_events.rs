use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};

use leila_game::hooks::{FrameHeapGlobals, Function, HeapEvents, ViewItems};
use leila_hle::heapfeed::{self, Event};

static TABLE: OnceLock<(HeapEvents, usize)> = OnceLock::new();

thread_local! {
    static CARD_RANGES: RefCell<Vec<(usize, usize)>> = RefCell::new(Vec::with_capacity(3));
}

static ORIGINALS: [AtomicUsize; 24] = [const { AtomicUsize::new(0) }; 24];
const WRITEBACK: usize = 0;
const FLIP: usize = 1;
const ENQUEUE_LISTS: usize = 2;
const ENQUEUE_BATCH: usize = 3;
const KICK: usize = 4;
const KICK_ASYNC: usize = 5;
const END_PHASE_SUBMIT: usize = 6;
const MATERIAL_CREATE: usize = 7;
const MATERIAL_SET_PARAM: usize = 8;
const MATERIAL_SET_TEXTURE: usize = 9;
const MATERIAL_REBUILD_TEXTURES: usize = 10;
const MATERIAL_BIND: usize = 11;
const RECORD_REBUILD: usize = 12;
const DRAWPACKET_BUILD: usize = 13;
const DISCARD_BATCH: usize = 14;
const VIEW_FINISH: usize = 15;
const MATERIAL_COPY_PARAM: usize = 16;
#[cfg(feature = "diagnostics")]
const HIT_RECORD: usize = 17;
const PAGE_TAKE: usize = 18;
const COMPUTE_PAGE_TAKE: usize = 19;
const CONTEXT_CLOSE: usize = 20;
const CONTEXT_CLOSE_LIST: usize = 21;
const COMPUTE_CLOSE: usize = 22;
const COMPUTE_CLOSE_LIST: usize = 23;

unsafe fn original<F: Copy>(row: usize) -> F {
    let at = ORIGINALS[row].load(Ordering::Acquire);
    unsafe { std::mem::transmute_copy(&at) }
}

unsafe fn load<T: Copy>(address: usize) -> T {
    unsafe { (address as *const T).read_unaligned() }
}

unsafe fn global<T: Copy>(address: usize) -> T {
    unsafe { (address as *const T).read_volatile() }
}

static SEEN: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const WALK_STOPPED: usize = 0;
const OUTSIDE: usize = 1;
const STALE_MARK: usize = 2;
const KICK_BELOW_TRIM: usize = 3;
const END_PHASE_BELOW_TRIM: usize = 4;
const ASYNC_KICK_ALLOCATED: usize = 5;
const BIND_WHILE_SETTING: usize = 6;
const BIND_WAITED: usize = 7;
const JOB_LATE: usize = 8;

fn late_jobs_end_nothing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_LATE_JOB");
        if on {
            tracing::info!("heap events: a write-back job that came after the flip ends no range (LEILA_LATE_JOB=1)");
        }
        on
    })
}

fn seen(what: usize, n: u64) {
    SEEN[what].fetch_add(n, Ordering::Relaxed);
}

const FLIPS_PER_LINE: u64 = 300;
static FLIPS: AtomicU64 = AtomicU64::new(0);

const WALK_GUARD: usize = 1 << 16;

struct Pool {
    base: usize,
    page: usize,
    marks: Box<[AtomicUsize]>,
    lows: Box<[AtomicUsize]>,
}

impl Pool {
    fn mark(&self, memory: usize) -> Option<&AtomicUsize> {
        self.marks.get(self.index(memory)?)
    }

    fn low(&self, memory: usize) -> Option<&AtomicUsize> {
        self.lows.get(self.index(memory)?)
    }

    fn index(&self, memory: usize) -> Option<usize> {
        let offset = memory.wrapping_sub(self.base);
        (offset % self.page == 0).then_some(offset / self.page)
    }
}

struct Marks {
    heaps: Mutex<[(usize, usize, u64); 3]>,
    pool: OnceLock<Pool>,
}

static MARKS: Marks = Marks { heaps: Mutex::new([(0, 0, 0); 3]), pool: OnceLock::new() };

impl Marks {
    fn job_wrote(&self, i: usize, base: usize, end: usize, built: u64) {
        self.heaps.lock().unwrap_or_else(PoisonError::into_inner)[i] = (base, end, built);
    }

    fn job_end(&self, i: usize, base: usize, built: u64, strict: bool) -> Option<usize> {
        let (of, end, at) = std::mem::take(&mut self.heaps.lock().unwrap_or_else(PoisonError::into_inner)[i]);
        if of != base || base == 0 {
            return None;
        }
        if at != built {
            seen(JOB_LATE, 1);
            if strict {
                return None;
            }
        }
        Some(end)
    }

    fn pool(&self, t: &HeapEvents, image: usize) -> Option<&Pool> {
        if let Some(pool) = self.pool.get() {
            return Some(pool);
        }
        let tp = &t.transient;
        let (base, page, count) = unsafe {
            (
                global::<usize>(image + tp.pool_base),
                global::<u32>(image + tp.page_size) as usize,
                global::<u32>(image + tp.page_count) as usize,
            )
        };
        if base == 0 || page == 0 || count == 0 {
            return None;
        }
        let none = || (0..count).map(|_| AtomicUsize::new(0)).collect();
        let _ = self.pool.set(Pool { base, page, marks: none(), lows: none() });
        self.pool.get()
    }
}

extern "system" fn written_back(address: usize, len: usize) -> u64 {
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { original(WRITEBACK) };
    if !heapfeed::on() {
        return original(address, len);
    }
    if let Some((t, image)) = TABLE.get() {
        let f = &t.frame_heaps;
        if len > 0 {
            if heapfeed::frame_heaps_in_place() && unsafe { in_frame_heap(f, *image, address, len) } {
                heapfeed::frame_heap_written(address, len);
            } else {
                heapfeed::written(address, len, Event::WriteBack);
            }
        }
        for (i, &heap) in f.written_back.iter().enumerate() {
            let base: usize = unsafe { global(image + f.base + size_of::<u64>() * heap) };
            if base != 0 && base == address {
                let built: u64 = unsafe { global(image + f.frame_count) };
                MARKS.job_wrote(i, base, address + len, built);
            }
        }
    }
    original(address, len)
}

unsafe fn in_frame_heap(f: &FrameHeapGlobals, image: usize, address: usize, len: usize) -> bool {
    f.written_back.iter().any(|&heap| {
        let (base, size) = unsafe {
            (
                global::<usize>(image + f.base + size_of::<u64>() * heap),
                global::<u32>(image + f.sizes + size_of::<u32>() * heap) as usize,
            )
        };
        inside(base, size, address, len)
    })
}

fn inside(base: usize, size: usize, address: usize, len: usize) -> bool {
    base != 0 && address >= base && address.saturating_add(len) <= base + size
}

fn next_buffer(buffers: &[usize], current: usize) -> Option<usize> {
    let live = buffers.iter().position(|&b| b == 0).unwrap_or(buffers.len());
    let at = buffers[..live].iter().position(|&b| b == current)?;
    Some(buffers[(at + 1) % live])
}

unsafe fn frame_buffers(f: &FrameHeapGlobals, image: usize) -> [(usize, usize, usize); 3] {
    f.written_back.map(|heap| {
        unsafe {
            let base: usize = global(image + f.base + size_of::<u64>() * heap);
            let size = global::<u32>(image + f.sizes + size_of::<u32>() * heap) as usize;
            let count = (global::<u32>(image + f.counts + size_of::<u32>() * heap) as usize).min(f.buffer_slots);
            let ring: Vec<usize> = (0..count)
                .map(|slot| global(image + f.buffers + f.buffer_stride * heap + size_of::<u64>() * slot))
                .collect();
            (base, next_buffer(&ring, base).unwrap_or(0), size)
        }
    })
}

unsafe fn flip_when_read(f: &FrameHeapGlobals, image: usize, original: extern "system" fn() -> u64) -> u64 {
    let before = unsafe { frame_buffers(f, image) };
    for &(_, next, size) in before.iter().filter(|b| b.1 != 0) {
        heapfeed::frame_heap_reused(next, next + size);
    }
    let result = original();
    let after = unsafe { frame_buffers(f, image) };
    for (&(_, next, _), &(base, _, size)) in before.iter().zip(&after) {
        if base != 0 && base != next {
            heapfeed::frame_heap_reused(base, base + size);
        }
    }
    result
}

extern "system" fn flipping() -> u64 {
    let original: extern "system" fn() -> u64 = unsafe { original(FLIP) };
    leila_hle::reflex::frame_built();
    if !heapfeed::on() {
        return original();
    }
    if let Some((t, image)) = TABLE.get() {
        unsafe { flip_ranges(t, *image) };
        let flips = FLIPS.fetch_add(1, Ordering::Relaxed) + 1;
        if flips % FLIPS_PER_LINE == 0 {
            print_seen();
        }
        if heapfeed::any_lent() {
            return unsafe { flip_when_read(&t.frame_heaps, *image, original) };
        }
    }
    original()
}

#[cfg(feature = "diagnostics")]
const FRAME_HEAP_BUFFERS: [[&str; 3]; 6] = [
    ["frame heap 0, buffer 0", "frame heap 0, buffer 1", "frame heap 0, buffer 2"],
    ["frame heap 1, buffer 0", "frame heap 1, buffer 1", "frame heap 1, buffer 2"],
    ["frame heap 2, buffer 0", "frame heap 2, buffer 1", "frame heap 2, buffer 2"],
    ["frame heap 3, buffer 0", "frame heap 3, buffer 1", "frame heap 3, buffer 2"],
    ["frame heap 4, buffer 0", "frame heap 4, buffer 1", "frame heap 4, buffer 2"],
    ["frame heap 5, buffer 0", "frame heap 5, buffer 1", "frame heap 5, buffer 2"],
];

#[inline]
fn push_card_range(cards: &mut Vec<(usize, usize)>, buffer: usize, size: usize) {
    if buffer != 0 && size != 0 {
        cards.push((buffer, buffer + size));
    }
}

unsafe fn flip_ranges(t: &HeapEvents, image: usize) {
    let f = &t.frame_heaps;
    let built: u64 = unsafe { global(image + f.frame_count) };
    for (i, &heap) in f.written_back.iter().enumerate() {
        let (base, state) = unsafe {
            (
                global::<usize>(image + f.base + size_of::<u64>() * heap),
                global::<u64>(image + f.state + size_of::<u64>() * heap),
            )
        };
        let start = MARKS.job_end(i, base, built, late_jobs_end_nothing()).unwrap_or(base);
        let end = base + (state as u32) as usize;
        if base != 0 && end > start {
            heapfeed::written(start, end - start, Event::Flip);
        }
    }
    CARD_RANGES.with(|scratch| {
        let mut cards = scratch.borrow_mut();
        cards.clear();
        for &heap in &f.cards {
            unsafe {
                let count = (global::<u32>(image + f.counts + size_of::<u32>() * heap) as usize)
                    .min(f.buffer_slots);
                let size = global::<u32>(image + f.sizes + size_of::<u32>() * heap) as usize;
                for slot in 0..count {
                    let buffer: usize = global(
                        image + f.buffers + f.buffer_stride * heap + size_of::<u64>() * slot,
                    );
                    push_card_range(&mut cards, buffer, size);
                }
            }
        }
        heapfeed::cards_own(&cards);
    });
    #[cfg(feature = "diagnostics")]
    {
        let mut parts = Vec::with_capacity(FRAME_HEAP_BUFFERS.len() * f.buffer_slots + 1);
        for (heap, names) in FRAME_HEAP_BUFFERS.iter().enumerate().skip(1) {
            unsafe {
                let count = (global::<u32>(image + f.counts + size_of::<u32>() * heap) as usize)
                    .min(f.buffer_slots);
                let size = global::<u32>(image + f.sizes + size_of::<u32>() * heap) as usize;
                for (slot, &name) in names.iter().enumerate().take(count) {
                    let buffer: usize = global(
                        image + f.buffers + f.buffer_stride * heap + size_of::<u64>() * slot,
                    );
                    if buffer != 0 && size != 0 {
                        parts.push(heapfeed::Region {
                            name,
                            from: buffer,
                            to: buffer + size,
                        });
                    }
                }
            }
        }
        let (pool, bytes) = unsafe {
            (
                global::<usize>(image + f.gpupool),
                global::<u64>(image + f.gpupool_size) as usize,
            )
        };
        if pool != 0 && bytes != 0 {
            parts.push(heapfeed::Region {
                name: "the gpupool region",
                from: pool,
                to: pool + bytes,
            });
        }
        heapfeed::regions(&parts);
    }
    let tp = &t.transient;
    let (pool, bytes) = unsafe { (global::<usize>(image + tp.pool_base), global::<u64>(image + tp.pool_size) as usize) };
    heapfeed::transient_pool((pool, pool + bytes));
    let (pools, bytes) = unsafe { (global::<usize>(image + f.gpupool), global::<u64>(image + f.gpupool_size) as usize) };
    heapfeed::steady_region((pools, pools + bytes));
    heapfeed::flipped();
}

fn print_seen() {
    let n = |i: usize| SEEN[i].load(Ordering::Relaxed);
    tracing::debug!(
        "heap events: since the start: page walks stopped at the pool's length {}, pages or cursors outside the \
         pool {}, marks of a page's earlier lifetime {}; bytes below the trimmed cursor at the nested enqueue: \
         kicks {}, ends of phase {}; transient bytes allocated inside an async kick {}; material binds ended while a \
         material setter ran {}, waiting for a setter of the bound material {}; \
         heaps written back by a job of the frame before {}",
        n(WALK_STOPPED),
        n(OUTSIDE),
        n(STALE_MARK),
        n(KICK_BELOW_TRIM),
        n(END_PHASE_BELOW_TRIM),
        n(ASYNC_KICK_ALLOCATED),
        n(BIND_WHILE_SETTING),
        n(BIND_WAITED),
        n(JOB_LATE),
    );
}

unsafe fn walk_freed(t: &HeapEvents, image: usize, batch: usize, each: impl FnMut(Option<&Pool>, usize, usize)) {
    let tp = &t.transient;
    unsafe { walk_pages(t, image, batch, tp.entry_freed_at, tp.page_next_at, each) };
}

unsafe fn walk_pages(
    t: &HeapEvents,
    image: usize,
    batch: usize,
    head_at: usize,
    next_at: usize,
    mut each: impl FnMut(Option<&Pool>, usize, usize),
) {
    let tp = &t.transient;
    let pool = MARKS.pool(t, image);
    let page = pool.map_or_else(|| unsafe { global::<u32>(image + tp.page_size) } as usize, |p| p.page);
    if batch == 0 || page == 0 {
        return;
    }
    let most = pool.map_or(WALK_GUARD, |p| p.marks.len());
    let (mut entries, mut pages) = (0, 0);
    unsafe {
        let mut entry: usize = load(batch + tp.batch_entries_at);
        while entry != 0 {
            entries += 1;
            if entries > WALK_GUARD {
                seen(WALK_STOPPED, 1);
                return;
            }
            let mut record: usize = load(entry + head_at);
            while record != 0 {
                pages += 1;
                if pages > most {
                    seen(WALK_STOPPED, 1);
                    return;
                }
                each(pool, load(record + tp.page_memory_at), page);
                record = load(record + next_at);
            }
            entry = load(entry + tp.entry_next_at);
        }
    }
}

unsafe fn release_freed(t: &HeapEvents, image: usize, batch: usize) {
    unsafe { walk_freed(t, image, batch, release_page) };
}

#[derive(Clone, Copy, Default)]
struct Held {
    kept: usize,
    left: Option<(usize, usize)>,
}

static LAST_KEPT: Mutex<BTreeMap<usize, (usize, usize)>> = Mutex::new(BTreeMap::new());

unsafe fn enqueue_pages(t: &HeapEvents, image: usize, batch: usize, held: Held) {
    let tp = &t.transient;
    let mut freed = Vec::new();
    let low = |memory| MARKS.pool(t, image).and_then(|p| p.low(memory)).map_or(0, |low| low.load(Ordering::Acquire));
    unsafe {
        walk_freed(t, image, batch, |pool, memory, page| {
            freed.push(memory);
            release_page(pool, memory, page);
        });
        walk_pages(t, image, batch, tp.entry_taken_at, tp.page_next_taken_at, |_, memory, page| {
            if memory != 0 && memory != held.kept && !freed.contains(&memory) {
                heapfeed::page_written_from(memory, page, Event::TransientRetired, low(memory));
            }
        });
    }
    if let Some((memory, cursor)) = held.left
        && cursor > memory
        && let Some(mark) = MARKS.pool(t, image).and_then(|p| p.mark(memory))
        && mark.load(Ordering::Acquire) == cursor
    {
        heapfeed::page_written_from(memory, cursor - memory, Event::TransientRetired, low(memory));
    }
}

fn release_page(pool: Option<&Pool>, memory: usize, page: usize) {
    if memory == 0 {
        seen(OUTSIDE, 1);
        return;
    }
    let end = memory + page;
    let mark = match pool.and_then(|p| p.mark(memory)) {
        Some(mark) => mark.swap(0, Ordering::AcqRel),
        None => {
            seen(OUTSIDE, 1);
            0
        }
    };
    let top = match mark {
        0 => end,
        m if (memory..=end).contains(&m) => m,
        _ => {
            seen(STALE_MARK, 1);
            end
        }
    };
    let low = pool.and_then(|p| p.low(memory)).map_or(0, |low| low.swap(0, Ordering::AcqRel));
    if top > memory {
        heapfeed::page_written_from(memory, top - memory, Event::TransientRelease, low);
    }
}

#[derive(Clone, Copy)]
struct PageState {
    record: usize,
    memory: usize,
    cursor: usize,
    left: usize,
}

unsafe fn page_state(t: &HeapEvents, cmdbuf: usize) -> PageState {
    let tp = &t.transient;
    unsafe {
        let record: usize = load(cmdbuf + tp.page_at);
        PageState {
            record,
            memory: if record == 0 { 0 } else { load(record + tp.page_memory_at) },
            cursor: load(cmdbuf + tp.cursor_at),
            left: load::<u32>(cmdbuf + tp.left_at) as usize,
        }
    }
}

fn trimmed(t: &HeapEvents, state: PageState) -> usize {
    state.cursor - (state.cursor % t.transient.trim).min(state.left)
}

unsafe fn kept(t: &HeapEvents, image: usize, cmdbuf: usize) -> Option<PageState> {
    let state = unsafe { page_state(t, cmdbuf) };
    if state.record == 0 {
        return None;
    }
    let pool = MARKS.pool(t, image)?;
    let end = state.memory + pool.page;
    if state.memory == 0 || !(state.memory..=end).contains(&state.cursor) {
        seen(OUTSIDE, 1);
        return None;
    }
    let previous = match pool.mark(state.memory) {
        Some(mark) => mark.swap(state.cursor, Ordering::AcqRel),
        None => {
            seen(OUTSIDE, 1);
            0
        }
    };
    let top = match previous {
        0 => end,
        m if (state.cursor..=end).contains(&m) => m,
        _ => {
            seen(STALE_MARK, 1);
            end
        }
    };
    if top > state.cursor {
        heapfeed::page_written(state.cursor, top - state.cursor, Event::TransientKick);
    }
    Some(state)
}

#[derive(Clone, Copy)]
struct Keeping {
    cmdbuf: usize,
    entry: PageState,
    below_trim: usize,
}

thread_local! {
    static KEEPING: Cell<Option<Keeping>> = const { Cell::new(None) };
}

struct KeepNote(Option<Keeping>);

impl KeepNote {
    fn new(keeping: Keeping) -> Self {
        KeepNote(KEEPING.replace(Some(keeping)))
    }
}

impl Drop for KeepNote {
    fn drop(&mut self) {
        KEEPING.set(self.0);
    }
}

unsafe fn keep_note(t: &HeapEvents, cmdbuf: usize, below_trim: usize) -> KeepNote {
    KeepNote::new(Keeping { cmdbuf, entry: unsafe { page_state(t, cmdbuf) }, below_trim })
}

unsafe fn kept_at_enqueue(t: &HeapEvents, image: usize, keeping: Keeping) -> Held {
    let now = unsafe { kept(t, image, keeping.cmdbuf) };
    let mut last = LAST_KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(now) = now else {
        last.remove(&keeping.cmdbuf);
        return Held::default();
    };
    let before = last.insert(keeping.cmdbuf, (now.memory, now.cursor));
    drop(last);
    if now.record == keeping.entry.record {
        let expected = trimmed(t, keeping.entry);
        if now.cursor < expected {
            seen(keeping.below_trim, (expected - now.cursor) as u64);
        }
    }
    Held { kept: now.memory, left: before.filter(|b| b.0 != now.memory) }
}

extern "system" fn enqueueing_lists(batch: usize, b: usize, c: usize) -> u64 {
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(ENQUEUE_LISTS) };
    if !heapfeed::on() {
        return original(batch, b, c);
    }
    if let Some((t, image)) = TABLE.get() {
        let held = KEEPING.take().map_or_else(Held::default, |keeping| unsafe { kept_at_enqueue(t, *image, keeping) });
        heapfeed::batched(|| unsafe { enqueue_pages(t, *image, batch, held) });
    }
    original(batch, b, c)
}

extern "system" fn enqueueing_batch(queue: usize, batch: usize, c: usize) -> u64 {
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(ENQUEUE_BATCH) };
    if !heapfeed::on() {
        return original(queue, batch, c);
    }
    if let Some((t, image)) = TABLE.get() {
        heapfeed::batched(|| unsafe { release_freed(t, *image, batch) });
    }
    original(queue, batch, c)
}

extern "system" fn discarding(queue: usize, batch: usize) -> u64 {
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { original(DISCARD_BATCH) };
    if !heapfeed::on() {
        return original(queue, batch);
    }
    if let Some((t, image)) = TABLE.get() {
        unsafe {
            walk_freed(t, *image, batch, |pool, memory, _| {
                if let Some(mark) = pool.and_then(|p| p.mark(memory)) {
                    mark.store(0, Ordering::Release);
                }
                if let Some(low) = pool.and_then(|p| p.low(memory)) {
                    low.store(0, Ordering::Release);
                }
            })
        };
    }
    original(queue, batch)
}

unsafe fn left(t: &HeapEvents, image: usize, cmdbuf: usize) {
    let state = unsafe { page_state(t, cmdbuf) };
    let Some(pool) = MARKS.pool(t, image).filter(|_| state.record != 0) else { return };
    if let Some(low) = pool.low(state.memory) {
        let inside = (state.memory..=state.memory + pool.page).contains(&state.cursor);
        low.store(if inside { state.cursor } else { 0 }, Ordering::Release);
    }
}

fn page_taken(row: usize, cmdbuf_at: impl FnOnce(&HeapEvents) -> usize, ctx: usize, memory: usize, bytes: usize) -> usize {
    let original: extern "system" fn(usize, usize, usize) -> usize = unsafe { original(row) };
    let Some((t, image)) = TABLE.get() else { return original(ctx, memory, bytes) };
    unsafe { left(t, *image, ctx + cmdbuf_at(t)) };
    let record = original(ctx, memory, bytes);
    if record != 0
        && let Some(pool) = MARKS.pool(t, *image)
        && let Some(low) = pool.low(unsafe { load(record + t.transient.page_memory_at) })
    {
        low.store(0, Ordering::Release);
    }
    record
}

extern "system" fn taking_page(ctx: usize, memory: usize, bytes: usize) -> usize {
    page_taken(PAGE_TAKE, |t| t.transient.context_cmdbuf_at, ctx, memory, bytes)
}

extern "system" fn taking_compute_page(ctx: usize, memory: usize, bytes: usize) -> usize {
    page_taken(COMPUTE_PAGE_TAKE, |t| t.transient.cursors.compute_cmdbuf_at, ctx, memory, bytes)
}

thread_local! {
    static CLOSING: Cell<usize> = const { Cell::new(0) };
}

extern "system" fn closing(cmdbuf: usize, keep: usize) -> usize {
    let original: extern "system" fn(usize, usize) -> usize = unsafe { original(CONTEXT_CLOSE) };
    let before = CLOSING.replace(if keep & 0xff == 0 { cmdbuf } else { 0 });
    let result = original(cmdbuf, keep);
    CLOSING.set(before);
    result
}

extern "system" fn closing_compute(cmdbuf: usize) -> usize {
    let original: extern "system" fn(usize) -> usize = unsafe { original(COMPUTE_CLOSE) };
    let before = CLOSING.replace(cmdbuf);
    let result = original(cmdbuf);
    CLOSING.set(before);
    result
}

fn list_closed(row: usize, cmdbuf: usize) -> usize {
    let original: extern "system" fn(usize) -> usize = unsafe { original(row) };
    let result = original(cmdbuf);
    if CLOSING.get() == cmdbuf
        && let Some((t, image)) = TABLE.get()
    {
        unsafe { left(t, *image, cmdbuf) };
    }
    result
}

extern "system" fn closing_list(cmdbuf: usize) -> usize {
    list_closed(CONTEXT_CLOSE_LIST, cmdbuf)
}

extern "system" fn closing_compute_list(cmdbuf: usize) -> usize {
    list_closed(COMPUTE_CLOSE_LIST, cmdbuf)
}

extern "system" fn kicking(cmdbuf: usize, token: usize, ctx: usize) -> u64 {
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(KICK) };
    if !heapfeed::on() {
        return original(cmdbuf, token, ctx);
    }
    let _note = TABLE.get().map(|(t, _)| unsafe { keep_note(t, cmdbuf, KICK_BELOW_TRIM) });
    original(cmdbuf, token, ctx)
}

extern "system" fn phase_submitting(ctx: usize) -> u64 {
    let original: extern "system" fn(usize) -> u64 = unsafe { original(END_PHASE_SUBMIT) };
    if !heapfeed::on() {
        return original(ctx);
    }
    let _note = TABLE.get().and_then(|(t, _)| {
        let tp = &t.transient;
        unsafe {
            (load::<u8>(ctx + tp.submit_flag_at) == tp.submit_flag)
                .then(|| keep_note(t, ctx + tp.context_cmdbuf_at, END_PHASE_BELOW_TRIM))
        }
    });
    original(ctx)
}

extern "system" fn kicking_async(cmdbuf: usize, token: usize, cctx: usize) -> u64 {
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(KICK_ASYNC) };
    if !heapfeed::on() {
        return original(cmdbuf, token, cctx);
    }
    let Some((t, image)) = TABLE.get() else {
        return original(cmdbuf, token, cctx);
    };
    let entry = unsafe { kept(t, *image, cmdbuf) };
    let result = original(cmdbuf, token, cctx);
    if let Some(entry) = entry {
        let now = unsafe { page_state(t, cmdbuf) };
        let expected = trimmed(t, entry);
        if now.record == entry.record && now.cursor < expected {
            heapfeed::page_written(now.cursor, entry.cursor - now.cursor, Event::TransientKick);
            if let Some(mark) = MARKS.pool(t, *image).and_then(|p| p.mark(entry.memory)) {
                mark.store(now.cursor, Ordering::Release);
            }
            seen(ASYNC_KICK_ALLOCATED, (expected - now.cursor) as u64);
        }
    }
    result
}

struct Instances {
    shader: usize,
    handles: usize,
    blocks: usize,
    slots: usize,
}

unsafe fn instances(t: &HeapEvents, material: usize) -> Option<Instances> {
    let m = &t.materials;
    if material == 0 {
        return None;
    }
    unsafe {
        let p: usize = load(material);
        if p == 0 {
            return None;
        }
        let shader: usize = load(p);
        if shader == 0 {
            return None;
        }
        Some(Instances {
            shader,
            handles: load(material + m.handles_at),
            blocks: usize::from(load::<u8>(shader + m.block_count_at)),
            slots: usize::from(load::<u8>(p + m.table_slots_at)),
        })
    }
}

fn handle(t: &HeapEvents, of: &Instances, i: usize) -> usize {
    of.handles + t.materials.handle * i
}

unsafe fn stamp(t: &HeapEvents, of: &Instances, i: usize) -> u64 {
    unsafe { load(handle(t, of, i) + t.materials.stamp_at) }
}

unsafe fn block_written(t: &HeapEvents, of: &Instances, k: usize) {
    if k >= of.blocks {
        return;
    }
    unsafe {
        let sizes: usize = load(of.shader + t.materials.block_sizes_at);
        if sizes == 0 {
            return;
        }
        let size = usize::from(load::<u16>(sizes + size_of::<u16>() * k));
        let ptr: usize = load(handle(t, of, k));
        if ptr != 0 && size != 0 {
            heapfeed::written(ptr, size, Event::Material);
        }
    }
}

unsafe fn table_written(t: &HeapEvents, of: &Instances) {
    if of.slots == 0 {
        return;
    }
    let ptr: usize = unsafe { load(handle(t, of, of.blocks)) };
    if ptr != 0 {
        heapfeed::written(ptr, t.materials.table_slot * of.slots, Event::Material);
    }
}

struct Setters {
    materials: Mutex<Vec<usize>>,
    done: Condvar,
}

static SETTERS: Setters = Setters { materials: Mutex::new(Vec::new()), done: Condvar::new() };

static SETTING: AtomicUsize = AtomicUsize::new(0);

struct Setting(usize);

impl Setting {
    fn new(material: usize) -> Self {
        let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
        materials.push(material);
        SETTING.fetch_add(1, Ordering::SeqCst);
        Setting(material)
    }
}

impl Drop for Setting {
    fn drop(&mut self) {
        let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = materials.iter().position(|&m| m == self.0) {
            materials.swap_remove(i);
        }
        SETTING.fetch_sub(1, Ordering::SeqCst);
        drop(materials);
        SETTERS.done.notify_all();
    }
}

fn setters_done(material: usize) {
    seen(BIND_WHILE_SETTING, 1);
    let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
    if !materials.contains(&material) {
        return;
    }
    seen(BIND_WAITED, 1);
    while materials.contains(&material) {
        materials = SETTERS.done.wait(materials).unwrap_or_else(PoisonError::into_inner);
    }
}

fn material_written(material: usize, blocks: bool, table: bool) {
    let Some((t, _)) = TABLE.get() else {
        return;
    };
    unsafe {
        let Some(of) = instances(t, material).filter(|of| of.handles != 0) else {
            return;
        };
        if blocks {
            for k in 0..of.blocks {
                block_written(t, &of, k);
            }
        }
        if table {
            table_written(t, &of);
        }
    }
}

extern "system" fn material_created(material: usize) -> u64 {
    let original: extern "system" fn(usize) -> u64 = unsafe { original(MATERIAL_CREATE) };
    if !heapfeed::on() {
        return original(material);
    }
    let result = original(material);
    material_written(material, true, true);
    result
}

extern "system" fn material_param_set(material: usize, param: usize, source: usize, size: usize) -> u64 {
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { original(MATERIAL_SET_PARAM) };
    if !heapfeed::on() {
        return original(material, param, source, size);
    }
    let _setting = Setting::new(material);
    let result = original(material, param, source, size);
    let param = param & 0xff;
    if param != 0
        && let Some((t, _)) = TABLE.get()
    {
        let m = &t.materials;
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let params: usize = load(of.shader + m.params_at);
                if params != 0 {
                    let k = load::<u16>(params + m.param_stride * (param - 1) + m.param_block_at);
                    block_written(t, &of, usize::from(k));
                }
            }
        }
    }
    result
}

extern "system" fn material_param_copied(material: usize, param: usize, source: usize, source_param: usize) -> u64 {
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { original(MATERIAL_COPY_PARAM) };
    if !heapfeed::on() {
        return original(material, param, source, source_param);
    }
    let result = original(material, param, source, source_param);
    let param = param & 0xff;
    if param != 0
        && let Some((t, _)) = TABLE.get()
    {
        let m = &t.materials;
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let params: usize = load(of.shader + m.params_at);
                if params != 0 {
                    let record = params + m.param_stride * (param - 1);
                    if load::<u8>(record + m.param_kind_at) == m.param_constant {
                        block_written(t, &of, usize::from(load::<u16>(record + m.param_block_at)));
                    }
                }
            }
        }
    }
    result
}

extern "system" fn material_texture_set(material: usize, slot: usize) -> u64 {
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { original(MATERIAL_SET_TEXTURE) };
    if !heapfeed::on() {
        return original(material, slot);
    }
    let setting = Setting::new(material);
    let result = original(material, slot);
    material_written(material, false, true);
    drop(setting);
    result
}

extern "system" fn material_textures_rebuilt(material: usize) -> u64 {
    let original: extern "system" fn(usize) -> u64 = unsafe { original(MATERIAL_REBUILD_TEXTURES) };
    if !heapfeed::on() {
        return original(material);
    }
    let setting = Setting::new(material);
    let result = original(material);
    material_written(material, false, true);
    drop(setting);
    result
}

extern "system" fn material_binding(material: usize, ctx: usize, descriptor: usize) -> u64 {
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(MATERIAL_BIND) };
    if !heapfeed::on() || descriptor == 0 {
        return original(material, ctx, descriptor);
    }
    if let Some((t, _)) = TABLE.get() {
        let m = &t.materials;
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let root: u8 = load(descriptor + m.bind_root_at);
                let view: u8 = load(descriptor + m.bind_view_at);
                if (root != m.no_root_constant || view != 0) && of.slots != 0 {
                    #[cfg(feature = "diagnostics")]
                    table_looked(leila_hle::tableslots::BIND, material, &of);
                    if stamp(t, &of, of.blocks) == 0 {
                        table_written(t, &of);
                    }
                }
                let textures = usize::from(load::<u8>(descriptor + m.bind_textures_at));
                let blocks_at = descriptor + m.bind_textures_at + 1 + textures;
                let named = usize::from(load::<u8>(blocks_at));
                for j in 0..named {
                    let k = usize::from(load::<u8>(blocks_at + 1 + j));
                    if k < of.blocks && stamp(t, &of, k) == 0 {
                        block_written(t, &of, k);
                    }
                }
            }
        }
    }
    let result = original(material, ctx, descriptor);
    fence(Ordering::SeqCst);
    if SETTING.load(Ordering::Relaxed) != 0 {
        setters_done(material);
    }
    result
}

#[cfg(feature = "diagnostics")]
unsafe fn table_looked(place: usize, material: usize, of: &Instances) {
    let Some((t, image)) = TABLE.get() else {
        return;
    };
    if of.slots == 0 {
        return;
    }
    unsafe {
        let ptr: usize = load(handle(t, of, of.blocks));
        if ptr == 0 {
            return;
        }
        let base: u64 = global(image + t.materials.view_index_base);
        let mut slots = [0u32; 256];
        for (i, slot) in slots[..of.slots].iter_mut().enumerate() {
            *slot = load(ptr + t.materials.table_slot * i);
        }
        leila_hle::tableslots::table(place, material, ptr, base, &slots[..of.slots]);
    }
}

#[cfg(feature = "diagnostics")]
extern "system" fn hit_record_built(geometry: usize, record: usize, a3: usize, a4: usize, a5: usize, a6: usize) -> u64 {
    let original: extern "system" fn(usize, usize, usize, usize, usize, usize) -> u64 = unsafe { original(HIT_RECORD) };
    let result = original(geometry, record, a3, a4, a5, a6);
    if let Some((t, _)) = TABLE.get()
        && geometry != 0
        && record != 0
    {
        unsafe {
            if load::<u32>(record + t.hit_table_at) != 0 {
                let material: usize = load(geometry);
                if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                    table_looked(leila_hle::tableslots::HIT, material, &of);
                }
            }
        }
    }
    result
}

extern "system" fn record_rebuilt(set: usize) -> u64 {
    let original: extern "system" fn(usize) -> u64 = unsafe { original(RECORD_REBUILD) };
    if !heapfeed::on() {
        return original(set);
    }
    let Some((t, image)) = TABLE.get() else {
        return original(set);
    };
    let r = &t.record_pool;
    let writes = set != 0 && unsafe { load::<i64>(set + r.rebuild_at) } < 0;
    let result = original(set);
    if writes {
        unsafe {
            let pool: usize = global(image + r.pool);
            if pool != 0 {
                let records: usize = load(pool + r.records_at);
                let stride = load::<u32>(pool + r.stride_at) as usize;
                let index = (result & r.index_mask) as usize;
                if records != 0 {
                    heapfeed::written(records + index * stride, r.record, Event::RecordPool);
                }
            }
        }
    }
    result
}

extern "system" fn drawpacket_built(item: usize, model: usize, a: u64, b: u64, e: u64) -> u64 {
    let original: extern "system" fn(usize, usize, u64, u64, u64) -> u64 = unsafe { original(DRAWPACKET_BUILD) };
    if !heapfeed::on() {
        return original(item, model, a, b, e);
    }
    let result = original(item, model, a, b, e);
    if item != 0
        && let Some((t, _)) = TABLE.get()
    {
        let record: usize = unsafe { load(item + t.draw_record_at) };
        if record != 0 {
            heapfeed::written(record, t.draw_record, Event::WriteBack);
        }
    }
    result
}

unsafe fn view_item(t: &HeapEvents, entity: usize, view: u32) -> usize {
    let v = &t.view_items;
    unsafe {
        let count = (load::<u32>(entity + v.item_count_at) as usize).min(v.items_most);
        for i in 0..count {
            let item: usize = load(entity + v.items_at + size_of::<u64>() * i);
            if item == 0 {
                continue;
            }
            let key: u32 = load(item + v.item_key_at);
            if key >> v.view_shift == view && (key >> v.sub_shift) & v.sub_mask == 0 {
                return item;
            }
        }
    }
    0
}

unsafe fn instance_key(v: &ViewItems, image: usize, object: usize, pool: usize) -> Option<u32> {
    if object == 0 {
        return Some(0x1FFFF);
    }
    unsafe {
        let descriptor: usize = global(image + v.pools + size_of::<u64>() * (pool & 0x1F));
        if descriptor == 0 {
            return None;
        }
        let base: usize = load(descriptor);
        let stride = load::<u32>(descriptor + v.pool_stride_at) as usize;
        let generations: usize = load(descriptor + v.pool_generations_at);
        if stride == 0 || generations == 0 || object < base {
            return None;
        }
        let index = ((object - base) / stride) as u32 & 0x1FFFF;
        let generation: u32 = load(generations + size_of::<u32>() * index as usize);
        Some(index | (pool as u32 & 0x1F) << 17 | (generation << 5) & 0xFFC0_0000)
    }
}

unsafe fn map_holds(v: &ViewItems, image: usize, key: u32) -> bool {
    unsafe {
        let groups_n = global::<u32>(image + v.map);
        let groups: usize = global(image + v.map + size_of::<u64>());
        if groups_n == 0 || groups == 0 || !groups_n.is_power_of_two() {
            return false;
        }
        let mut h = key ^ key >> 16;
        h = h.wrapping_mul(0x85EB_CA6B);
        h ^= h >> 13;
        h = h.wrapping_mul(0xC2B2_AE35);
        h ^= h >> 16;
        let tag = (h & 0x7F) as u8;
        let mut group = (h >> 7) & (groups_n - 1);
        for _ in 0..groups_n {
            let at = groups + v.map_group * group as usize;
            let mut empty = false;
            for i in 0..16 {
                let control: u8 = load(at + i);
                if control == tag && load::<u32>(at + 16 + 8 * i) == key {
                    return true;
                }
                empty |= control == 0x80;
            }
            if empty {
                return false;
            }
            group = (group + 1) & (groups_n - 1);
        }
        false
    }
}

static UNHELD: AtomicU64 = AtomicU64::new(0);

unsafe fn without_unheld(vis: usize, original: extern "system" fn(usize) -> u64) -> u64 {
    let Some(&(ref t, image)) = TABLE.get() else {
        return original(vis);
    };
    let v = &t.view_items;
    if vis == 0 || v.map == 0 {
        return original(vis);
    }
    unsafe {
        let view = load::<i32>(vis + v.view_at);
        if view < 0 {
            return original(vis);
        }
        let list = image + v.lists + v.list_stride * view as usize;
        let count = global::<u32>(list + v.count_at) as usize;
        let entries: usize = global(list + v.entries_at);
        if entries == 0 || count == 0 || count > WALK_GUARD {
            return original(vis);
        }
        let unheld = |i: usize| -> Option<(usize, u32, usize)> {
            let entry = entries + v.entry * i;
            let entity: usize = load(entry + v.entry_entity_at);
            if entity != 0 && load::<u8>(entity + v.skip_at) & v.skip_bit != 0 {
                return None;
            }
            let object: usize = load(entry + v.entry_object_at);
            let pool = if object == 0 { 0 } else { load::<u8>(object + v.pool_at) as usize };
            let key = instance_key(v, image, object, pool)?;
            (!map_holds(v, image, key)).then_some((object, key, pool))
        };
        let Some(first) = (0..count).find(|&i| unheld(i).is_some()) else {
            return original(vis);
        };
        let words = v.entry / size_of::<u64>();
        let mut kept: Vec<u64> = Vec::with_capacity(count * words);
        let mut left = 0;
        for i in 0..count {
            let entry = entries + v.entry * i;
            if i >= first
                && let Some((object, key, pool)) = unheld(i)
            {
                left += 1;
                let n = UNHELD.fetch_add(1, Ordering::Relaxed);
                if n < 32 || n.is_power_of_two() {
                    let entity: usize = load(entry + v.entry_entity_at);
                    let low = instance_key(v, image, object, pool & 0xF).is_some_and(|k| map_holds(v, image, k));
                    tracing::warn!(
                        "view finish: the frame's instance map does not hold the object of entry {i} of view \
                         {view}'s {count} (object {object:#x}, pool {pool}, key {key:#010x}, entity \
                         {entity:#x}, has an item: {}); held under pool {}: {low}; map {} groups, {} entries; \
                         left out so the finish job does not turn for ever (case {})",
                        view_item(t, entity, view as u32) != 0,
                        pool & 0xF,
                        global::<u32>(image + v.map),
                        global::<u32>(image + v.map + 4),
                        n + 1,
                    );
                }
                continue;
            }
            kept.extend_from_slice(std::slice::from_raw_parts(entry as *const u64, words));
        }
        let entries_at = (list + v.entries_at) as *mut usize;
        let count_at = (list + v.count_at) as *mut u32;
        entries_at.write_volatile(kept.as_ptr() as usize);
        count_at.write_volatile((count - left) as u32);
        let result = original(vis);
        entries_at.write_volatile(entries);
        count_at.write_volatile(count as u32);
        result
    }
}

extern "system" fn view_finished(vis: usize) -> u64 {
    let original: extern "system" fn(usize) -> u64 = unsafe { original(VIEW_FINISH) };
    let result = unsafe { without_unheld(vis, original) };
    if !heapfeed::on() {
        return result;
    }
    let Some((t, image)) = TABLE.get() else {
        return result;
    };
    if vis == 0 {
        return result;
    }
    let v = &t.view_items;
    unsafe {
        let view = load::<i32>(vis + v.view_at);
        if view < 0 {
            return result;
        }
        let list = image + v.lists + v.list_stride * view as usize;
        let count = global::<u32>(list + v.count_at) as usize;
        let entries: usize = global(list + v.entries_at);
        if entries == 0 {
            return result;
        }
        let (mut last, mut told) = (0, 0);
        for i in 0..count.min(WALK_GUARD) {
            let entity: usize = load(entries + v.entry * i + v.entry_entity_at);
            if entity == 0 || entity == last || load::<u8>(entity + v.skip_at) & v.skip_bit != 0 {
                continue;
            }
            last = entity;
            let item = view_item(t, entity, view as u32);
            if item == 0 || item == told {
                continue;
            }
            told = item;
            let record: usize = load(item + t.draw_record_at);
            if record == 0 {
                continue;
            }
            let bytes = load::<u32>(record + v.record_count_at) as usize * v.list_entry;
            for lod in 0..v.lods {
                let lod_list: usize = load(item + v.lod_lists_at + size_of::<u64>() * lod);
                if lod_list != 0 && bytes != 0 {
                    heapfeed::written(lod_list, bytes, Event::InstanceLists);
                }
            }
        }
        if count > WALK_GUARD {
            seen(WALK_STOPPED, 1);
        }
    }
    result
}

pub fn heap_events(blake3_hex: &str, base: usize) {
    let Some(events) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.heap_events) else {
        tracing::warn!("hook: none for this build (heap events); the graphics heap is not fed");
        return;
    };
    let _ = TABLE.set((events, base));
    let e = &events;
    let detours: [(&str, &Function, usize, usize); 17] = [
        ("frame_gpuqueue_enqueue_lists", &e.enqueue_lists, enqueueing_lists as *const () as usize, ENQUEUE_LISTS),
        ("frame_gpuqueue_enqueue_batch", &e.enqueue_batch, enqueueing_batch as *const () as usize, ENQUEUE_BATCH),
        (
            "frame_gpuqueue_discard_batch_items_q",
            &e.discard_batch,
            discarding as *const () as usize,
            DISCARD_BATCH,
        ),
        ("gctx_kick_q", &e.kick, kicking as *const () as usize, KICK),
        ("gctx_end_phase_submit", &e.end_phase_submit, phase_submitting as *const () as usize, END_PHASE_SUBMIT),
        ("cctx_kick_async_q", &e.kick_async, kicking_async as *const () as usize, KICK_ASYNC),
        ("frameheap_flip", &e.flip, flipping as *const () as usize, FLIP),
        ("xmem_cache_writeback_range", &e.writeback, written_back as *const () as usize, WRITEBACK),
        ("gbuf_material_cb_instances_create_q", &e.material_create, material_created as *const () as usize, MATERIAL_CREATE),
        ("gbuf_material_set_cb_param_q", &e.material_set_param, material_param_set as *const () as usize, MATERIAL_SET_PARAM),
        (
            "gbuf_material_copy_param_q",
            &e.material_copy_param,
            material_param_copied as *const () as usize,
            MATERIAL_COPY_PARAM,
        ),
        (
            "gbuf_material_set_texture_index_q",
            &e.material_set_texture,
            material_texture_set as *const () as usize,
            MATERIAL_SET_TEXTURE,
        ),
        (
            "gbuf_material_rebuild_texture_indices_q",
            &e.material_rebuild_textures,
            material_textures_rebuilt as *const () as usize,
            MATERIAL_REBUILD_TEXTURES,
        ),
        ("gbuf_material_bind_instances_q", &e.material_bind, material_binding as *const () as usize, MATERIAL_BIND),
        ("gpupool_record48_rebuild_q", &e.record_rebuild, record_rebuilt as *const () as usize, RECORD_REBUILD),
        ("drawpacket_build", &e.drawpacket_build, drawpacket_built as *const () as usize, DRAWPACKET_BUILD),
        ("frameheap_view_finish_fill_items", &e.view_finish, view_finished as *const () as usize, VIEW_FINISH),
    ];
    for (name, f, hook, row) in detours {
        match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &ORIGINALS[row]) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (heap events)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; the hooks after it are not placed and the \
                     graphics heap is not fed (heap events)",
                    f.rva
                );
                return;
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let f = &e.hit_record;
        match unsafe {
            leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hit_record_built as *const () as usize, &ORIGINALS[HIT_RECORD])
        } {
            Ok(()) => tracing::debug!("hook: the hit records' builder at title+{:#x} (material tables' slots)", f.rva),
            Err(e) => tracing::debug!("hook: the hit records' builder at title+{:#x} not placed: {e}", f.rva),
        }
    }
    if heapfeed::cursors_wanted() {
        let c = &e.transient.cursors;
        let detours: [(&Function, usize, usize); 6] = [
            (&c.take, taking_page as *const () as usize, PAGE_TAKE),
            (&c.compute_take, taking_compute_page as *const () as usize, COMPUTE_PAGE_TAKE),
            (&c.close_list, closing_list as *const () as usize, CONTEXT_CLOSE_LIST),
            (&c.compute_close_list, closing_compute_list as *const () as usize, COMPUTE_CLOSE_LIST),
            (&c.close, closing as *const () as usize, CONTEXT_CLOSE),
            (&c.compute_close, closing_compute as *const () as usize, COMPUTE_CLOSE),
        ];
        for (f, hook, row) in detours {
            if let Err(e) = unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &ORIGINALS[row]) } {
                tracing::warn!("hook: a transient page's cursor at title+{:#x} not placed: {e} (LEILA_FEED_LEAN)", f.rva);
                break;
            }
        }
    }
    heapfeed::hooked();
    tracing::debug!("hook: heap events: all 17 hooks in; the title's statements that a range of the graphics heap is written are heard");
}

#[cfg(test)]
mod tests {
    use super::{inside, next_buffer, push_card_range, Marks, Pool, CARD_RANGES};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, OnceLock};

    #[test]
    fn a_page_has_a_mark_and_a_last_cursor_of_its_own() {
        let none = || (0..3).map(|_| AtomicUsize::new(0)).collect();
        let pool = Pool { base: 0x10_0000, page: 0x2_0000, marks: none(), lows: none() };
        pool.low(0x12_0000).unwrap().store(0x13_0000, Ordering::Relaxed);
        assert_eq!([0x10_0000, 0x12_0000, 0x14_0000].map(|m| pool.low(m).unwrap().load(Ordering::Relaxed)), [0, 0x13_0000, 0]);
        assert_eq!(pool.mark(0x12_0000).unwrap().load(Ordering::Relaxed), 0);
        assert!([0x12_0001, 0x16_0000, 0xe_0000, 0].iter().all(|&m| pool.low(m).is_none() && pool.mark(m).is_none()));
    }

    #[test]
    fn a_job_of_the_frame_before_ends_no_range() {
        let marks = Marks { heaps: Mutex::new([(0, 0, 0); 3]), pool: OnceLock::new() };
        marks.job_wrote(0, 0x1000, 0x1080, 7);
        assert_eq!([marks.job_end(0, 0x1000, 7, true), marks.job_end(0, 0x1000, 7, true)], [Some(0x1080), None]);
        marks.job_wrote(0, 0x2000, 0x2040, 7);
        assert_eq!(marks.job_end(0, 0x2000, 8, true), None);
        marks.job_wrote(0, 0x2000, 0x2040, 7);
        assert_eq!(marks.job_end(0, 0x2000, 8, false), Some(0x2040), "only counted without the switch");
        marks.job_wrote(0, 0x2000, 0x2040, 7);
        marks.job_wrote(0, 0x2000, 0x20c0, 8);
        assert_eq!(marks.job_end(0, 0x2000, 8, true), Some(0x20c0));
    }

    #[test]
    fn the_buffer_after_the_last_is_the_first_and_unused_slots_are_none() {
        assert_eq!([10, 20, 30].map(|b| next_buffer(&[10, 20, 30], b)), [Some(20), Some(30), Some(10)]);
        assert_eq!([10, 20].map(|b| next_buffer(&[10, 20, 0], b)), [Some(20), Some(10)]);
        assert_eq!(next_buffer(&[10, 0, 0], 10), Some(10));
        assert_eq!([next_buffer(&[10, 20], 5), next_buffer(&[], 5), next_buffer(&[0], 0)], [None; 3]);
    }

    #[test]
    fn a_range_is_a_frame_heaps_only_with_every_byte() {
        assert!(inside(0x1000, 0x100, 0x1000, 0x100) && inside(0x1000, 0x100, 0x10ff, 1));
        assert!(!inside(0x1000, 0x100, 0xfff, 2) && !inside(0x1000, 0x100, 0x10ff, 2));
        assert!(!inside(0, 0x100, 0x10, 1) && !inside(0x1000, 0x100, usize::MAX, 2));
    }

    const INPUTS: [(usize, usize); 5] = [
        (0x1000, 0x100),
        (0, 0x200),
        (0x2000, 0),
        (0x3000, 0x80),
        (0x4000, 0x40),
    ];

    #[test]
    fn card_ranges_filter_null_entries_and_reuse_capacity() {
        CARD_RANGES.with(|scratch| {
            let mut scratch = scratch.borrow_mut();
            for _ in 0..2 {
                scratch.clear();
                for (buffer, size) in INPUTS {
                    push_card_range(&mut scratch, buffer, size);
                }
                assert_eq!(
                    scratch.as_slice(),
                    &[(0x1000, 0x1100), (0x3000, 0x3080), (0x4000, 0x4040)]
                );
            }

            let capacity = scratch.capacity();
            for _ in 0..10_000 {
                scratch.clear();
                for (buffer, size) in INPUTS {
                    push_card_range(&mut scratch, buffer, size);
                }
            }
            assert_eq!(
                scratch.capacity(),
                capacity,
                "repeated frame flips must not grow the scratch vector"
            );
        });
    }

    #[test]
    #[ignore = "manual release A/B benchmark"]
    fn benchmark_card_range_scratch_reuse() {
        use std::hint::black_box;
        use std::time::Instant;

        const FRAMES: usize = 1_000_000;

        let started = Instant::now();
        let mut fresh_total = 0usize;
        for _ in 0..FRAMES {
            let mut fresh = Vec::with_capacity(3);
            for (buffer, size) in INPUTS {
                push_card_range(&mut fresh, black_box(buffer), black_box(size));
            }
            fresh_total += black_box(fresh).len();
        }
        let fresh_ms = started.elapsed().as_secs_f64() * 1000.0;

        let started = Instant::now();
        let mut reused_total = 0usize;
        for _ in 0..FRAMES {
            CARD_RANGES.with(|scratch| {
                let mut scratch = scratch.borrow_mut();
                scratch.clear();
                for (buffer, size) in INPUTS {
                    push_card_range(&mut scratch, black_box(buffer), black_box(size));
                }
                reused_total += black_box(&scratch).len();
            });
        }
        let reused_ms = started.elapsed().as_secs_f64() * 1000.0;

        assert_eq!(fresh_total, reused_total);
        assert_eq!(reused_total, FRAMES * 3);
        println!(
            "card-range scratch A/B ({FRAMES} flips): fresh Vec = {fresh_ms:.2} ms; reused Vec = {reused_ms:.2} ms"
        );
    }
}
