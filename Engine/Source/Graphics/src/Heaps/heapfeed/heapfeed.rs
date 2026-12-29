use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::{CopyClass, CopyRef};
use crate::shadow::Shadow;
use crate::staging::{Made, Piece, Staging, Want};

mod blocks;
mod direct;
mod frozen;
mod lent;
mod pages;
mod split;
mod stream;
mod window;

pub(crate) use frozen::{
    clear as frozen_clear, faulted as frozen_faulted, release as frozen_release, shown_again as frozen_shown_again,
    write_begins as frozen_write_begins, write_ends as frozen_write_ends,
    written_later as frozen_written_later,
};
pub use frozen::steady as steady_region;
pub(crate) use lent::wanted as in_place_wanted;
pub use lent::{any_lent, reused as frame_heap_reused};
pub(crate) use pages::LEFT_OUT as PAGE_LEFT_OUT;
pub use pages::{page_written, page_written_from};
pub use split::batched;

pub fn card_way() -> &'static str {
    let heaps = || crate::host::host_if_initialized().is_some_and(|h| h.upload_heaps_supported());
    if direct::in_use() || window::in_use() && heaps() {
        "look.card_way.bar"
    } else if window::in_use() {
        "look.card_way.window"
    } else {
        "look.card_way.usual"
    }
}

pub(crate) fn direct_wanted() -> bool {
    direct::wanted()
}

pub(crate) fn upload_heap_by_window() -> bool {
    direct::by_window()
}

pub(crate) fn window_wanted() -> bool {
    if !crate::cardwindow::wanted() {
        return false;
    }
    if !coalesce_on() {
        tracing::info!("card window (LEILA_CARD_WINDOW): not used, it needs LEILA_HEAP_COALESCE=1");
    }
    coalesce_on()
}

pub(crate) fn movable() -> bool {
    FED.get().is_some_and(|fed| fed.leaves_with().is_some())
}

pub(crate) fn leave_window(host: &crate::host::Host, heap: &windows::Win32::Graphics::Direct3D12::ID3D12Heap) -> bool {
    FED.get().is_some_and(|fed| leave(host, fed, heap))
}

#[cfg(test)]
fn leave_for_test(host: &crate::host::Host, fed: &crate::shadow::Shadow, to: crate::cardhome::To) {
    let bytes = fed.leaves_with().expect("a heap that can move");
    let new = crate::cardhome::tried(host, to, bytes, || true).expect("a place for it");
    assert!(host.quiet_for_test() && leave(host, fed, &new.heap));
}

fn leave(host: &crate::host::Host, fed: &crate::shadow::Shadow, heap: &windows::Win32::Graphics::Direct3D12::ID3D12Heap) -> bool {
    let mut feed = feed();
    if !fed.leave_window(host, heap.clone()) {
        return false;
    }
    feed.window = None;
    window::ends();
    true
}

pub(crate) fn copies_went() {
    frozen::went();
    window::went();
}

pub(crate) fn copies_signalled(value: u64) {
    frozen::signalled(value);
    window::signalled(value);
}

pub(crate) fn cut(number: u64) {
    window::cut(number);
    if !direct::in_use() {
        return;
    }
    let generation = {
        let _feed = feed();
        let _held: Vec<std::sync::MutexGuard<'static, Shard>> =
            shards().iter().map(|m| m.lock().unwrap_or_else(|e| e.into_inner())).collect();
        direct::cut(number);
        next_generation()
    };
    writers_done(generation);
}

pub(crate) fn executed(number: u64) {
    if direct::in_use() {
        direct::executed(number);
    }
}

pub(crate) struct CutExecuted {
    number: u64,
    fired: bool,
}

impl CutExecuted {
    pub(crate) fn executed(number: u64) -> Self {
        Self { number, fired: false }
    }

    pub(crate) fn fire(&mut self) {
        if !self.fired {
            self.fired = true;
            executed(self.number);
        }
    }
}

impl Drop for CutExecuted {
    fn drop(&mut self) {
        self.fire();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    WriteBack,
    Flip,
    TransientRelease,
    TransientKick,
    TransientRetired,
    Material,
    RecordPool,
    InstanceLists,
    Layer,
}

#[cfg(feature = "diagnostics")]
impl Event {
    fn words(self) -> &'static str {
        match self {
            Event::WriteBack => "a cache write-back",
            Event::Flip => "the frame heaps' flip",
            Event::TransientRelease => "a transient release",
            Event::TransientKick => "a transient kick",
            Event::TransientRetired => "a retired transient page at an enqueue",
            Event::Material => "the material constants",
            Event::RecordPool => "the record pool",
            Event::InstanceLists => "a view's instance lists",
            Event::Layer => "a write of ours",
        }
    }
}

const EVENTS: usize = 9;
const _: () = assert!(EVENTS == crate::traffic::EVENTS);

static HOOKED: AtomicBool = AtomicBool::new(false);

static NOT_FED: AtomicBool = AtomicBool::new(false);

pub fn hooked() {
    HOOKED.store(true, Ordering::Relaxed);
}

pub fn on() -> bool {
    HOOKED.load(Ordering::Relaxed) && !NOT_FED.load(Ordering::Acquire)
}

pub(crate) fn feeding(start: u64, len: u64) -> bool {
    if NOT_FED.load(Ordering::Acquire) {
        return false;
    }
    if made() {
        return true;
    }
    if !HOOKED.load(Ordering::Relaxed) {
        refused(
            start,
            len,
            "the heap events' hooks, the title's statements that a range of the heap is written, are not all in \
             for this build (`apps/leila` `heap_events`)",
        );
        return false;
    }
    if !crate::titleviews::shown(start as usize, len as usize) {
        refused(start, len, "the runtime's views do not show all of its memory");
        return false;
    }
    true
}

pub(crate) fn refused(start: u64, len: u64, why: &str) {
    if !NOT_FED.swap(true, Ordering::AcqRel) {
        tracing::warn!("the title's graphics heap {start:#x}+{len:#x} is not fed, its buffers have host copies of their own: {why}");
    }
}

pub(crate) fn made() -> bool {
    RANGE[1].load(Ordering::Acquire) != 0
}

pub(crate) fn beside(start: u64, len: u64) {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            "the title's graphics heap: a title buffer {start:#x}+{len:#x} outside the fed heap's range has a host copy of its own (said once)"
        )
    });
}

#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub name: &'static str,
    pub from: usize,
    pub to: usize,
}

pub(crate) struct Queued {
    pub(crate) seq: u64,
    pub(crate) buffer: ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) arena: Option<usize>,
    pub(crate) at: u64,
    pub(crate) len: u64,
    pieces: u32,
}

struct Heap {
    start: usize,
    end: usize,
    shadow: Arc<Shadow>,
}

struct Feed {
    heap: Option<Heap>,
    queued: Vec<Queued>,
    window: Option<window::Window>,
    pending_small: Vec<SmallWrite>,
    pending_min_at: u64,
    pending_max_end: u64,
    coalesced_blocks: Vec<CoalescedBlock>,
    scratch: Vec<u8>,
    block_buf: Vec<u8>,
    staging: Staging,
    cards_own: Vec<(usize, usize)>,
    #[cfg(feature = "diagnostics")]
    regions: Vec<Region>,
    #[cfg(feature = "diagnostics")]
    model: Option<Vec<u8>>,
    #[cfg(feature = "diagnostics")]
    follow: Follow,
}

static FEED: Mutex<Feed> = Mutex::new(Feed {
    heap: None,
    queued: Vec::new(),
    window: None,
    pending_small: Vec::new(),
    pending_min_at: u64::MAX,
    pending_max_end: 0,
    coalesced_blocks: Vec::new(),
    scratch: Vec::new(),
    block_buf: Vec::new(),
    staging: Staging::new("upload memory of the fed graphics heap", uploads_made),
    cards_own: Vec::new(),
    #[cfg(feature = "diagnostics")]
    regions: Vec::new(),
    #[cfg(feature = "diagnostics")]
    model: None,
    #[cfg(feature = "diagnostics")]
    follow: Follow::new(),
});

static TRANSIENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub fn transient_pool(range: (usize, usize)) {
    TRANSIENT[0].store(range.0 as u64, Ordering::Relaxed);
    TRANSIENT[1].store(range.1 as u64, Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn check_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_HEAP_CHECK").is_some_and(|v| v == "1"))
}

fn feed() -> std::sync::MutexGuard<'static, Feed> {
    FEED.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn trim_uploads(finished: u64, now: u64) {
    let mut released = 0;
    if let Ok(mut feed) = FEED.try_lock() {
        released += feed.staging.trim(finished, now).len();
    }
    for shard in shards() {
        if let Ok(mut shard) = shard.try_lock() {
            released += shard.staging.trim(finished, now).len();
        }
    }
    if released != 0 {
        tracing::debug!(arenas = released, "fed graphics heap: released idle upload arenas");
    }
}

static RANGE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

static QUEUED: AtomicBool = AtomicBool::new(false);

static QUEUED_BYTES: AtomicU64 = AtomicU64::new(0);

pub(crate) const EARLY_BYTES: u64 = 512 << 10;

fn early_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_HEAP_EARLY"))
}

#[inline]
fn early_due(queued: u64) -> bool {
    queued >= EARLY_BYTES
}

fn maybe_early() {
    if early_on() && !split::inside() && early_due(QUEUED_BYTES.load(Ordering::Relaxed)) {
        crate::host::heap_early();
    }
}

static COUNTS: [AtomicU64; 2 * EVENTS + 6] = [const { AtomicU64::new(0) }; 2 * EVENTS + 6];
const REFUSED: usize = 2 * EVENTS;
const DROPPED: usize = 2 * EVENTS + 2;
const FAULTED: usize = 2 * EVENTS + 4;
const HELD_US: usize = 2 * EVENTS + 5;

fn count(at: usize, n: u64) {
    COUNTS[at].fetch_add(n, Ordering::Relaxed);
}

static MADE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn uploads_made(arena: bool, bytes: u64) {
    let i = usize::from(!arena);
    MADE[i].fetch_add(1, Ordering::Relaxed);
    MADE[2 + i].fetch_add(bytes, Ordering::Relaxed);
}

fn take(src: usize, dst: *mut u8, len: usize) {
    if crate::uploadcopy::try_copy_known(dst, src as *const u8, len) {
        return;
    }
    if crate::safecopy::copy_known(src as *const u8, dst, len) {
        return;
    }
    count(FAULTED, 1);
    let into = unsafe { std::slice::from_raw_parts_mut(dst, len) };
    if !crate::host::read_title(src as *const u8, into) {
        into.fill(0);
    }
}

fn take_up(src: usize, dst: *mut u8, len: usize) {
    if !stream::copy(src, dst, len) {
        take(src, dst, len);
    }
}

static SMALL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn count_small(writes: usize, bytes: usize) {
    if crate::feed::clock_log() {
        SMALL[0].fetch_add(writes as u64, Ordering::Relaxed);
        SMALL[1].fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

pub fn cursors_wanted() -> bool {
    crate::perf_flags::feed_lean_wanted()
}

pub(crate) fn lean_idle() -> Option<&'static str> {
    pages::idle_parts().and(frozen::idle_steady())
}

pub(crate) fn flip_idle_copies(arm: u64) -> Option<&'static str> {
    if arm & crate::flip::HEAP_STREAM != 0
        && let Some(why) = stream::idle()
    {
        return Some(why);
    }
    if arm & crate::flip::HEAP_FROZEN != 0
        && let Some(why) = frozen::idle()
    {
        return Some(why);
    }
    if arm & crate::flip::CARD_WINDOW != 0
        && let Some(why) = window::idle()
    {
        return Some(why);
    }
    if arm & crate::flip::HEAP_PAGES != 0
        && let Some(why) = pages::idle_labelled()
    {
        return Some(why);
    }
    if arm & crate::flip::HEAP_IN_PLACE != 0 { lent::idle() } else { None }
}

#[inline]
fn can_coalesce_span(
    prev_arena: Option<usize>,
    prev_offset: u64,
    prev_at: u64,
    prev_len: u64,
    prev_pieces: u32,
    arena: Option<usize>,
    offset: u64,
    at: u64,
    len: u64,
) -> Option<u64> {
    if arena.is_some()
        && prev_arena == arena
        && prev_offset.checked_add(prev_len) == Some(offset)
        && prev_at.checked_add(prev_len) == Some(at)
        && prev_pieces < u32::MAX
    {
        prev_len.checked_add(len)
    } else {
        None
    }
}

const SMALL_MAX: usize = 4096;
const COALESCE_GAP: u64 = 512;
const SCRATCH_CAP: usize = 4 << 20;
const MAX_PENDING_WRITES: usize = 8192;
const MAX_SPAN_BYTES: u64 = 256 << 10;
const MAX_BRIDGED_GAP_BYTES: u64 = 512 << 10;

fn coalesce_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_HEAP_COALESCE");
        if on {
            tracing::info!(
                "the fed graphics heap: small writes buffered and coalesced before upload staging (LEILA_HEAP_COALESCE)"
            );
        }
        on
    })
}

fn check_active() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        check_on()
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        false
    }
}

fn pending_over_cap(pending: usize, scratch: usize, next: usize) -> bool {
    pending >= MAX_PENDING_WRITES || scratch + next > SCRATCH_CAP
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SmallWrite {
    at: u64,
    scratch_off: u32,
    len: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CoalescedBlock {
    start: u64,
    end: u64,
    first: usize,
    count: usize,
    has_overlap: bool,
}

fn intersects_sorted(from: usize, to: usize, skip: &[(usize, usize)]) -> bool {
    let idx = skip.partition_point(|&(_, end)| end <= from);
    idx < skip.len() && skip[idx].0 < to
}

struct CardWritten {
    ranges: Vec<(usize, usize)>,
    full: bool,
}

const MAX_CARD_WRITTEN: usize = 4096;

static CARD_WRITTEN: std::sync::RwLock<CardWritten> =
    std::sync::RwLock::new(CardWritten { ranges: Vec::new(), full: false });

impl CardWritten {
    fn meets(&self, from: usize, to: usize) -> bool {
        self.full || {
            let i = self.ranges.partition_point(|&(_, end)| end <= from);
            self.ranges.get(i).is_some_and(|&(start, _)| start < to)
        }
    }

    fn holds(&self, from: usize, to: usize) -> bool {
        self.full || {
            let i = self.ranges.partition_point(|&(_, end)| end < to);
            self.ranges.get(i).is_some_and(|&(start, _)| start <= from)
        }
    }

    fn add(&mut self, from: usize, to: usize) {
        if from >= to || self.holds(from, to) {
            return;
        }
        let near = COALESCE_GAP as usize;
        let first = self.ranges.partition_point(|&(_, end)| end.saturating_add(near) < from);
        let last = first + self.ranges[first..].partition_point(|&(start, _)| start <= to.saturating_add(near));
        let joined = self.ranges[first..last].iter().fold((from, to), |a, b| (a.0.min(b.0), a.1.max(b.1)));
        self.ranges.splice(first..last, [joined]);
        if self.ranges.len() > MAX_CARD_WRITTEN {
            self.ranges = Vec::new();
            self.full = true;
        }
    }
}

fn told(from: usize, to: usize, end: usize) -> (usize, usize) {
    if to < end { (from, to) } else { (from, to.min(from.saturating_add(COALESCE_GAP as usize))) }
}

pub(crate) fn card_writes(at: u64, len: u64) {
    if !coalesce_on() || len == 0 || !holds(at, len) {
        return;
    }
    let (from, to) = told(at as usize, (at + len) as usize, RANGE[1].load(Ordering::Acquire) as usize);
    if ((to - from) as u64) < len {
        pages::card_from(from);
    }
    let known = cards_own_mine(|own| own.is_some_and(|own| own.iter().any(|&(a, b)| a <= from && from < b)))
        || CARD_WRITTEN.read().unwrap_or_else(|e| e.into_inner()).holds(from, to);
    if known {
        return;
    }
    CARD_WRITTEN.write().unwrap_or_else(|e| e.into_inner()).add(from, to);
    static SAID: AtomicUsize = AtomicUsize::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
        tracing::info!(
            "the fed graphics heap: the card writes {at:#x}+{len:#x} outside the frame heaps it owns; small writes are \
             not joined over {:#x} bytes from there (the first eight are said)",
            to - from
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn coalesce_spans_into(
    writes: &mut [SmallWrite],
    heap_start: usize,
    cards_own: &[(usize, usize)],
    written: &[(usize, usize)],
    max_gap: u64,
    max_span: u64,
    max_total_gap: u64,
    out: &mut Vec<CoalescedBlock>,
) {
    out.clear();
    if writes.is_empty() {
        return;
    }
    writes.sort_unstable_by_key(|w| (w.at, w.scratch_off));
    let mut bridged_gap_total: u64 = 0;
    let large_gap_budget = (max_total_gap * 3) / 4;
    for (idx, &w) in writes.iter().enumerate() {
        let w_end = w.at + u64::from(w.len);
        let merged = if let Some(last) = out.last_mut() {
            if w.at < last.end {
                if w_end > last.end {
                    last.end = w_end;
                }
                last.count += 1;
                last.has_overlap = true;
                true
            } else if w.at == last.end {
                if w_end - last.start <= max_span {
                    last.end = w_end;
                    last.count += 1;
                    true
                } else {
                    false
                }
            } else {
                let gap = w.at - last.end;
                let gap_cap = if gap <= 64 { max_total_gap } else { large_gap_budget };
                if max_gap > 0
                    && gap <= max_gap
                    && w_end - last.start <= max_span
                    && bridged_gap_total.saturating_add(gap) <= gap_cap
                {
                    let gap_from = heap_start.saturating_add(last.end as usize);
                    let gap_to = heap_start.saturating_add(w.at as usize);
                    if !intersects_sorted(gap_from, gap_to, cards_own) && !intersects_sorted(gap_from, gap_to, written) {
                        bridged_gap_total += gap;
                        last.end = w_end;
                        last.count += 1;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
        } else {
            false
        };
        if !merged {
            out.push(CoalescedBlock { start: w.at, end: w_end, first: idx, count: 1, has_overlap: false });
        }
    }
    let cap = max_span.max(1);
    if out.iter().any(|b| b.end - b.start > cap) {
        let mut split = Vec::with_capacity(out.len());
        for b in out.drain(..) {
            if b.end - b.start <= cap {
                split.push(b);
            } else {
                let mut cur = b.start;
                while cur < b.end {
                    let next = cur.saturating_add(cap).min(b.end);
                    split.push(CoalescedBlock {
                        start: cur,
                        end: next,
                        first: b.first,
                        count: b.count,
                        has_overlap: b.has_overlap,
                    });
                    cur = next;
                }
            }
        }
        *out = split;
    }
}

fn assemble_block(
    span_start: u64,
    span_end: u64,
    group: &mut [SmallWrite],
    scratch: &[u8],
    out: &mut Vec<u8>,
    mut read_gap: impl FnMut(u64, &mut [u8]),
) {
    let block_len = (span_end - span_start) as usize;
    out.resize(block_len, 0);
    if group.len() > 1 && !group.is_sorted_by_key(|w| w.at) {
        group.sort_unstable_by_key(|w| w.at);
    }
    let mut cursor = span_start;
    for w in group.iter() {
        let a = w.at.max(span_start);
        let b = (w.at + u64::from(w.len)).min(span_end);
        if a >= b {
            continue;
        }
        if a > cursor {
            let gap_len = (a - cursor) as usize;
            let dst_off = (cursor - span_start) as usize;
            read_gap(cursor, &mut out[dst_off..dst_off + gap_len]);
        }
        if b > cursor {
            cursor = b;
        }
    }
    if cursor < span_end {
        let gap_len = (span_end - cursor) as usize;
        let dst_off = (cursor - span_start) as usize;
        read_gap(cursor, &mut out[dst_off..dst_off + gap_len]);
    }
    if group.len() > 1 {
        group.sort_unstable_by_key(|w| w.scratch_off);
    }
    for w in group.iter() {
        let a = w.at.max(span_start);
        let b = (w.at + u64::from(w.len)).min(span_end);
        if a >= b {
            continue;
        }
        let dst_off = (a - span_start) as usize;
        let trim = (a - w.at) as usize;
        let len = (b - a) as usize;
        let src_off = w.scratch_off as usize + trim;
        out[dst_off..dst_off + len].copy_from_slice(&scratch[src_off..src_off + len]);
    }
}

fn compact_pending_writes(pending: &mut [SmallWrite], scratch: &mut Vec<u8>) {
    if pending.is_empty() {
        scratch.clear();
        return;
    }
    pending.sort_unstable_by_key(|w| w.scratch_off);
    let mut new_off = 0usize;
    for w in pending.iter_mut() {
        let old_off = w.scratch_off as usize;
        let len = w.len as usize;
        if old_off != new_off {
            scratch.copy_within(old_off..old_off + len, new_off);
        }
        w.scratch_off = new_off as u32;
        new_off += len;
    }
    scratch.truncate(new_off);
}

fn pending_conflicts(
    pending: &[SmallWrite],
    min_at: u64,
    max_end: u64,
    rel_from: u64,
    rel_to: u64,
    pad: u64,
) -> bool {
    let lo = rel_from.saturating_sub(pad);
    let hi = rel_to.saturating_add(pad);
    if lo >= max_end || hi <= min_at {
        return false;
    }
    pending.iter().any(|w| w.at < hi && w.at + u64::from(w.len) > lo)
}

fn retain_unflushed_writes(writes: &mut Vec<SmallWrite>, first_unflushed: usize) {
    writes.drain(..first_unflushed);
}

fn small_lanes_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = coalesce_on() && !leila_core::switch::off("LEILA_HEAP_SMALL_LANES");
        if on {
            tracing::info!(
                lanes = LANES.len(),
                "the fed graphics heap: small writes buffered in a queue a thread (LEILA_HEAP_SMALL_LANES)"
            );
        }
        on
    })
}

fn lanes_free_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = small_lanes_on() && leila_core::switch::on("LEILA_HEAP_LANES_FREE");
        if on {
            tracing::info!("the fed graphics heap: large writes taken with the lock let go, lanes held only to swap (LEILA_HEAP_LANES_FREE=1)");
        }
        on
    });
    configured != (crate::flip::on(crate::flip::LANES_FREE) && small_lanes_on())
}

pub(crate) fn flip_idle() -> Option<&'static str> {
    if !small_lanes_on() {
        Some("small writes do not go through lanes")
    } else {
        direct::in_use().then_some("announcements are written in place (LEILA_HEAP_DIRECT)")
    }
}

fn lock_lane(lanes: &'static [Lane; LANE_COUNT], mine: usize, free: bool) -> std::sync::MutexGuard<'static, LaneHeld> {
    if free {
        for i in 0..LANE_COUNT {
            match lanes[(mine + i) % LANE_COUNT].0.try_lock() {
                Ok(lane) => return lane,
                Err(std::sync::TryLockError::Poisoned(e)) => return e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {}
            }
        }
    }
    lanes[mine % LANE_COUNT].0.lock().unwrap_or_else(|e| e.into_inner())
}

fn swap_lanes(lanes: &'static [Lane; LANE_COUNT], spare: &mut Vec<LaneHeld>, taken: impl FnOnce()) {
    spare.resize_with(LANE_COUNT, LaneHeld::default);
    let mut held: Vec<_> = lanes.iter().map(|l| l.0.lock().unwrap_or_else(|e| e.into_inner())).collect();
    taken();
    for (lane, s) in held.iter_mut().zip(spare.iter_mut()) {
        std::mem::swap(&mut **lane, s);
    }
}

static LANES_SPARE: Mutex<Vec<LaneHeld>> = Mutex::new(Vec::new());

#[derive(Clone, Copy)]
struct LaneWrite {
    seq: u64,
    address: usize,
    off: u32,
    len: u32,
}

#[derive(Default)]
struct LaneHeld {
    writes: Vec<LaneWrite>,
    bytes: Vec<u8>,
    counts: [u64; 2 * EVENTS],
}

#[repr(align(128))]
struct Lane(Mutex<LaneHeld>);

const LANE_COUNT: usize = 16;
const LANE_MAX_WRITES: usize = 2048;
const LANE_MAX_BYTES: usize = 512 << 10;

static LANES: [Lane; LANE_COUNT] = [const {
    Lane(Mutex::new(LaneHeld { writes: Vec::new(), bytes: Vec::new(), counts: [0; 2 * EVENTS] }))
}; LANE_COUNT];
static LANE_SEQ: AtomicU64 = AtomicU64::new(0);
static LANES_PENDING: AtomicBool = AtomicBool::new(false);

fn my_lane() -> usize {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    thread_local! {
        static MINE: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    }
    MINE.with(|m| {
        if m.get() == usize::MAX {
            m.set(NEXT.fetch_add(1, Ordering::Relaxed) % LANE_COUNT);
        }
        m.get()
    })
}

fn written_lane(address: usize, end: usize, event: Event, start: usize, stop: usize) -> bool {
    if stop == 0 || !small_lanes_on() || direct::in_use() || check_active() {
        return false;
    }
    let (from, to) = (address.max(start), end.min(stop));
    if from >= to {
        return true;
    }
    let len = to - from;
    if len > SMALL_MAX {
        return false;
    }
    if CARDS_OWN_ANY.load(Ordering::Acquire)
        && cards_own_mine(|own| {
            own.is_some_and(|own| {
                let i = own.partition_point(|&(_, b)| b <= from);
                own.get(i).is_some_and(|&(a, _)| a < to)
            })
        })
    {
        return false;
    }
    let mut lane = lock_lane(&LANES, my_lane(), lanes_free_on());
    if lane.writes.len() >= LANE_MAX_WRITES || lane.bytes.len() + len > LANE_MAX_BYTES {
        return false;
    }
    let seq = LANE_SEQ.fetch_add(1, Ordering::AcqRel);
    let off = lane.bytes.len();
    lane.bytes.resize(off + len, 0);
    take(from, unsafe { lane.bytes.as_mut_ptr().add(off) }, len);
    lane.writes.push(LaneWrite { seq, address: from, off: off as u32, len: len as u32 });
    lane.counts[2 * event as usize] += 1;
    lane.counts[2 * event as usize + 1] += len as u64;
    if !LANES_PENDING.load(Ordering::Relaxed) {
        LANES_PENDING.store(true, Ordering::Release);
    }
    true
}

impl Feed {
    fn absorb_lanes(&mut self) {
        if !LANES_PENDING.load(Ordering::Acquire) {
            return;
        }
        let taken = || {
            QUEUED.store(true, Ordering::Release);
            LANES_PENDING.store(false, Ordering::Release);
        };
        if lanes_free_on() {
            let mut spare = LANES_SPARE.lock().unwrap_or_else(|e| e.into_inner());
            swap_lanes(&LANES, &mut spare, taken);
            self.absorb(&mut spare.iter_mut().collect::<Vec<_>>());
        } else {
            let mut held: Vec<_> = LANES.iter().map(|l| l.0.lock().unwrap_or_else(|e| e.into_inner())).collect();
            taken();
            self.absorb(&mut held.iter_mut().map(|l| &mut **l).collect::<Vec<_>>());
        }
    }

    fn absorb(&mut self, lanes: &mut [&mut LaneHeld]) {
        let range = self.heap.as_ref().map(|h| (h.start, h.end));
        count_small(lanes.iter().map(|l| l.writes.len()).sum(), lanes.iter().map(|l| l.bytes.len()).sum());
        let mut order: Vec<(u64, u32, u32)> = Vec::with_capacity(lanes.iter().map(|l| l.writes.len()).sum());
        for (i, lane) in lanes.iter().enumerate() {
            order.extend(lane.writes.iter().enumerate().map(|(j, w)| (w.seq, i as u32, j as u32)));
        }
        order.sort_unstable_by_key(|&(seq, ..)| seq);
        if let Some((start, end)) = range {
            for &(_, i, j) in &order {
                let lane = &lanes[i as usize];
                let w = lane.writes[j as usize];
                if w.address < start || w.address + w.len as usize > end {
                    continue;
                }
                let scratch_off = self.scratch.len();
                self.scratch.extend_from_slice(&lane.bytes[w.off as usize..(w.off + w.len) as usize]);
                let at = (w.address - start) as u64;
                self.pending_min_at = self.pending_min_at.min(at);
                self.pending_max_end = self.pending_max_end.max(at + u64::from(w.len));
                self.pending_small.push(SmallWrite { at, scratch_off: scratch_off as u32, len: w.len });
            }
        }
        for lane in lanes.iter_mut() {
            lane.writes.clear();
            lane.bytes.clear();
            for (i, n) in lane.counts.iter_mut().enumerate() {
                if *n != 0 {
                    count(if range.is_some() { i } else { DROPPED + i % 2 }, *n);
                    *n = 0;
                }
            }
        }
    }

    fn reset_pending_bounds(&mut self) {
        self.pending_min_at = u64::MAX;
        self.pending_max_end = 0;
    }

    fn recompute_pending_bounds(&mut self) {
        self.reset_pending_bounds();
        for w in &self.pending_small {
            self.pending_min_at = self.pending_min_at.min(w.at);
            self.pending_max_end = self.pending_max_end.max(w.at + u64::from(w.len));
        }
    }

    fn flush_pending(&mut self, made: &mut Option<Made>) -> Result<(), Want> {
        if self.pending_small.is_empty() {
            return Ok(());
        }
        let Some(heap) = &self.heap else {
            self.pending_small.clear();
            self.reset_pending_bounds();
            self.scratch.clear();
            return Ok(());
        };
        let heap_start = heap.start;
        let check_on_now = {
            #[cfg(feature = "diagnostics")]
            {
                self.model.is_some()
            }
            #[cfg(not(feature = "diagnostics"))]
            {
                false
            }
        };
        let written = CARD_WRITTEN.read().unwrap_or_else(|e| e.into_inner());
        let max_gap = if self.cards_own.is_empty() || check_on_now || written.full || window::on() { 0 } else { COALESCE_GAP };
        let mut writes = std::mem::take(&mut self.pending_small);
        let mut blocks = std::mem::take(&mut self.coalesced_blocks);
        coalesce_spans_into(
            &mut writes,
            heap_start,
            &self.cards_own,
            &written.ranges,
            max_gap,
            MAX_SPAN_BYTES,
            MAX_BRIDGED_GAP_BYTES,
            &mut blocks,
        );
        drop(written);
        let mut in_place = false;
        for block in &blocks {
            let block_len = (block.end - block.start) as usize;
            let place = self.window_place(block.start as usize, block.end as usize, false);
            in_place |= place.is_some();
            let cut = match place {
                Some(data) => Ok((data, None)),
                None => self.staging.cut_from(block_len as u64, made).map(|p| (p.data, Some(p))),
            };
            let (data, piece) = match cut {
                Ok(p) => p,
                Err(want) => {
                    retain_unflushed_writes(&mut writes, block.first);
                    self.pending_small = writes;
                    self.recompute_pending_bounds();
                    blocks.clear();
                    self.coalesced_blocks = blocks;
                    window::landed();
                    return Err(want);
                }
            };
            let group = &mut writes[block.first..block.first + block.count];
            if !block.has_overlap {
                let mut cursor = block.start;
                for w in group.iter() {
                    if w.at > cursor {
                        let gap_len = (w.at - cursor) as usize;
                        let dst_off = (cursor - block.start) as usize;
                        pages::forget(heap_start + cursor as usize, heap_start + w.at as usize);
                        take(heap_start + cursor as usize, unsafe { data.add(dst_off) }, gap_len);
                    }
                    let dst_off = (w.at - block.start) as usize;
                    let len = w.len as usize;
                    unsafe {
                        std::ptr::copy_nonoverlapping(self.scratch.as_ptr().add(w.scratch_off as usize), data.add(dst_off), len);
                    }
                    cursor = w.at + u64::from(w.len);
                }
            } else {
                assemble_block(block.start, block.end, group, &self.scratch, &mut self.block_buf, |gap_at, dst| {
                    pages::forget(heap_start + gap_at as usize, heap_start + gap_at as usize + dst.len());
                    take(heap_start + gap_at as usize, dst.as_mut_ptr(), dst.len());
                });
                unsafe {
                    std::ptr::copy_nonoverlapping(self.block_buf.as_ptr(), data, block_len);
                }
            }
            if let Some(Piece { buffer, offset, arena, .. }) = piece {
                self.push_queued(buffer, offset, arena, block.start, block_len as u64);
            }
        }
        if in_place {
            window::landed();
        }
        writes.clear();
        if writes.capacity() > 65536 {
            writes.shrink_to(65536);
        }
        self.pending_small = writes;
        self.reset_pending_bounds();
        blocks.clear();
        if blocks.capacity() > 65536 {
            blocks.shrink_to(65536);
        }
        self.coalesced_blocks = blocks;
        self.scratch.clear();
        if self.scratch.capacity() > SCRATCH_CAP {
            self.scratch.shrink_to(SCRATCH_CAP / 2);
        }
        if self.block_buf.capacity() > MAX_SPAN_BYTES as usize {
            self.block_buf.clear();
            self.block_buf.shrink_to(65536);
        }
        Ok(())
    }

    fn push_queued(&mut self, buffer: ID3D12Resource, offset: u64, arena: Option<usize>, at: u64, len: u64) {
        if early_on() {
            QUEUED_BYTES.fetch_add(len, Ordering::Relaxed);
        }
        self.window_queued(at, len, false);
        let seq = next_seq();
        let merged = merge_if_next(&mut self.queued, seq, |q| q.seq, |prev| {
            if prev.buffer == buffer
                && let Some(merged_len) =
                    can_coalesce_span(prev.arena, prev.offset, prev.at, prev.len, prev.pieces, arena, offset, at, len)
            {
                prev.len = merged_len;
                prev.pieces += 1;
                true
            } else {
                false
            }
        });
        if merged {
            return;
        }
        let was_empty = self.queued.is_empty();
        self.queued.push(Queued { seq, buffer, offset, arena, at, len, pieces: 1 });
        if was_empty {
            QUEUED.store(true, Ordering::Release);
        }
    }

    fn queue(
        &mut self,
        start: usize,
        from: usize,
        to: usize,
        made: &mut Option<Made>,
        defer: Option<&mut Vec<Pending>>,
        order: &mut Option<std::sync::MutexGuard<'static, ()>>,
    ) -> Result<(), Want> {
        let byte_len = to - from;
        debug_assert!(byte_len > 0);
        let coalescing = coalesce_on() && !direct::in_use() && !check_active();
        if coalescing {
            self.absorb_lanes();
        }
        if coalescing && byte_len <= SMALL_MAX {
            if pending_over_cap(self.pending_small.len(), self.scratch.len(), byte_len) {
                self.flush_pending(made)?;
            }
            count_small(1, byte_len);
            let scratch_off = self.scratch.len();
            self.scratch.resize(scratch_off + byte_len, 0);
            take(from, unsafe { self.scratch.as_mut_ptr().add(scratch_off) }, byte_len);
            let at = (from - start) as u64;
            self.pending_min_at = self.pending_min_at.min(at);
            self.pending_max_end = self.pending_max_end.max(at + byte_len as u64);
            self.pending_small.push(SmallWrite {
                at,
                scratch_off: scratch_off as u32,
                len: byte_len as u32,
            });
            if self.pending_small.len() == 1 {
                QUEUED.store(true, Ordering::Release);
            }
            return Ok(());
        }
        let rel_from = (from - start) as u64;
        let rel_to = (to - start) as u64;
        let pad = if self.cards_own.is_empty() { 0 } else { COALESCE_GAP };
        if coalescing
            && !self.pending_small.is_empty()
            && pending_conflicts(
                &self.pending_small,
                self.pending_min_at,
                self.pending_max_end,
                rel_from,
                rel_to,
                pad,
            )
        {
            self.flush_pending(made)?;
        }
        let len = byte_len as u64;
        if coalescing && let Some(dst) = self.window_place(from - start, to - start, true) {
            take_up(from, dst, byte_len);
            window::landed();
            return Ok(());
        }
        if let Some(dst) = direct::place(from - start, to - start) {
            if order.is_none() {
                *order = Some(direct::write_order());
            }
            #[cfg(feature = "diagnostics")]
            if let Some(model) = &mut self.model {
                let beside = &mut model[from - start..to - start];
                take(from, beside.as_mut_ptr(), to - from);
                unsafe { std::ptr::copy_nonoverlapping(beside.as_ptr(), dst, to - from) };
                std::sync::atomic::fence(Ordering::SeqCst);
                return Ok(());
            }
            match defer {
                Some(pending) if outside_lock() => {
                    let generation = GENERATION.load(Ordering::Relaxed) & 1;
                    WRITING[generation].fetch_add(1, Ordering::AcqRel);
                    pending.push(Pending { src: from, dst, len: to - from, writer: &WRITING[generation], fence: true });
                }
                _ => {
                    take(from, dst, to - from);
                    std::sync::atomic::fence(Ordering::SeqCst);
                }
            }
            return Ok(());
        }
        let Piece { buffer, offset, data, arena, .. } = self.staging.cut_from(len, made)?;
        direct::queued(from - start, to - start);
        #[cfg(feature = "diagnostics")]
        if let Some(model) = &mut self.model {
            let beside = &mut model[from - start..to - start];
            take(from, beside.as_mut_ptr(), to - from);
            unsafe { std::ptr::copy_nonoverlapping(beside.as_ptr(), data, to - from) };
            self.push_queued(buffer, offset, arena, (from - start) as u64, len);
            return Ok(());
        }
        match defer {
            Some(pending) if outside_lock() || split::inside() || lanes_free_on() => {
                let generation = GENERATION.load(Ordering::Relaxed) & 1;
                WRITING[generation].fetch_add(1, Ordering::AcqRel);
                pending.push(Pending { src: from, dst: data, len: to - from, writer: &WRITING[generation], fence: false });
            }
            _ => take_up(from, data, to - from),
        }
        self.push_queued(buffer, offset, arena, (from - start) as u64, len);
        Ok(())
    }
}

static SEQ: AtomicU64 = AtomicU64::new(0);

fn next_seq() -> u64 {
    SEQ.fetch_add(1, Ordering::Relaxed)
}

fn merge_if_next<T>(queue: &mut [T], seq: u64, seq_of: impl Fn(&T) -> u64, merge: impl FnOnce(&mut T) -> bool) -> bool {
    match queue.last_mut() {
        Some(prev) if seq_of(prev) + 1 == seq => merge(prev),
        _ => false,
    }
}

const SHARDS_MADE: usize = 8;
const ACTIVE_SHARDS: usize = if SHARDS_MADE < MAX_SHARDS { SHARDS_MADE } else { MAX_SHARDS };

struct Shard {
    staging: Staging,
    queued: Vec<Queued>,
    counts: [u64; 2 * EVENTS + 6],
}

#[repr(align(128))]
struct ShardWriting([std::sync::atomic::AtomicUsize; 2]);

static SHARD_WRITING: [ShardWriting; MAX_SHARDS] =
    [const { ShardWriting([const { std::sync::atomic::AtomicUsize::new(0) }; 2]) }; MAX_SHARDS];
const MAX_SHARDS: usize = 32;

static CARDS_OWN_ANY: AtomicBool = AtomicBool::new(false);

fn shards() -> &'static [Mutex<Shard>] {
    static SHARDS: OnceLock<Box<[Mutex<Shard>]>> = OnceLock::new();
    SHARDS.get_or_init(|| {
        let n = SHARDS_MADE.min(MAX_SHARDS);
        tracing::info!(shards = n, "the fed graphics heap: announcements through shards of their own");
        (0..n)
            .map(|_| {
                Mutex::new(Shard {
                    staging: Staging::new("upload memory of the fed graphics heap", uploads_made),
                    queued: Vec::new(),
                    counts: [0; 2 * EVENTS + 6],
                })
            })
            .collect()
    })
}

fn my_shard(shards: &'static [Mutex<Shard>]) -> (usize, &'static Mutex<Shard>) {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    thread_local! {
        static MINE: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    }
    let i = MINE.with(|m| {
        if m.get() == usize::MAX {
            m.set(NEXT.fetch_add(1, Ordering::Relaxed));
        }
        m.get()
    });
    let i = i % shards.len();
    (i, &shards[i])
}

static CARDS_OWN: std::sync::RwLock<Option<Arc<Vec<(usize, usize)>>>> = std::sync::RwLock::new(None);

static CARDS_OWN_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn cards_own_mine<R>(f: impl FnOnce(Option<&[(usize, usize)]>) -> R) -> R {
    thread_local! {
        static MINE: std::cell::RefCell<(u64, Option<Arc<Vec<(usize, usize)>>>)> = const { std::cell::RefCell::new((0, None)) };
    }
    let generation = CARDS_OWN_GEN.load(Ordering::Acquire);
    MINE.with(|m| {
        let mut m = m.borrow_mut();
        if m.0 != generation {
            m.1 = CARDS_OWN.read().unwrap_or_else(|e| e.into_inner()).clone();
            m.0 = generation;
        }
        f(m.1.as_deref().map(Vec::as_slice))
    })
}

fn written_sharded(address: usize, end: usize, event: Event, start: usize, stop: usize) -> bool {
    if !outside_lock() {
        return false;
    }
    let shards = shards();
    if shards.is_empty() {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    if check_on() {
        return false;
    }
    if stop == 0 {
        return false;
    }
    let (from, to) = (address.max(start), end.min(stop));
    if from >= to {
        return true;
    }
    let split = if CARDS_OWN_ANY.load(Ordering::Acquire) {
        cards_own_mine(|own| {
            let own = own?;
            let i = own.partition_point(|&(_, b)| b <= from);
            own.get(i).is_some_and(|&(a, _)| a < to).then(|| outside(from, to, own))
        })
    } else {
        None
    };
    let mut single = OutsidePieces::new();
    single.push((from, to));
    let pieces = split.as_ref().unwrap_or(&single);
    let kept: usize = (0..pieces.len()).map(|i| {
        let (a, b) = pieces.get(i).expect("an index below the length");
        b - a
    }).sum();
    if kept < to - from {
        count(REFUSED, 1);
        count(REFUSED + 1, (to - from - kept) as u64);
    }
    let (index, shard) = my_shard(shards);
    let writing = &SHARD_WRITING[index].0;
    let early = early_on();
    let mut made: Option<Made> = None;
    let mut pending: [Option<Pending>; 4] = [const { None }; 4];
    let mut i = 0;
    while i < pieces.len() {
        let mut want = None;
        let mut n = 0;
        let mut order: Option<std::sync::MutexGuard<'static, ()>> = None;
        {
            let mut s = shard.lock().unwrap_or_else(|e| e.into_inner());
            let mut queued_any = false;
            while i < pieces.len() && n < pending.len() {
                let (a, b) = pieces.get(i).expect("an index below the length");
                if let Some(dst) = direct::place(a - start, b - start) {
                    if order.is_none() {
                        order = Some(direct::write_order());
                    }
                    let generation = GENERATION.load(Ordering::Relaxed) & 1;
                    writing[generation].fetch_add(1, Ordering::AcqRel);
                    pending[n] = Some(Pending { src: a, dst, len: b - a, writer: &writing[generation], fence: true });
                    n += 1;
                    i += 1;
                    s.counts[2 * event as usize] += 1;
                    s.counts[2 * event as usize + 1] += (b - a) as u64;
                    continue;
                }
                match s.staging.cut_from((b - a) as u64, &mut made) {
                    Ok(Piece { buffer, offset, data, arena, .. }) => {
                        let generation = GENERATION.load(Ordering::Relaxed) & 1;
                        writing[generation].fetch_add(1, Ordering::AcqRel);
                        let (at, len) = ((a - start) as u64, (b - a) as u64);
                        direct::queued(a - start, b - start);
                        if early {
                            QUEUED_BYTES.fetch_add(len, Ordering::Relaxed);
                        }
                        let seq = next_seq();
                        let merged = merge_if_next(&mut s.queued, seq, |q| q.seq, |prev| {
                            if prev.buffer == buffer
                                && let Some(merged) = can_coalesce_span(
                                    prev.arena, prev.offset, prev.at, prev.len, prev.pieces, arena, offset, at, len,
                                )
                            {
                                prev.len = merged;
                                prev.pieces += 1;
                                true
                            } else {
                                false
                            }
                        });
                        if !merged {
                            s.queued.push(Queued { seq, buffer, offset, arena, at, len, pieces: 1 });
                        }
                        queued_any = true;
                        pending[n] = Some(Pending { src: a, dst: data, len: b - a, writer: &writing[generation], fence: false });
                        n += 1;
                        i += 1;
                        s.counts[2 * event as usize] += 1;
                        s.counts[2 * event as usize + 1] += (b - a) as u64;
                    }
                    Err(w) => {
                        want = Some(w);
                        break;
                    }
                }
            }
            if queued_any && !QUEUED.load(Ordering::Relaxed) {
                QUEUED.store(true, Ordering::Release);
            }
        }
        for p in pending.iter_mut().take(n) {
            if let Some(p) = p.take() {
                p.take();
            }
        }
        drop(order);
        drop(made.take());
        if let Some(w) = want {
            match w.make() {
                Some(m) => made = Some(m),
                None => {
                    no_upload_memory();
                    if let Some((a, _)) = pieces.get(i) {
                        crate::uploadretry::heap(a, to, event);
                    }
                    return true;
                }
            }
        }
    }
    true
}

fn take_all(number: u64, feed_queued: &mut Vec<Queued>) -> usize {
    let shards = shards();
    let mut held: Vec<std::sync::MutexGuard<'static, Shard>> = shards.iter().map(|m| m.lock().unwrap_or_else(|e| e.into_inner())).collect();
    if early_on() {
        QUEUED_BYTES.store(0, Ordering::Relaxed);
    }
    let generation = next_generation();
    let mut queues = Vec::with_capacity(held.len());
    for s in held.iter_mut() {
        let q = std::mem::take(&mut s.queued);
        take_queued_pieces(&q, |x| (x.arena, x.pieces), |arena| s.staging.taken(arena, number));
        queues.push(q);
    }
    if direct::in_use() {
        for q in feed_queued.iter().chain(queues.iter().flatten()) {
            direct::sent(q.at, q.len, number);
        }
    }
    drop(held);
    merge_in_seq(feed_queued, queues, |q| q.seq);
    generation
}

fn merge_in_seq<T>(into: &mut Vec<T>, queues: impl IntoIterator<Item = Vec<T>>, seq: impl Fn(&T) -> u64) {
    let mut any = false;
    for q in queues {
        any |= !q.is_empty();
        into.extend(q);
    }
    if any {
        into.sort_unstable_by_key(|x| seq(x));
    }
}

struct Pending {
    src: usize,
    dst: *mut u8,
    len: usize,
    writer: &'static std::sync::atomic::AtomicUsize,
    fence: bool,
}

impl Pending {
    fn take(self) {
        take_up(self.src, self.dst, self.len);
        if self.fence {
            std::sync::atomic::fence(Ordering::SeqCst);
        }
        self.writer.fetch_sub(1, Ordering::Release);
    }
}

fn outside_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !coalesce_on()
            && (std::env::var_os("LEILA_OPT_FEED_UNLOCKED").is_none()
                || leila_core::switch::on("LEILA_OPT_FEED_UNLOCKED"));
        if !on {
            tracing::info!("the fed graphics heap: bytes taken under the feed's lock (LEILA_OPT_FEED_UNLOCKED=0), no shards");
        }
        on
    })
}

static GENERATION: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static WRITING: [std::sync::atomic::AtomicUsize; 2] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 2];

fn next_generation() -> usize {
    GENERATION.fetch_add(1, Ordering::Relaxed) & 1
}

fn writers_done(generation: usize) {
    let mut spins = 0u32;
    let busy = || {
        WRITING[generation].load(Ordering::Acquire) != 0
            || SHARD_WRITING[..ACTIVE_SHARDS].iter().any(|w| w.0[generation].load(Ordering::Acquire) != 0)
    };
    let mut since = None;
    while busy() {
        spins += 1;
        if spins < 64 {
            std::hint::spin_loop();
        } else {
            since.get_or_insert_with(std::time::Instant::now);
            std::thread::yield_now();
        }
    }
    if let Some(since) = since {
        waited_long(since.elapsed());
    }
}

const LONG_WAIT: std::time::Duration = std::time::Duration::from_millis(2);

fn waited_long(waited: std::time::Duration) {
    if waited < LONG_WAIT {
        return;
    }
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            waited_ms = waited.as_secs_f64() * 1e3,
            "the fed graphics heap: a submission waited for title threads still copying (said once;              LEILA_OPT_FEED_UNLOCKED=0 takes the bytes under the lock instead, with no wait)"
        );
    });
}

fn no_upload_memory() {
    static SAID: std::sync::Once = std::sync::Once::new();
    pages::NOT_SENT.fetch_add(1, Ordering::AcqRel);
    SAID.call_once(|| tracing::warn!("the fed graphics heap: no upload memory; a range did not go up (said once)"));
}

pub(crate) fn fill(shadow: &Arc<Shadow>) -> bool {
    let (start, len) = shadow.span();
    let (start, end) = (start as usize, (start + len) as usize);
    let mut made: Option<Made> = None;
    loop {
        let mut order: Option<std::sync::MutexGuard<'static, ()>> = None;
        let mut feed = feed();
        if feed.heap.is_some() {
            drop(feed);
            drop(made);
            return false;
        }
        #[cfg(feature = "diagnostics")]
        if check_on() {
            feed.model = Some(vec![0; end - start]);
        }
        if let Err(want) = feed.queue(start, start, end, &mut made, None, &mut order) {
            #[cfg(feature = "diagnostics")]
            {
                feed.model = None;
            }
            drop(feed);
            drop(made.take());
            match want.make() {
                Some(m) => {
                    made = Some(m);
                    continue;
                }
                None => {
                    no_upload_memory();
                    return false;
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        if check_on() {
            tracing::debug!(
                "the fed graphics heap's check (LEILA_HEAP_CHECK=1): title memory against what went up, at each flip and at \
                 each list's submission over the ranges its binds read"
            );
        }
        feed.heap = Some(Heap { start, end, shadow: shadow.clone() });
        if let Some(map) = shadow.fed_mapping().filter(|_| shadow.fed_in_window()) {
            feed.window_starts(map, end - start);
        } else if let Some(map) = shadow.fed_mapping() {
            direct::start(map, end - start);
            tracing::info!(
                "the fed graphics heap in card memory the CPU maps (LEILA_HEAP_DIRECT): announcements written in place, \
                 not through the copy queue, once the first fill has run"
            );
        }
        let _ = FED.set(shadow.clone());
        RANGE[0].store(start as u64, Ordering::Release);
        RANGE[1].store(end as u64, Ordering::Release);
        drop(feed);
        drop(made);
        tracing::info!(
            "the title's graphics heap {start:#x}+{len:#x}: one buffer in the card's memory, fed from title memory at the \
             title's announcements through the copy queue; nothing compared, nothing fetched back, no guards"
        );
        return true;
    }
}

pub(crate) fn holding(start: u64, len: u64) -> Option<Arc<Shadow>> {
    holds(start, len).then(|| FED.get().cloned()).flatten()
}

pub(crate) fn holds(at: u64, len: u64) -> bool {
    let end = RANGE[1].load(Ordering::Acquire);
    end != 0 && at >= RANGE[0].load(Ordering::Acquire) && at.saturating_add(len) <= end
}

static FED: OnceLock<Arc<Shadow>> = OnceLock::new();

pub(crate) fn copy_holding(at: u64, len: u64) -> Option<&'static Arc<Shadow>> {
    if !holds(at, len) {
        return None;
    }
    FED.get()
}

pub(crate) fn card_buffer() -> Option<(ID3D12Resource, u64, u64)> {
    let end = RANGE[1].load(Ordering::Acquire);
    if end == 0 {
        return None;
    }
    let start = RANGE[0].load(Ordering::Acquire);
    let fed = FED.get()?;
    Some((fed.buffer.clone(), start, end - start))
}

const OUTSIDE_INLINE: usize = 4;

struct OutsidePieces {
    inline: [(usize, usize); OUTSIDE_INLINE],
    inline_len: usize,
    spilled: Vec<(usize, usize)>,
}

impl OutsidePieces {
    #[inline]
    fn new() -> Self {
        Self { inline: [(0, 0); OUTSIDE_INLINE], inline_len: 0, spilled: Vec::new() }
    }

    #[inline]
    fn push(&mut self, piece: (usize, usize)) {
        if self.inline_len < OUTSIDE_INLINE {
            self.inline[self.inline_len] = piece;
            self.inline_len += 1;
        } else {
            self.spilled.push(piece);
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.inline_len + self.spilled.len()
    }

    #[inline]
    fn get(&self, i: usize) -> Option<(usize, usize)> {
        if i < self.inline_len {
            Some(self.inline[i])
        } else {
            self.spilled.get(i - self.inline_len).copied()
        }
    }

    #[cfg(any(feature = "diagnostics", test))]
    fn iter(&self) -> impl Iterator<Item = &(usize, usize)> {
        self.inline[..self.inline_len].iter().chain(self.spilled.iter())
    }
}

struct OutsideIntoIter {
    inline: [(usize, usize); OUTSIDE_INLINE],
    inline_idx: usize,
    inline_len: usize,
    spilled: std::vec::IntoIter<(usize, usize)>,
}

impl Iterator for OutsideIntoIter {
    type Item = (usize, usize);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.inline_idx < self.inline_len {
            let item = self.inline[self.inline_idx];
            self.inline_idx += 1;
            Some(item)
        } else {
            self.spilled.next()
        }
    }
}

impl IntoIterator for OutsidePieces {
    type Item = (usize, usize);
    type IntoIter = OutsideIntoIter;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        OutsideIntoIter {
            inline: self.inline,
            inline_idx: 0,
            inline_len: self.inline_len,
            spilled: self.spilled.into_iter(),
        }
    }
}

fn outside(from: usize, to: usize, skip: &[(usize, usize)]) -> OutsidePieces {
    let mut out = OutsidePieces::new();
    if from >= to {
        return out;
    }
    if skip.is_empty() || to <= skip[0].0 || from >= skip[skip.len() - 1].1 {
        out.push((from, to));
        return out;
    }
    let mut at = from;
    for &(a, b) in skip {
        if b <= at {
            continue;
        }
        if a >= to {
            break;
        }
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
        if at >= to {
            break;
        }
    }
    if at < to {
        out.push((at, to));
    }
    out
}

pub fn written(address: usize, len: usize, event: Event) {
    announced(address, len, event, false);
}

pub fn frame_heap_written(address: usize, len: usize) {
    announced(address, len, Event::WriteBack, true);
}

pub fn frame_heaps_in_place() -> bool {
    lent::frames_on() || crate::traffic::same_on()
}

fn announced(address: usize, len: usize, event: Event, frame_heap: bool) {
    if len == 0 || !on() {
        return;
    }
    let end = address.saturating_add(len);
    let stop = RANGE[1].load(Ordering::Acquire) as usize;
    let start = if stop == 0 { 0 } else { RANGE[0].load(Ordering::Acquire) as usize };
    if stop != 0 && (address >= stop || end <= start) {
        return;
    }
    pages::forget(address, end);
    if matches!(event, Event::WriteBack | Event::TransientRelease)
        && crate::inplace::on()
        && written_in_place(address, end, event)
    {
        return;
    }
    if crate::traffic::same_on() && stop != 0 && address >= start && end <= stop {
        crate::traffic::seen(event as usize, address, len);
        blocks::seen(event, address, len);
        if frame_heap {
            blocks::stated(address, len);
        }
    }
    if len > SMALL_MAX
        && stop != 0
        && address >= start
        && end <= stop
        && ((frame_heap && lent::frames_on())
            || (matches!(event, Event::WriteBack | Event::TransientRelease) && lent::all_on()))
        && lent::lend(address, end, event)
    {
        maybe_early();
        return;
    }
    if event == Event::WriteBack
        && stop != 0
        && address >= start
        && end <= stop
        && frozen::on()
        && frozen::freeze(address, end, event)
    {
        maybe_early();
        return;
    }
    if written_lane(address, end, event, start, stop) {
        return;
    }
    if written_sharded(address, end, event, start, stop) {
        maybe_early();
        return;
    }
    let mut at = address;
    let mut made: Option<Made> = None;
    let mut refused = false;
    let mut pending: Vec<Pending> = Vec::new();
    loop {
        let mut order: Option<std::sync::MutexGuard<'static, ()>> = None;
        let mut feed = feed();
        let held = std::time::Instant::now();
        let Some(heap) = &feed.heap else {
            drop(feed);
            drop(made);
            count(DROPPED, 1);
            count(DROPPED + 1, len as u64);
            return;
        };
        let (start, from, to) = (heap.start, at.max(heap.start), end.min(heap.end));
        let mut wanted: Option<(Want, usize)> = None;
        if from < to {
            let pieces = outside(from, to, &feed.cards_own);
            let mut kept = 0;
            for (a, b) in pieces {
                match feed.queue(start, a, b, &mut made, Some(&mut pending), &mut order) {
                    Ok(()) => {
                        kept += b - a;
                        count(2 * event as usize, 1);
                        count(2 * event as usize + 1, (b - a) as u64);
                        #[cfg(feature = "diagnostics")]
                        if let Feed { follow, model: Some(model), .. } = &mut *feed {
                            follow.stated(a, b, event, model, start);
                        }
                    }
                    Err(want) => {
                        wanted = Some((want, a));
                        break;
                    }
                }
            }
            let passed = wanted.as_ref().map_or(to, |w| w.1) - from;
            if kept < passed {
                if !refused {
                    count(REFUSED, 1);
                    refused = true;
                }
                count(REFUSED + 1, (passed - kept) as u64);
            }
        }
        drop(feed);
        count(HELD_US, held.elapsed().as_micros() as u64);
        if split::inside() && pending.iter().all(|p| !p.fence) {
            split::hold(&mut pending);
        }
        for p in pending.drain(..) {
            p.take();
        }
        drop(order);
        drop(made.take());
        let Some((want, a)) = wanted else {
            maybe_early();
            return;
        };
        match want.make() {
            Some(m) => made = Some(m),
            None => {
                no_upload_memory();
                crate::uploadretry::heap(a, end, event);
                return;
            }
        }
        at = a;
    }
}

fn written_in_place(address: usize, end: usize, event: Event) -> bool {
    if direct::in_use() {
        return false;
    }
    let (start, stop) = (RANGE[0].load(Ordering::Acquire) as usize, RANGE[1].load(Ordering::Acquire) as usize);
    if stop == 0 {
        return false;
    }
    let (from, to) = (address.max(start), end.min(stop));
    if from >= to {
        return true;
    }
    #[cfg(feature = "diagnostics")]
    if check_on() {
        return false;
    }
    let mut sources: Vec<crate::inplace::Source> = Vec::new();
    if !crate::inplace::sources(from, to - from, &mut sources) {
        return false;
    }
    let mut feed = feed();
    let Some(heap) = &feed.heap else { return false };
    let (start, stop) = (heap.start, heap.end);
    let (from, to) = (address.max(start), end.min(stop));
    if from >= to {
        return true;
    }
    let mut kept = 0usize;
    {
        let pieces = outside(from, to, &feed.cards_own);
        for (a, b) in pieces {
            for s in sources.iter().filter(|s| s.at < b && s.at + s.len as usize > a) {
                let (lo, hi) = (a.max(s.at), b.min(s.at + s.len as usize));
                let seq = next_seq();
                feed.window_queued((lo - start) as u64, (hi - lo) as u64, true);
                feed.queued.push(Queued {
                    seq,
                    buffer: s.buffer.clone(),
                    offset: s.offset + (lo - s.at) as u64,
                    arena: None,
                    at: (lo - start) as u64,
                    len: (hi - lo) as u64,
                    pieces: 1,
                });
                crate::inplace::counted_in_place((hi - lo) as u64);
                crate::traffic::add(crate::traffic::IN_PLACE, (hi - lo) as u64);
            }
            kept += b - a;
            count(2 * event as usize, 1);
            count(2 * event as usize + 1, (b - a) as u64);
        }
    }
    if kept < to - from {
        count(REFUSED, 1);
        count(REFUSED + 1, (to - from - kept) as u64);
    }
    if kept > 0 {
        QUEUED.store(true, Ordering::Release);
    }
    true
}

pub(crate) fn layer_wrote(at: usize, len: usize) {
    let (start, end) = (RANGE[0].load(Ordering::Acquire) as usize, RANGE[1].load(Ordering::Acquire) as usize);
    if end != 0 && at < end && at.saturating_add(len) > start {
        written(at, len, Event::Layer);
    }
}

pub fn cards_own(ranges: &[(usize, usize)]) {
    let mut own: Vec<(usize, usize)> = ranges.iter().copied().filter(|&(a, b)| a < b).collect();
    own.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(own.len());
    for (a, b) in own {
        match joined.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => joined.push((a, b)),
        }
    }
    {
        let mut shared = CARDS_OWN.write().unwrap_or_else(|e| e.into_inner());
        if shared.as_deref() != Some(&joined) {
            *shared = Some(Arc::new(joined.clone()));
            CARDS_OWN_GEN.fetch_add(1, Ordering::Release);
        }
    }
    CARDS_OWN_ANY.store(!joined.is_empty(), Ordering::Release);
    feed().cards_own = joined;
}

pub fn regions(named: &[Region]) {
    #[cfg(feature = "diagnostics")]
    if check_on() {
        let mut feed = feed();
        if feed.regions.len() != named.len() || feed.regions.iter().zip(named).any(|(a, b)| (a.from, a.to) != (b.from, b.to)) {
            feed.regions = named.to_vec();
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = named;
}

pub fn flipped() {
    if crate::traffic::same_on() {
        blocks::flip();
    }
    #[cfg(feature = "diagnostics")]
    crate::passrec::flip();
    #[cfg(feature = "diagnostics")]
    if check_on() && on() {
        check();
        let flips = FLIPS.fetch_add(1, Ordering::Relaxed) + 1;
        let lines = feed().follow.flipped(flips);
        for line in lines {
            tracing::debug!("{line}");
        }
    }
}

#[cfg(feature = "diagnostics")]
static CHECKED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

#[cfg(feature = "diagnostics")]
fn check() {
    const CHUNK: usize = 1 << 20;
    let feed = feed();
    let (Some(heap), Some(model)) = (&feed.heap, &feed.model) else { return };
    let transient = (TRANSIENT[0].load(Ordering::Relaxed) as usize, TRANSIENT[1].load(Ordering::Relaxed) as usize);
    if transient.0 >= transient.1 {
        return;
    }
    let skip = [transient];
    let mut by_part = vec![0u64; feed.regions.len() + 1];
    let own = |at: usize| {
        let i = feed.cards_own.partition_point(|&(_, b)| b <= at);
        feed.cards_own.get(i).is_some_and(|&(a, _)| a <= at)
    };
    let mut now = vec![0u8; CHUNK];
    let (mut bytes, mut pages, mut in_own, mut unread) = (0u64, 0u64, 0u64, 0u64);
    let mut last_page = usize::MAX;
    let mut first: Vec<(usize, u8, u8)> = Vec::new();
    for (a, b) in outside(heap.start, heap.end, &skip) {
        let mut at = a;
        while at < b {
            let n = (b - at).min(CHUNK);
            let now = &mut now[..n];
            if !crate::safecopy::copy_known(at as *const u8, now.as_mut_ptr(), n) && !crate::host::read_title(at as *const u8, now) {
                unread += n as u64;
                at += n;
                continue;
            }
            let was = &model[at - heap.start..at - heap.start + n];
            if now != was {
                for (i, (&is, &went)) in now.iter().zip(was).enumerate().filter(|(_, (x, y))| x != y) {
                    let address = at + i;
                    bytes += 1;
                    if address >> 12 != last_page {
                        last_page = address >> 12;
                        pages += 1;
                    }
                    in_own += u64::from(own(address));
                    let part = feed.regions.iter().position(|r| (r.from..r.to).contains(&address));
                    by_part[part.unwrap_or(feed.regions.len())] += 1;
                    if first.len() < 16 {
                        first.push((address, went, is));
                    }
                }
            }
            at += n;
        }
    }
    let parts: Vec<String> = by_part
        .iter()
        .enumerate()
        .filter(|(_, n)| **n > 0)
        .map(|(i, n)| format!("{} {n}", feed.regions.get(i).map_or("elsewhere in the heap", |r| r.name)))
        .collect();
    drop(feed);
    for (c, v) in CHECKED.iter().zip([1, bytes, pages, in_own]) {
        c.fetch_add(v, Ordering::Relaxed);
    }
    if bytes > 0 || unread > 0 {
        let first: Vec<String> = first.iter().map(|(a, went, is)| format!("{a:#x} {went:02x}>{is:02x}")).collect();
        tracing::debug!(
            "the fed graphics heap at the flip: {bytes} bytes of title memory differ from what went up, in {pages} pages \
             of 4 KiB, {in_own} of them in the card's own ranges; by part: {}; the first (address, the byte that went \
             up > the byte there now) {}; {unread} bytes could not be read",
            parts.join(", "),
            first.join(", ")
        );
    }
}

#[cfg(feature = "diagnostics")]
static FLIPS: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Program {
    stage: &'static str,
    hash: u64,
}

#[cfg(feature = "diagnostics")]
fn program_words(program: Option<Program>) -> String {
    match program {
        Some(p) => format!("{} {:016x}", p.stage, p.hash),
        None => "no program (a bind outside a stage's roots and tables)".to_owned(),
    }
}

#[cfg(feature = "diagnostics")]
thread_local! {
    static PROGRAM: std::cell::Cell<Option<Program>> = const { std::cell::Cell::new(None) };
    static SUBMITTING: std::cell::Cell<(usize, bool)> = const { std::cell::Cell::new((usize::MAX, false)) };
}

#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Binding(Option<Option<Program>>);

#[cfg(feature = "diagnostics")]
impl Binding {
    pub(crate) fn stage(stage: &'static str, hash: &str) -> Binding {
        if !check_on() {
            return Binding(None);
        }
        let hash = hash.get(..16).and_then(|h| u64::from_str_radix(h, 16).ok()).unwrap_or(0);
        Binding(Some(PROGRAM.replace(Some(Program { stage, hash }))))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Binding {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            PROGRAM.set(before);
        }
    }
}

#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Submitting(Option<usize>);

#[cfg(feature = "diagnostics")]
impl Submitting {
    pub(crate) fn to(queue: usize) -> Submitting {
        if !check_on() {
            return Submitting(None);
        }
        let (before, held) = SUBMITTING.get();
        SUBMITTING.set((queue, held));
        Submitting(Some(before))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Submitting {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            SUBMITTING.set((before, SUBMITTING.get().1));
        }
    }
}

#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Released(Option<bool>);

#[cfg(feature = "diagnostics")]
impl Released {
    pub(crate) fn part() -> Released {
        if !check_on() {
            return Released(None);
        }
        let (queue, before) = SUBMITTING.get();
        SUBMITTING.set((queue, true));
        Released(Some(before))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Released {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            SUBMITTING.set((SUBMITTING.get().0, before));
        }
    }
}

#[cfg(feature = "diagnostics")]
type Asker = (&'static str, Option<Program>);

#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Reads {
    ranges: Vec<(u64, u64, Asker)>,
    seen: std::collections::HashSet<(u64, u64)>,
    recorded: u64,
}

#[cfg(feature = "diagnostics")]
static READS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
#[cfg(feature = "diagnostics")]
mod reads {
    pub(super) const RANGES: usize = 0;
    pub(super) const BYTES: usize = 1;
    pub(super) const DIFFER: usize = 2;
    pub(super) const DIFFER_BYTES: usize = 3;
    pub(super) const DIFFER_TRANSIENT: usize = 4;
    pub(super) const NO_SIZE: usize = 5;
    pub(super) const KIND: usize = 6;
    pub(super) const OWN: usize = 7;
    pub(super) const UNREAD: usize = 8;
    pub(super) const WIDE: usize = 9;
    pub(super) const WIDEST: u64 = 1 << 20;
    pub(super) const SAID_MOST: u32 = 8;
    pub(super) const SAID_IN_ALL: usize = 1024;
    pub(super) const READERS_SAID: usize = 16;
}

#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Sent {
    queue: usize,
    held: bool,
    number: u64,
    recorded: u64,
}

#[cfg(feature = "diagnostics")]
type ReaderKey = (Asker, &'static str, usize, bool, bool);

#[cfg(feature = "diagnostics")]
static READS_BY: Mutex<Vec<(ReaderKey, (u64, u64))>> = Mutex::new(Vec::new());

#[cfg(feature = "diagnostics")]
type Said = (Vec<(usize, usize)>, Vec<(&'static str, u32)>);
#[cfg(feature = "diagnostics")]
static READS_SAID: Mutex<Said> = Mutex::new((Vec::new(), Vec::new()));

#[cfg(feature = "diagnostics")]
fn say(a: usize, b: usize, part: &'static str) -> bool {
    let mut said = READS_SAID.lock().unwrap_or_else(|e| e.into_inner());
    let (ranges, parts) = &mut *said;
    if ranges.len() >= reads::SAID_IN_ALL || ranges.contains(&(a, b - a)) {
        return false;
    }
    let at = match parts.iter().position(|(p, _)| *p == part) {
        Some(at) => at,
        None => {
            parts.push((part, 0));
            parts.len() - 1
        }
    };
    if parts[at].1 >= reads::SAID_MOST {
        return false;
    }
    parts[at].1 += 1;
    ranges.push((a, b - a));
    true
}

#[cfg(feature = "diagnostics")]
impl Reads {
    pub(crate) fn note(&mut self, address: u64, len: u64, ask: crate::askwhy::Ask) {
        use crate::askwhy::Who;
        if matches!(ask.who(), Who::RootUav | Who::TableUav | Who::CopyDest | Who::HeapViews | Who::RtWhole) {
            READS[reads::KIND].fetch_add(1, Ordering::Relaxed);
            return;
        }
        let Some(declared) = ask.declared() else {
            READS[reads::NO_SIZE].fetch_add(1, Ordering::Relaxed);
            return;
        };
        let len = len.min(declared);
        if len > reads::WIDEST {
            READS[reads::WIDE].fetch_add(1, Ordering::Relaxed);
            return;
        }
        if len != 0 && self.seen.insert((address, len)) {
            if self.ranges.is_empty() {
                self.recorded = FLIPS.load(Ordering::Relaxed);
            }
            self.ranges.push((address, len, (ask.who_words(), PROGRAM.get())));
        }
    }

    pub(crate) fn check(&mut self) {
        if !self.ranges.is_empty() {
            let (queue, held) = SUBMITTING.get();
            compare(&self.ranges, Sent { queue, held, number: crate::host::started(), recorded: self.recorded });
        }
        self.ranges.clear();
        self.seen.clear();
    }

    pub(crate) fn reuse(&mut self) {
        use crate::host::Reuse;
        self.ranges.reuse();
        self.seen.reuse();
    }
}

#[cfg(feature = "diagnostics")]
const RUN_GAP: usize = 16;
#[cfg(feature = "diagnostics")]
const RUNS: usize = 8;
#[cfg(feature = "diagnostics")]
const SAMPLE: usize = 16;
#[cfg(feature = "diagnostics")]
const FOLLOW_FLIPS: u64 = 3;
#[cfg(feature = "diagnostics")]
const FOLLOW_MOST: usize = 4096;

#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Stated {
    event: Event,
    landed: bool,
    flips: u64,
    same: bool,
}

#[cfg(feature = "diagnostics")]
struct Run {
    from: usize,
    to: usize,
    now: [u8; SAMPLE],
    n: u8,
    stated: Option<Stated>,
}

#[cfg(feature = "diagnostics")]
struct Followed {
    id: u64,
    said: bool,
    at: usize,
    len: usize,
    part: &'static str,
    asker: Asker,
    sent: Sent,
    flip: u64,
    runs: Vec<Run>,
    more: u32,
}

#[cfg(feature = "diagnostics")]
impl Followed {
    fn line(&self) -> String {
        let stated = self.runs.iter().filter(|r| r.stated.is_some()).count();
        let runs: Vec<String> = self
            .runs
            .iter()
            .map(|r| {
                let place = format!("+{:#x} ({} bytes)", r.from - self.at, r.to - r.from);
                match r.stated {
                    None => format!("{place}: not stated"),
                    Some(s) => format!(
                        "{place}: {} {} {} flips after the submission, {} bytes",
                        s.event.words(),
                        if s.landed { "after its flight landed," } else { "before its flight landed," },
                        s.flips,
                        if s.same { "the same" } else { "other" },
                    ),
                }
            })
            .collect();
        format!(
            "the fed graphics heap's range {} ({:#x} bytes at {:#x} in {}, read by a {} of {}, submission {}) followed to the \
             title's statements: {stated} of its first {} runs of differing bytes (of {}) stated by the flip {FOLLOW_FLIPS} \
             after the submission: {}",
            self.id,
            self.len,
            self.at,
            self.part,
            self.asker.0,
            program_words(self.asker.1),
            self.sent.number,
            self.runs.len(),
            self.runs.len() + self.more as usize,
            runs.join(", "),
        )
    }
}

#[cfg(feature = "diagnostics")]
const OUTCOMES: usize = 7;

#[cfg(feature = "diagnostics")]
fn outcome(stated: Option<Stated>) -> usize {
    match stated {
        Some(s) if !s.landed => usize::from(!s.same),
        Some(s) if s.flips == 0 => 2 + usize::from(!s.same),
        Some(s) => 4 + usize::from(!s.same),
        None => 6,
    }
}

#[cfg(feature = "diagnostics")]
type OutcomeKey = (&'static str, bool, bool);
#[cfg(feature = "diagnostics")]
static SETTLED: Mutex<Vec<(OutcomeKey, [u64; OUTCOMES])>> = Mutex::new(Vec::new());
#[cfg(feature = "diagnostics")]
static UNFOLLOWED: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
struct Follow {
    ranges: Vec<Followed>,
    index: Vec<(usize, u32, u8)>,
    sorted: bool,
    next: u64,
}

#[cfg(feature = "diagnostics")]
impl Follow {
    const fn new() -> Follow {
        Follow { ranges: Vec::new(), index: Vec::new(), sorted: true, next: 0 }
    }

    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        at: usize,
        now: &[u8],
        part: &'static str,
        asker: Asker,
        sent: Sent,
        runs: &[(usize, usize)],
        more: u32,
        said: bool,
    ) -> Option<u64> {
        if self.ranges.len() >= FOLLOW_MOST {
            UNFOLLOWED.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let id = self.next;
        self.next += 1;
        let place = self.ranges.len() as u32;
        let index = &mut self.index;
        let runs = runs
            .iter()
            .enumerate()
            .map(|(k, &(from, to))| {
                let n = SAMPLE.min(now.len() - from);
                let mut sample = [0; SAMPLE];
                sample[..n].copy_from_slice(&now[from..from + n]);
                index.push((at + from, place, k as u8));
                Run { from: at + from, to: at + to, now: sample, n: n as u8, stated: None }
            })
            .collect();
        self.sorted = false;
        self.ranges.push(Followed {
            id,
            said,
            at,
            len: now.len(),
            part,
            asker,
            sent,
            flip: FLIPS.load(Ordering::Relaxed),
            runs,
            more,
        });
        Some(id)
    }

    fn stated(&mut self, from: usize, to: usize, event: Event, model: &[u8], start: usize) {
        if self.index.is_empty() {
            return;
        }
        if !self.sorted {
            self.index.sort_unstable_by_key(|r| r.0);
            self.sorted = true;
        }
        let Follow { ranges, index, .. } = self;
        let (flips, finished) = (FLIPS.load(Ordering::Relaxed), crate::host::finished());
        let first = index.partition_point(|r| r.0 < from);
        for &(at, place, k) in index[first..].iter().take_while(|r| r.0 < to) {
            let range = &mut ranges[place as usize];
            let run = &mut range.runs[usize::from(k)];
            if run.stated.is_some() {
                continue;
            }
            let n = usize::from(run.n).min(to - at);
            run.stated = Some(Stated {
                event,
                landed: finished >= range.sent.number,
                flips: flips.saturating_sub(range.flip),
                same: model[at - start..at - start + n] == run.now[..n],
            });
        }
    }

    fn flipped(&mut self, now: u64) -> Vec<String> {
        let mut lines = Vec::new();
        let before = self.ranges.len();
        let mut settled = SETTLED.lock().unwrap_or_else(|e| e.into_inner());
        self.ranges.retain(|r| {
            if now < r.flip + FOLLOW_FLIPS && r.runs.iter().any(|run| run.stated.is_none()) {
                return true;
            }
            let key = (r.part, r.flip > r.sent.recorded, r.sent.held);
            let at = match settled.iter().position(|(k, _)| *k == key) {
                Some(at) => at,
                None => {
                    settled.push((key, [0; OUTCOMES]));
                    settled.len() - 1
                }
            };
            settled[at].1[outcome(r.runs.first().and_then(|run| run.stated))] += 1;
            if r.said {
                lines.push(r.line());
            }
            false
        });
        if self.ranges.len() != before {
            self.index.clear();
            for (place, r) in self.ranges.iter().enumerate() {
                for (k, run) in r.runs.iter().enumerate() {
                    self.index.push((run.from, place as u32, k as u8));
                }
            }
            self.sorted = false;
        }
        lines
    }
}

#[cfg(feature = "diagnostics")]
fn compare(ranges: &[(u64, u64, Asker)], sent: Sent) {
    let add = |at: usize, n: u64| {
        READS[at].fetch_add(n, Ordering::Relaxed);
    };
    let mut feed = feed();
    let Feed { heap, model, follow, cards_own, regions, .. } = &mut *feed;
    let (Some(heap), Some(model)) = (heap.as_ref(), model.as_ref()) else { return };
    let transient = (TRANSIENT[0].load(Ordering::Relaxed) as usize, TRANSIENT[1].load(Ordering::Relaxed) as usize);
    let late = FLIPS.load(Ordering::Relaxed).saturating_sub(sent.recorded);
    let mut now: Vec<u8> = Vec::new();
    for &(address, len, asker) in ranges {
        let (from, to) = ((address as usize).max(heap.start), (address.saturating_add(len) as usize).min(heap.end));
        if from >= to {
            continue;
        }
        let pieces = outside(from, to, cards_own.as_slice());
        if pieces.iter().map(|&(a, b)| b - a).sum::<usize>() < to - from {
            add(reads::OWN, 1);
        }
        for (a, b) in pieces {
            now.resize(b - a, 0);
            if !crate::safecopy::copy_known(a as *const u8, now.as_mut_ptr(), b - a) && !crate::host::read_title(a as *const u8, &mut now) {
                add(reads::UNREAD, 1);
                continue;
            }
            add(reads::RANGES, 1);
            add(reads::BYTES, (b - a) as u64);
            let went = &model[a - heap.start..b - heap.start];
            if now.as_slice() == went {
                continue;
            }
            let mut runs: Vec<(usize, usize)> = Vec::new();
            let (mut differing, mut more, mut end, mut kept) = (0u64, 0u32, None::<usize>, false);
            for (i, _) in now.iter().zip(went).enumerate().filter(|(_, (x, y))| x != y) {
                differing += 1;
                if end.is_some_and(|e| i < e + RUN_GAP) {
                    if kept && let Some(run) = runs.last_mut() {
                        run.1 = i + 1;
                    }
                } else {
                    kept = runs.len() < RUNS;
                    if kept {
                        runs.push((i, i + 1));
                    } else {
                        more += 1;
                    }
                }
                end = Some(i + 1);
            }
            let first = runs.first().map_or(0, |r| r.0);
            let in_transient = (transient.0..transient.1).contains(&a);
            let part = if in_transient {
                "the transient pool"
            } else {
                regions.iter().find(|r| (r.from..r.to).contains(&a)).map_or("elsewhere in the heap", |r| r.name)
            };
            add(reads::DIFFER, 1);
            add(reads::DIFFER_BYTES, differing);
            add(reads::DIFFER_TRANSIENT, u64::from(in_transient));
            {
                let key = (asker, part, sent.queue, sent.held, late > 0);
                let mut by = READS_BY.lock().unwrap_or_else(|e| e.into_inner());
                match by.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, n)) => {
                        n.0 += 1;
                        n.1 += differing;
                    }
                    None => by.push((key, (1, differing))),
                }
            }
            let said = say(a, b, part);
            let id = follow.add(a, &now, part, asker, sent, &runs, more, said);
            if said {
                let hex = |bytes: &[u8]| bytes[first..bytes.len().min(first + 16)].iter().map(|b| format!("{b:02x}")).collect::<String>();
                let places: Vec<String> = runs.iter().map(|&(x, y)| format!("+{x:#x} ({} bytes)", y - x)).collect();
                tracing::warn!(
                    "the fed graphics heap at a list's submission (frame {}, submission {} to the {} queue{}, {late} flips after \
                     its binds were recorded): the {:#x} bytes at {a:#x} in {part} that a {} of {} reads differ from what \
                     went up in {differing} bytes, in {} runs (bytes under {RUN_GAP} apart are one run), the first {}; at \
                     +{first:#x}: went up {}, there now {}; the ask was {len:#x} bytes at {address:#x}; {}",
                    crate::frame::current(),
                    sent.number,
                    queue_words(sent.queue),
                    if sent.held { ", a part held behind a wait and released" } else { "" },
                    b - a,
                    asker.0,
                    program_words(asker.1),
                    runs.len() + more as usize,
                    places.join(", "),
                    hex(went),
                    hex(&now),
                    match id {
                        Some(id) => format!("followed as range {id}"),
                        None => format!("not followed ({FOLLOW_MOST} are)"),
                    },
                );
            }
        }
    }
}

#[cfg(feature = "diagnostics")]
fn queue_words(queue: usize) -> &'static str {
    if queue == usize::MAX { "unknown" } else { crate::queues::name(queue) }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if !check_on() {
        return;
    }
    let [flips, bytes, pages, own] = CHECKED.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "the fed graphics heap's check per frame: {flips:.2} flips checked, {bytes:.0} bytes of title memory differing \
         from what went up, in {pages:.1} pages of 4 KiB, {own:.0} of the bytes in the card's own ranges"
    );
    let r = READS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by = std::mem::take(&mut *READS_BY.lock().unwrap_or_else(|e| e.into_inner()));
    by.sort_unstable_by_key(|&(_, (ranges, _))| std::cmp::Reverse(ranges));
    let (named, rest) = by.split_at(by.len().min(reads::READERS_SAID));
    let mut readers: Vec<String> = named
        .iter()
        .map(|&(((who, program), part, queue, held, late), (ranges, bytes))| {
            format!(
                "a {who} of {} in {part}, {} queue{}{}: {ranges} ({bytes} bytes)",
                program_words(program),
                queue_words(queue),
                if held { ", released parts" } else { "" },
                if late { ", submitted after a flip since their recording" } else { "" },
            )
        })
        .collect();
    if !rest.is_empty() {
        readers.push(format!(
            "{} other readers: {} ({} bytes)",
            rest.len(),
            rest.iter().map(|(_, (n, _))| n).sum::<u64>(),
            rest.iter().map(|(_, (_, b))| b).sum::<u64>()
        ));
    }
    tracing::debug!(
        "the fed graphics heap's reads at lists' submissions per frame: {:.1} ranges ({:.2} MB) of binds compared with \
         what went up, {:.2} differing ({:.1} bytes), {:.2} of them in the transient pool; not compared: {:.1} asks with \
         no size, {:.1} of what the card writes or of a whole copy, {:.1} wider than {} bytes, {:.2} ranges cut for the \
         card's own memory, {:.2} not readable; differing since the last line, by reader (ranges, not per frame): [{}]; \
         said in full since the start {} (at most {} apart ones of each part between two lines)",
        r[reads::RANGES],
        r[reads::BYTES] / 1e6,
        r[reads::DIFFER],
        r[reads::DIFFER_BYTES],
        r[reads::DIFFER_TRANSIENT],
        r[reads::NO_SIZE],
        r[reads::KIND],
        r[reads::WIDE],
        reads::WIDEST,
        r[reads::OWN],
        r[reads::UNREAD],
        readers.join(", "),
        READS_SAID.lock().unwrap_or_else(|e| e.into_inner()).0.len(),
        reads::SAID_MOST,
    );
    READS_SAID.lock().unwrap_or_else(|e| e.into_inner()).1.clear();
    let settled = std::mem::take(&mut *SETTLED.lock().unwrap_or_else(|e| e.into_inner()));
    let settled: Vec<String> = settled
        .iter()
        .map(|&((part, late, held), n)| {
            format!(
                "{part}, lists submitted {}{}: before their flights landed {}/{}, after and before the next flip {}/{}, by \
                 flip {FOLLOW_FLIPS} {}/{}, not stated {}",
                if late { "after a flip since their recording" } else { "in the frame they were recorded in" },
                if held { ", released parts" } else { "" },
                n[0],
                n[1],
                n[2],
                n[3],
                n[4],
                n[5],
                n[6],
            )
        })
        .collect();
    tracing::debug!(
        "the fed graphics heap's differing ranges settled since the last line (ranges, not per frame), by the first \
         announcement after the submission that covered the first byte of their first run of differing bytes, the \
         same/other bytes as title memory held there at the submission: [{}]; {} differing ranges not followed",
        settled.join("; "),
        UNFOLLOWED.swap(0, Ordering::Relaxed),
    );
}

pub(crate) fn line(frames: f64) {
    let mut c: [u64; 2 * EVENTS + 6] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    for shard in shards() {
        let mut s = shard.lock().unwrap_or_else(|e| e.into_inner());
        for (sum, n) in c.iter_mut().zip(std::mem::replace(&mut s.counts, [0; 2 * EVENTS + 6])) {
            *sum += n;
        }
    }
    for i in 0..EVENTS {
        crate::traffic::add(crate::traffic::HEAP + i, c[2 * i + 1]);
    }
    if !made() {
        return;
    }
    copies_line(frames, &c);
    blocks::line(frames);
    let n = |v: u64| v as f64 / frames;
    let mb = |v: u64| v as f64 / 1e6 / frames;
    let e = |event: Event| (n(c[2 * event as usize]), mb(c[2 * event as usize + 1]));
    let [w, f, r, k, t, m, p, i, l] = [
        Event::WriteBack,
        Event::Flip,
        Event::TransientRelease,
        Event::TransientKick,
        Event::TransientRetired,
        Event::Material,
        Event::RecordPool,
        Event::InstanceLists,
        Event::Layer,
    ]
    .map(e);
    tracing::debug!(
        "the fed graphics heap per frame: copies queued (MB) at cache write-backs {:.1} ({:.2}), the frame heaps' flip \
         {:.1} ({:.2}), transient releases {:.1} ({:.2}), transient kicks {:.1} ({:.2}), retired transient pages still held at an \
         enqueue {:.1} ({:.2}), the material constants {:.1} \
         ({:.2}), the record pool {:.1} ({:.2}), views' instance lists {:.1} ({:.2}), writes of ours {:.1} ({:.2}); ranges refused in the card's own \
         memory {:.2} ({:.3} MB), dropped before \
         the card buffer was made {:.2} ({:.3} MB); the feed's lock held by announcements {:.0} microseconds; reads of \
         title memory that faulted {:.2}",
        w.0,
        w.1,
        f.0,
        f.1,
        r.0,
        r.1,
        k.0,
        k.1,
        t.0,
        t.1,
        m.0,
        m.1,
        p.0,
        p.1,
        i.0,
        i.1,
        l.0,
        l.1,
        n(c[REFUSED]),
        mb(c[REFUSED + 1]),
        n(c[DROPPED]),
        mb(c[DROPPED + 1]),
        n(c[HELD_US]),
        n(c[FAULTED]),
    );
    lie_line(frames);
    direct::line(frames);
}

fn copies_line(frames: f64, c: &[u64; 2 * EVENTS + 6]) {
    if !crate::feed::clock_log() {
        return;
    }
    let taken = |of: &[AtomicU64]| -> Vec<f64> { of.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames).collect() };
    let (small, streamed, lent) = (taken(&SMALL), taken(&stream::STREAMED), taken(&lent::COUNTS));
    let all = |odd: usize| (0..EVENTS).map(|i| c[2 * i + odd]).sum::<u64>() as f64 / frames;
    let [ranges, bytes] = [all(0) - small[0] - lent[0], all(1) - small[1] - lent[1]].map(|n| n.max(0.0));
    tracing::info!(
        "traffic, fed heap, a frame: {ranges:.1} large ranges of {:.2} MB copied into upload memory by the processor ({:.1} of \
         {:.2} MB past the shared cache), {:.1} small ones of {:.3} MB through buffers of ours first, {:.1} of {:.2} MB left in \
         title memory for the card; at flips {:.2} of {:.3} MB of those taken after all, {:.2} waits of {:.3} ms",
        bytes / 1e6,
        streamed[0],
        streamed[1] / 1e6,
        small[0],
        small[1] / 1e6,
        lent[0],
        lent[1] / 1e6,
        lent[2],
        lent[3] / 1e6,
        lent[4],
        lent[5] / 1e3,
    );
    frozen::line(frames);
    window::line(frames);
    pages::line(frames);
    sizes_line(frames);
}

static SIZES: [AtomicU64; 1 + 2 * SIZE_CLASSES] = [const { AtomicU64::new(0) }; 1 + 2 * SIZE_CLASSES];
const SIZE_CLASSES: usize = 4;

fn size_class(len: u64) -> usize {
    [256, 4 << 10, 64 << 10].iter().filter(|&&most| len > most).count()
}

fn count_sizes(queued: &[Queued]) {
    if !crate::feed::clock_log() {
        return;
    }
    let mut counts = [0u64; 1 + 2 * SIZE_CLASSES];
    counts[0] = 1;
    for q in queued {
        let class = 1 + 2 * size_class(q.len);
        counts[class] += 1;
        counts[class + 1] += q.len;
    }
    for (sum, n) in SIZES.iter().zip(counts) {
        sum.fetch_add(n, Ordering::Relaxed);
    }
}

fn sizes_line(frames: f64) {
    let c = SIZES.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::info!(
        "traffic, fed heap copy commands, a frame: {:.1} sends; up to 256 bytes {:.1} of {:.1} KB, up to 4 KiB {:.1} of {:.1} KB, \
         up to 64 KiB {:.1} of {:.1} KB, larger {:.1} of {:.2} MB",
        c[0],
        c[1],
        c[2] / 1e3,
        c[3],
        c[4] / 1e3,
        c[5],
        c[6] / 1e3,
        c[7],
        c[8] / 1e6,
    );
}

static LIE: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
const LIE_NEAR: u64 = 64;
const LIE_CLOSE: u64 = 4096;

fn lie(queued: &[Queued]) {
    let mut order: Vec<&Queued> = queued.iter().collect();
    order.sort_unstable_by_key(|q| q.at);
    let mut counts = [0u64; 10];
    (counts[0], counts[1]) = (1, order.len() as u64);
    let mut reach: Option<&Queued> = None;
    for q in order {
        if let Some(r) = reach {
            let end = r.at + r.len;
            match q.at.checked_sub(end) {
                None => counts[2] += 1,
                Some(0) => {
                    counts[3] += 1;
                    counts[4] += u64::from(q.buffer == r.buffer && q.offset == r.offset + r.len);
                }
                Some(gap) if gap <= LIE_NEAR => (counts[5], counts[6]) = (counts[5] + 1, counts[6] + gap),
                Some(gap) if gap <= LIE_CLOSE => (counts[7], counts[8]) = (counts[7] + 1, counts[8] + gap),
                Some(_) => counts[9] += 1,
            }
            if q.at + q.len <= end {
                continue;
            }
        }
        reach = Some(q);
    }
    for (sum, n) in LIE.iter().zip(counts) {
        sum.fetch_add(n, Ordering::Relaxed);
    }
}

fn lie_line(frames: f64) {
    let c = LIE.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    if c[0] == 0.0 {
        return;
    }
    tracing::info!(
        "the fed graphics heap's copies by where they lie (LEILA_CARD_TIMES), per frame: {:.1} sends of {:.1} copies; sorted by where they go in their send, each against the furthest byte those before it reach: {:.1} begin          before it, {:.1} at it ({:.1} of them with their upload pieces touching too), {:.1} within {LIE_NEAR} bytes          behind it ({:.0} bytes between), {:.1} within {LIE_CLOSE} ({:.1} KB between), {:.1} further; the first of          each send and those further make {:.1} blocks",
        c[0],
        c[1],
        c[2],
        c[3],
        c[4],
        c[5],
        c[6],
        c[7],
        c[8] / 1e3,
        c[9],
        c[0] + c[9],
    );
}

pub(crate) fn queued() -> bool {
    LANES_PENDING.load(Ordering::Acquire) || QUEUED.load(Ordering::Acquire)
}

fn take_queued_pieces<T>(
    queued: &[T],
    mut arena_and_pieces: impl FnMut(&T) -> (Option<usize>, u32),
    mut on_taken: impl FnMut(Option<usize>),
) {
    for q in queued {
        let (arena, pieces) = arena_and_pieces(q);
        for _ in 0..pieces {
            on_taken(arena);
        }
    }
}

fn drain_for_send(number: u64) -> Option<(Vec<Queued>, ID3D12Resource)> {
    let mut made: Option<Made> = None;
    let (mut guard, held) = loop {
        let mut guard = feed();
        let held = std::time::Instant::now();
        if coalesce_on() {
            guard.absorb_lanes();
            let Err(want) = guard.flush_pending(&mut made) else {
                break (guard, held);
            };
            drop(guard);
            count(HELD_US, held.elapsed().as_micros() as u64);
            drop(made.take());
            if let Some(m) = want.make() {
                made = Some(m);
                continue;
            }
            no_upload_memory();
            let mut guard = feed();
            let held = std::time::Instant::now();
            if !guard.pending_small.is_empty() {
                let Feed { pending_small, scratch, .. } = &mut *guard;
                compact_pending_writes(pending_small, scratch);
            }
            break (guard, held);
        }
        break (guard, held);
    };
    QUEUED.store(!guard.pending_small.is_empty(), Ordering::Release);
    let Some(heap) = &guard.heap else {
        drop(guard);
        count(HELD_US, held.elapsed().as_micros() as u64);
        return None;
    };
    let buffer = heap.shadow.buffer.clone();
    let mut queued = std::mem::take(&mut guard.queued);
    lent::sent(number);
    frozen::taken();
    guard.window_taken(number, queued.iter().map(|q| (q.at, q.len)));
    take_queued_pieces(&queued, |q| (q.arena, q.pieces), |arena| guard.staging.taken(arena, number));
    let generation = take_all(number, &mut queued);
    drop(guard);
    count(HELD_US, held.elapsed().as_micros() as u64);
    drop(made);
    writers_done(generation);
    if queued.is_empty() {
        return None;
    }
    crate::feed::add(crate::feed::HEAP_COPIES, queued.len() as u64);
    count_sizes(&queued);
    Some((queued, buffer))
}

pub(crate) fn take_for_send(number: u64) -> Option<(Vec<Queued>, ID3D12Resource)> {
    if !queued() {
        return None;
    }
    let (queued, buffer) = drain_for_send(number)?;
    if crate::cardzones::times() {
        lie(&queued);
    }
    Some((queued, buffer))
}

pub(crate) fn may_go_ahead() -> bool {
    queued() && !direct::in_use()
}

pub(crate) fn send(host: &crate::host::Host, number: u64) -> usize {
    if !queued() {
        return 0;
    }
    let Some((queued, buffer)) = drain_for_send(number) else { return 0 };
    let count = queued.len();
    if crate::cardzones::times() {
        lie(&queued);
    }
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
    host.copy_send_refs(number, &copies);
    copies_went();
    for q in queued {
        if q.arena.is_none() {
            crate::host::retire(q.buffer);
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn old_outside(from: usize, to: usize, skip: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut at = from;
        for &(a, b) in skip.iter().filter(|&&(a, b)| a < to && b > from) {
            if a > at {
                out.push((at, a));
            }
            at = at.max(b);
        }
        if at < to {
            out.push((at, to));
        }
        out
    }

    #[test]
    fn queued_copies_go_early_from_the_threshold_on_and_not_before() {
        assert!(!early_due(0));
        assert!(!early_due(EARLY_BYTES - 1));
        assert!(early_due(EARLY_BYTES));
        assert!(EARLY_BYTES >= 64 << 10 && EARLY_BYTES <= 4 << 20);
        assert!(25_000_000 / EARLY_BYTES >= 8);
    }

    #[test]
    fn outside_pieces_are_indexed_without_spilling_for_common_splits() {
        let skip = [(0x1000, 0x2000), (0x5000, 0x6000), (0x8000, 0x9000)];
        let pieces = outside(0x500, 0xa000, &skip);
        assert_eq!(pieces.spilled.capacity(), 0);
        assert_eq!(pieces.len(), 4);
        let got: Vec<_> = (0..pieces.len()).map(|i| pieces.get(i).unwrap()).collect();
        assert_eq!(got, [(0x500, 0x1000), (0x2000, 0x5000), (0x6000, 0x8000), (0x9000, 0xa000)]);
        assert!(pieces.get(pieces.len()).is_none());
        let many: Vec<(usize, usize)> = (0..6).map(|i| (100 + i * 20, 110 + i * 20)).collect();
        let pieces = outside(90, 230, &many);
        assert!(pieces.len() > 4);
        let indexed: Vec<_> = (0..pieces.len()).map(|i| pieces.get(i).unwrap()).collect();
        assert_eq!(indexed, pieces.iter().copied().collect::<Vec<_>>());
    }

    #[test]
    fn outside_stack_first_matches_reference_and_avoids_heap_alloc() {
        let skip = [(0x1000, 0x2000), (0x5000, 0x6000)];
        let pieces = outside(0x2000, 0x5000, &skip);
        assert_eq!(pieces.spilled.capacity(), 0);
        assert_eq!(pieces.into_iter().collect::<Vec<_>>(), vec![(0x2000, 0x5000)]);

        assert!(outside(0x1200, 0x1800, &skip).into_iter().collect::<Vec<_>>().is_empty());
        assert!(outside(0x3000, 0x3000, &skip).into_iter().collect::<Vec<_>>().is_empty());

        let many_skip: Vec<(usize, usize)> = (0..6).map(|i| (100 + i * 20, 110 + i * 20)).collect();
        let got: Vec<_> = outside(90, 230, &many_skip).into_iter().collect();
        let expected = old_outside(90, 230, &many_skip);
        assert_eq!(got, expected);
        assert_eq!(got.len(), 7);

        let mut seed = 0xCAFE_BABE_1357_2468u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..500 {
            let mut skip = Vec::new();
            let mut cur = (next() % 40) as usize;
            let n = (next() % 10) as usize;
            for _ in 0..n {
                let len = 1 + (next() % 20) as usize;
                skip.push((cur, cur + len));
                cur += len + 1 + (next() % 20) as usize;
            }
            let from = (next() % 250) as usize;
            let to = from + (next() % 200) as usize;
            let pieces = outside(from, to, &skip);
            let got: Vec<_> = pieces.iter().copied().collect();
            let got_into: Vec<_> = pieces.into_iter().collect();
            let expected = old_outside(from, to, &skip);
            assert_eq!(got, expected, "from={from} to={to} skip={skip:?}");
            assert_eq!(got_into, expected);
        }
    }

    #[test]
    fn coalesce_span_merges_only_contiguous_arena_copies_and_tracks_pieces() {
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, 1, Some(0), 256, 1280, 512), Some(768));
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 20, 1, Some(0), 32, 1044, 16), None);
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, 1, Some(0), 256, 1280 + 64, 256), None);
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, 1, Some(0), 256, 1024, 256), None);
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, 1, Some(1), 256, 1280, 256), None);
        assert_eq!(can_coalesce_span(None, 0, 1024, 256, 1, None, 256, 1280, 256), None);
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, u32::MAX, Some(0), 256, 1280, 256), None);

        struct FakeQueued {
            arena: Option<usize>,
            offset: u64,
            at: u64,
            len: u64,
            pieces: u32,
        }
        let mut q: Vec<FakeQueued> = Vec::new();
        let mut staging_offset = 0u64;
        let mut total_cuts = 0u32;
        for i in 0..200u64 {
            let len: u64 = if i % 11 == 0 { 20 } else { 256 };
            let at = if i % 25 == 0 { i * 1024 } else { q.last().map_or(0, |p| p.at + p.len) };
            let offset = staging_offset;
            staging_offset += len.next_multiple_of(16);
            total_cuts += 1;
            if let Some(prev) = q.last_mut()
                && let Some(merged_len) =
                    can_coalesce_span(prev.arena, prev.offset, prev.at, prev.len, prev.pieces, Some(0), offset, at, len)
            {
                prev.len = merged_len;
                prev.pieces += 1;
            } else {
                q.push(FakeQueued { arena: Some(0), offset, at, len, pieces: 1 });
            }
        }
        assert!(q.len() < 40, "expected substantial coalescing, got {} entries from 200 cuts", q.len());
        assert_eq!(q.iter().map(|e| e.pieces).sum::<u32>(), total_cuts);
    }

    #[test]
    fn staging_taken_decremented_once_per_coalesced_cut() {
        struct Entry {
            arena: Option<usize>,
            offset: u64,
            at: u64,
            len: u64,
            pieces: u32,
        }

        let mut waiting = [0u32; 2];
        let mut cuts_per_arena = [0u32; 2];
        let mut standalone_cuts = 0u32;
        let mut arena_off = [0u64; 2];
        let mut queued: Vec<Entry> = Vec::new();

        let mut push_cut = |arena: Option<usize>, at: u64, len: u64| {
            let offset = match arena {
                Some(i) => {
                    waiting[i] += 1;
                    cuts_per_arena[i] += 1;
                    let off = arena_off[i];
                    arena_off[i] += len.max(1).next_multiple_of(16);
                    off
                }
                None => {
                    standalone_cuts += 1;
                    0
                }
            };
            if let Some(prev) = queued.last_mut()
                && let Some(merged_len) =
                    can_coalesce_span(prev.arena, prev.offset, prev.at, prev.len, prev.pieces, arena, offset, at, len)
            {
                prev.len = merged_len;
                prev.pieces += 1;
            } else {
                queued.push(Entry { arena, offset, at, len, pieces: 1 });
            }
        };

        for i in 0..5u64 {
            push_cut(Some(0), 0x1000 + i * 256, 256);
        }
        push_cut(None, 0x1500, 256);
        for i in 0..4u64 {
            push_cut(Some(1), 0x4000 + i * 512, 512);
        }
        push_cut(Some(1), 0x4800, 20);
        push_cut(Some(1), 0x4814, 64);

        assert_eq!(queued.len(), 4);
        assert_eq!(queued[0].pieces, 5);
        assert_eq!(queued[1].pieces, 1);
        assert_eq!(queued[2].pieces, 5);
        assert_eq!(queued[3].pieces, 1);
        assert_eq!(waiting, [5, 6]);

        let mut taken_per_arena = [0u32; 2];
        let mut taken_none = 0u32;
        take_queued_pieces(
            &queued,
            |e| (e.arena, e.pieces),
            |arena| match arena {
                Some(i) => {
                    assert!(waiting[i] > 0, "Staging::taken underflow on arena {i}");
                    waiting[i] -= 1;
                    taken_per_arena[i] += 1;
                }
                None => taken_none += 1,
            },
        );
        assert_eq!(waiting, [0, 0]);
        assert_eq!(taken_per_arena, cuts_per_arena);
        assert_eq!(taken_none, standalone_cuts);
    }

    #[test]
    fn queued_mirror_concurrent_append_and_drain_never_hides_nonempty_queue() {
        use std::sync::atomic::AtomicUsize;

        struct MockFeed {
            flag: AtomicBool,
            queue: Mutex<Vec<(u64, u64, u32)>>,
        }

        let feed = Arc::new(MockFeed { flag: AtomicBool::new(false), queue: Mutex::new(Vec::new()) });
        let stop = Arc::new(AtomicBool::new(false));
        let drained_pieces = Arc::new(AtomicUsize::new(0));

        const PRODUCERS: usize = 4;
        const ITEMS_PER_PRODUCER: usize = 4_000;

        let mut consumers = Vec::new();
        for _ in 0..2 {
            let f = Arc::clone(&feed);
            let stop = Arc::clone(&stop);
            let drained = Arc::clone(&drained_pieces);
            consumers.push(std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    if f.flag.load(Ordering::Acquire) {
                        let batch = {
                            let mut q = f.queue.lock().unwrap();
                            f.flag.store(false, Ordering::Release);
                            if q.is_empty() {
                                continue;
                            }
                            std::mem::take(&mut *q)
                        };
                        let pieces: usize = batch.iter().map(|&(_, _, p)| p as usize).sum();
                        drained.fetch_add(pieces, Ordering::Relaxed);
                    } else {
                        std::thread::yield_now();
                    }
                }
            }));
        }

        let mut producers = Vec::new();
        for tid in 0..PRODUCERS {
            let f = Arc::clone(&feed);
            producers.push(std::thread::spawn(move || {
                for i in 0..ITEMS_PER_PRODUCER {
                    let mut q = f.queue.lock().unwrap();
                    let at = ((tid * ITEMS_PER_PRODUCER + i) as u64) * 256;
                    if let Some(prev) = q.last_mut()
                        && prev.0 + prev.1 == at
                    {
                        prev.1 += 256;
                        prev.2 += 1;
                    } else {
                        let was_empty = q.is_empty();
                        q.push((at, 256, 1));
                        if was_empty {
                            f.flag.store(true, Ordering::Release);
                        }
                    }
                }
            }));
        }

        for p in producers {
            p.join().unwrap();
        }
        stop.store(true, Ordering::Release);
        for c in consumers {
            c.join().unwrap();
        }

        if feed.flag.load(Ordering::Acquire) {
            let batch = {
                let mut q = feed.queue.lock().unwrap();
                feed.flag.store(false, Ordering::Release);
                std::mem::take(&mut *q)
            };
            let pieces: usize = batch.iter().map(|&(_, _, p)| p as usize).sum();
            drained_pieces.fetch_add(pieces, Ordering::Relaxed);
        }

        assert!(
            feed.queue.lock().unwrap().is_empty(),
            "non-empty queue was hidden behind QUEUED == false"
        );
        assert!(!feed.flag.load(Ordering::Acquire));
        assert_eq!(drained_pieces.load(Ordering::Relaxed), PRODUCERS * ITEMS_PER_PRODUCER);
    }

    #[test]
    #[ignore = "manual release benchmark"]
    fn benchmark_heapfeed_outside_and_coalesce() {
        use std::hint::black_box;
        use std::time::Instant;

        const ANNOUNCE: usize = 2_000_000;
        let skip = [(0x10_0000, 0x20_0000), (0x40_0000, 0x50_0000), (0x80_0000, 0x90_0000), (0xC0_0000, 0xD0_0000)];
        let ranges = [(0x25_0000, 0x25_1000), (0x35_0000, 0x45_0000), (0x01_0000, 0x02_0000), (0xE0_0000, 0xE1_0000)];

        let t0 = Instant::now();
        let mut old_bytes = 0usize;
        for i in 0..ANNOUNCE {
            let (from, to) = ranges[i & 3];
            for (a, b) in old_outside(black_box(from), black_box(to), black_box(&skip)) {
                old_bytes += b - a;
            }
        }
        let old_outside_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let mut new_bytes = 0usize;
        for i in 0..ANNOUNCE {
            let (from, to) = ranges[i & 3];
            for (a, b) in outside(black_box(from), black_box(to), black_box(&skip)) {
                new_bytes += b - a;
            }
        }
        let new_outside_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_bytes, new_bytes);

        println!(
            "heapfeed outside() ({ANNOUNCE} announcements, 4 cards_own ranges): old={old_outside_ms:.2} ms -> new={new_outside_ms:.2} ms ({:.2}x)",
            old_outside_ms / new_outside_ms
        );
    }

    #[derive(Clone, Copy, Debug)]
    struct Card {
        seq: u64,
        at: usize,
        len: usize,
        value: u8,
    }

    fn apply(card: &mut [u8], copies: &[Card]) {
        for c in copies {
            card[c.at..c.at + c.len].fill(c.value);
        }
    }

    #[test]
    fn copies_from_separate_shards_reach_the_card_in_the_order_they_were_numbered() {
        let steps: [(usize, usize, usize); 12] = [
            (1, 0, 32),
            (2, 8, 16),
            (0, 4, 8),
            (3, 0, 4),
            (1, 12, 8),
            (2, 0, 64),
            (3, 30, 10),
            (0, 16, 16),
            (1, 31, 1),
            (3, 2, 4),
            (2, 40, 8),
            (1, 44, 20),
        ];
        let mut queues: [Vec<Card>; 4] = Default::default();
        let mut in_order = Vec::new();
        for (step, &(queue, at, len)) in steps.iter().enumerate() {
            let c = Card { seq: next_seq(), at, len, value: step as u8 + 1 };
            queues[queue].push(c);
            in_order.push(c);
        }

        let mut expected = [0u8; 64];
        apply(&mut expected, &in_order);

        let [feed, a, b, c] = queues;
        let mut unmerged = feed.clone();
        unmerged.extend(a.iter().chain(&b).chain(&c).copied());
        let mut naive = [0u8; 64];
        apply(&mut naive, &unmerged);
        assert_ne!(naive, expected, "the steps must overlap so that the order shows");

        let mut drained = feed;
        merge_in_seq(&mut drained, [a, b, c], |c| c.seq);
        assert_eq!(drained.len(), steps.len());
        assert!(drained.windows(2).all(|w| w[0].seq < w[1].seq));
        let values: Vec<u8> = drained.iter().map(|c| c.value).collect();
        assert_eq!(values, (1..=steps.len() as u8).collect::<Vec<_>>());
        let mut card = [0u8; 64];
        apply(&mut card, &drained);
        assert_eq!(card, expected);
    }

    #[derive(Clone, Debug)]
    struct Run {
        seq: u64,
        at: usize,
        bytes: Vec<u8>,
    }

    fn queue_run(queue: &mut Vec<Run>, seq: u64, at: usize, bytes: &[u8]) -> bool {
        let merged = merge_if_next(queue, seq, |r| r.seq, |prev| {
            if prev.at + prev.bytes.len() == at {
                prev.bytes.extend_from_slice(bytes);
                true
            } else {
                false
            }
        });
        if !merged {
            queue.push(Run { seq, at, bytes: bytes.to_vec() });
        }
        merged
    }

    #[test]
    fn a_merge_never_puts_a_copy_ahead_of_one_numbered_before_it() {
        for c_first in [true, false] {
            let mut one = Vec::new();
            let mut two = Vec::new();
            let a = 0;
            assert!(!queue_run(&mut one, a, 0, &[1; 8]));
            let (c, b) = if c_first { (1, 2) } else { (2, 1) };
            assert!(!queue_run(&mut two, b, 8, &[2; 8]));
            assert_eq!(queue_run(&mut one, c, 8, &[3; 8]), c_first, "C merges into A only when numbered next after it");

            let mut drained = one;
            merge_in_seq(&mut drained, [two], |r| r.seq);
            assert!(drained.windows(2).all(|w| w[0].seq < w[1].seq));
            let mut card = [0u8; 16];
            for r in &drained {
                card[r.at..r.at + r.bytes.len()].copy_from_slice(&r.bytes);
            }
            let last = if c_first { 2 } else { 3 };
            assert_eq!(card[..8], [1; 8]);
            assert_eq!(card[8..], [last; 8], "c_first {c_first}: the copy numbered last must win");
        }
    }

    #[test]
    fn copies_numbered_under_shard_locks_on_many_threads_merge_into_one_order() {
        const THREADS: usize = 8;
        const EACH: usize = 2_000;
        let shards: Vec<Mutex<Vec<(Card, usize, usize)>>> = (0..THREADS / 2).map(|_| Mutex::new(Vec::new())).collect();
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let shard = &shards[t % shards.len()];
                s.spawn(move || {
                    for i in 0..EACH {
                        let mut q = shard.lock().unwrap();
                        let c = Card { seq: next_seq(), at: (i % 7) * 2, len: 8, value: (t * 31 + i) as u8 };
                        q.push((c, t, i));
                    }
                });
            }
        });
        let mut queues: Vec<Vec<(Card, usize, usize)>> = shards.into_iter().map(|m| m.into_inner().unwrap()).collect();
        let mut drained = queues.remove(0);
        merge_in_seq(&mut drained, queues, |x| x.0.seq);

        assert_eq!(drained.len(), THREADS * EACH);
        assert!(drained.windows(2).all(|w| w[0].0.seq < w[1].0.seq));
        let mut next = [0usize; THREADS];
        for &(_, t, i) in &drained {
            assert_eq!(i, next[t], "thread {t}'s copies out of its own order");
            next[t] += 1;
        }
        let copies: Vec<Card> = drained.iter().map(|x| x.0).collect();
        let mut card = [0u8; 24];
        apply(&mut card, &copies);
        for (byte, &got) in card.iter().enumerate() {
            let last = copies.iter().filter(|c| (c.at..c.at + c.len).contains(&byte)).max_by_key(|c| c.seq);
            assert_eq!(got, last.map_or(0, |c| c.value), "byte {byte}");
        }
    }

    #[test]
    fn every_copy_taken_has_its_bytes_once_writers_done_returns() {
        const WRITERS: usize = 6;
        const EACH: usize = 400;
        const LEN: usize = 16 * 1024;
        struct Taken {
            dst: usize,
            value: u8,
        }
        let sources: Vec<Vec<u8>> = (0..WRITERS).map(|t| vec![t as u8 + 1; LEN]).collect();
        let mut uploads: Vec<Vec<u8>> = (0..WRITERS * EACH).map(|_| vec![0u8; LEN]).collect();
        let dsts: Vec<usize> = uploads.iter_mut().map(|u| u.as_mut_ptr() as usize).collect();
        let shards: Vec<Mutex<Vec<Taken>>> = (0..WRITERS).map(|_| Mutex::new(Vec::new())).collect();
        let stop = AtomicBool::new(false);
        let mut checked = 0usize;
        std::thread::scope(|s| {
            let writers: Vec<_> = (0..WRITERS)
                .map(|t| {
                    let (shards, sources, dsts) = (&shards, &sources, &dsts);
                    s.spawn(move || {
                        let writing = &SHARD_WRITING[t].0;
                        for i in 0..EACH {
                            let dst = dsts[t * EACH + i];
                            let pending = {
                                let mut q = shards[t].lock().unwrap();
                                let generation = GENERATION.load(Ordering::Relaxed) & 1;
                                writing[generation].fetch_add(1, Ordering::AcqRel);
                                q.push(Taken { dst, value: t as u8 + 1 });
                                Pending { src: sources[t].as_ptr() as usize, dst: dst as *mut u8, len: LEN, writer: &writing[generation], fence: false }
                            };
                            pending.take();
                        }
                    })
                })
                .collect();
            let submitter = s.spawn(|| {
                let mut seen = 0usize;
                while !stop.load(Ordering::Acquire) || seen < WRITERS * EACH {
                    let (taken, generation) = {
                        let mut held: Vec<_> = shards.iter().map(|m| m.lock().unwrap()).collect();
                        let generation = next_generation();
                        let taken: Vec<Taken> = held.iter_mut().flat_map(|q| std::mem::take(&mut **q)).collect();
                        (taken, generation)
                    };
                    writers_done(generation);
                    for c in &taken {
                        let bytes = unsafe { std::slice::from_raw_parts(c.dst as *const u8, LEN) };
                        assert!(bytes.iter().all(|&b| b == c.value), "a copy taken before its bytes were all written");
                    }
                    seen += taken.len();
                    std::thread::yield_now();
                }
                seen
            });
            for w in writers {
                w.join().unwrap();
            }
            stop.store(true, Ordering::Release);
            checked = submitter.join().unwrap();
        });
        assert_eq!(checked, WRITERS * EACH);
        drop(uploads);
    }
}

#[cfg(test)]
mod lanes_free_tests {
    use super::*;

    fn lanes() -> &'static [Lane; LANE_COUNT] {
        Box::leak(Box::new(std::array::from_fn(|_| Lane(Mutex::new(LaneHeld::default())))))
    }

    #[test]
    fn a_held_lane_is_passed_over_only_when_free() {
        let l = lanes();
        let own = l[3].0.lock().unwrap();
        lock_lane(l, 3, true).writes.push(LaneWrite { seq: 0, address: 0, off: 0, len: 0 });
        assert_eq!(l[4].0.lock().unwrap().writes.len(), 1);
        drop(own);
        lock_lane(l, 3, false).writes.push(LaneWrite { seq: 1, address: 0, off: 0, len: 0 });
        assert_eq!(l[3].0.lock().unwrap().writes.len(), 1);
    }

    #[test]
    fn swapped_lanes_keep_the_order_and_every_write() {
        const WRITERS: usize = 6;
        const EACH: usize = 20_000;
        let l = lanes();
        let seq = AtomicU64::new(0);
        let (pending, queued) = (AtomicBool::new(false), AtomicBool::new(false));
        let done = AtomicBool::new(false);
        let taken = std::thread::scope(|s| {
            let writers: Vec<_> = (0..WRITERS)
                .map(|t| {
                    let (seq, pending, queued) = (&seq, &pending, &queued);
                    s.spawn(move || {
                        for _ in 0..EACH {
                            let mut lane = lock_lane(l, t, true);
                            let n = seq.fetch_add(1, Ordering::AcqRel);
                            let off = lane.bytes.len() as u32;
                            lane.bytes.extend_from_slice(&n.to_le_bytes());
                            lane.writes.push(LaneWrite { seq: n, address: t, off, len: 8 });
                            pending.store(true, Ordering::Release);
                            drop(lane);
                            assert!(pending.load(Ordering::Acquire) || queued.load(Ordering::Acquire), "a write hidden from the submission");
                        }
                    })
                })
                .collect();
            let taker = s.spawn(|| {
                let (mut spare, mut next, mut n) = (Vec::new(), 0u64, 0usize);
                loop {
                    let last = done.load(Ordering::Acquire);
                    swap_lanes(l, &mut spare, || {
                        queued.store(true, Ordering::Release);
                        pending.store(false, Ordering::Release);
                    });
                    let mut batch: Vec<u64> = Vec::new();
                    for lane in &mut spare {
                        for w in lane.writes.drain(..) {
                            let at = w.off as usize;
                            assert_eq!(lane.bytes[at..at + 8], w.seq.to_le_bytes());
                            batch.push(w.seq);
                        }
                        lane.bytes.clear();
                    }
                    batch.sort_unstable();
                    for &b in &batch {
                        assert_eq!(b, next, "a write out of order");
                        next += 1;
                    }
                    n += batch.len();
                    if last {
                        return n;
                    }
                }
            });
            for w in writers {
                w.join().unwrap();
            }
            done.store(true, Ordering::Release);
            taker.join().unwrap()
        });
        assert_eq!(taken, WRITERS * EACH);
    }
}

#[cfg(test)]
mod flip_tests {
    use super::*;

    #[test]
    fn lanes_taken_either_way_by_turns_lose_nothing() {
        const WRITERS: usize = 6;
        const EACH: usize = 20_000;
        let lanes: &'static [Lane; LANE_COUNT] =
            Box::leak(Box::new(std::array::from_fn(|_| Lane(Mutex::new(LaneHeld::default())))));
        let (seq, done) = (AtomicU64::new(0), AtomicBool::new(false));
        let next = std::thread::scope(|s| {
            let writers: Vec<_> = (0..WRITERS)
                .map(|t| {
                    let seq = &seq;
                    s.spawn(move || {
                        for i in 0..EACH {
                            let mut lane = lock_lane(lanes, t % 3, i % 7 < 3);
                            let n = seq.fetch_add(1, Ordering::AcqRel);
                            lane.writes.push(LaneWrite { seq: n, address: t, off: 0, len: 0 });
                        }
                    })
                })
                .collect();
            let taker = s.spawn(|| {
                let (mut spare, mut next, mut round) = (Vec::new(), 0u64, 0usize);
                loop {
                    let last = done.load(Ordering::Acquire);
                    round += 1;
                    let mut batch: Vec<u64> = if round.is_multiple_of(2) {
                        swap_lanes(lanes, &mut spare, || {});
                        spare.iter_mut().flat_map(|l| l.writes.drain(..)).map(|w| w.seq).collect()
                    } else {
                        let mut held: Vec<_> = lanes.iter().map(|l| l.0.lock().unwrap()).collect();
                        held.iter_mut().flat_map(|l| l.writes.drain(..)).map(|w| w.seq).collect()
                    };
                    batch.sort_unstable();
                    for b in batch {
                        assert_eq!(b, next, "a write lost or out of order");
                        next += 1;
                    }
                    if last {
                        return next;
                    }
                }
            });
            for w in writers {
                w.join().unwrap();
            }
            done.store(true, Ordering::Release);
            taker.join().unwrap()
        });
        assert_eq!(next, (WRITERS * EACH) as u64);
    }
}

#[cfg(test)]
mod coalesce_tests {
    use super::*;

    #[test]
    fn coalesces_overlapping_touching_and_nearby_outside_cards_own() {
        let heap_start = 0x1000_0000usize;
        let cards_own = vec![(heap_start + 500, heap_start + 600)];
        let mut writes = vec![
            SmallWrite { at: 0, scratch_off: 0, len: 64 },
            SmallWrite { at: 32, scratch_off: 64, len: 64 },
            SmallWrite { at: 224, scratch_off: 128, len: 64 },
            SmallWrite { at: 620, scratch_off: 192, len: 32 },
            SmallWrite { at: 652, scratch_off: 224, len: 32 },
            SmallWrite { at: 2000, scratch_off: 256, len: 16 },
        ];
        let mut blocks = Vec::new();
        coalesce_spans_into(&mut writes, heap_start, &cards_own, &[], 512, MAX_SPAN_BYTES, MAX_BRIDGED_GAP_BYTES, &mut blocks);
        assert_eq!(blocks.len(), 3);
        assert_eq!((blocks[0].start, blocks[0].end, blocks[0].has_overlap), (0, 288, true));
        assert_eq!(
            writes[blocks[0].first..blocks[0].first + blocks[0].count]
                .iter()
                .map(|w| w.scratch_off)
                .collect::<Vec<_>>(),
            vec![0, 64, 128]
        );
        assert_eq!((blocks[1].start, blocks[1].end, blocks[1].has_overlap), (620, 684, false));
        assert_eq!(
            writes[blocks[1].first..blocks[1].first + blocks[1].count]
                .iter()
                .map(|w| w.scratch_off)
                .collect::<Vec<_>>(),
            vec![192, 224]
        );
        assert_eq!((blocks[2].start, blocks[2].end, blocks[2].has_overlap), (2000, 2016, false));
    }

    #[test]
    fn a_range_without_a_length_is_kept_by_its_start() {
        assert_eq!(told(1000, 90_000, 100_000), (1000, 90_000));
        assert_eq!(told(1000, 100_000, 100_000), (1000, 1512));
        assert_eq!(told(99_900, 100_000, 100_000), (99_900, 100_000));
    }

    #[test]
    fn no_gap_is_bridged_over_bytes_the_card_wrote() {
        let mut wrote = CardWritten { ranges: Vec::new(), full: false };
        wrote.add(5000, 5040);
        wrote.add(1100, 1140);
        wrote.add(1100, 1140);
        assert_eq!(wrote.ranges, vec![(1100, 1140), (5000, 5040)]);
        let mut writes = vec![
            SmallWrite { at: 64, scratch_off: 0, len: 32 },
            SmallWrite { at: 144, scratch_off: 32, len: 32 },
            SmallWrite { at: 200, scratch_off: 64, len: 32 },
        ];
        let mut blocks = Vec::new();
        coalesce_spans_into(&mut writes, 1000, &[], &wrote.ranges, 512, MAX_SPAN_BYTES, MAX_BRIDGED_GAP_BYTES, &mut blocks);
        let spans: Vec<_> = blocks.iter().map(|b| (b.start, b.end)).collect();
        assert_eq!(spans, vec![(64, 96), (144, 232)]);

        wrote.add(1600, 1700);
        assert_eq!(wrote.ranges, vec![(1100, 1700), (5000, 5040)]);
        assert!(wrote.holds(1200, 1300) && !wrote.holds(1650, 1701) && !wrote.holds(1000, 1101));
        for i in 0..=MAX_CARD_WRITTEN {
            wrote.add(10_000 + i * 4096, 10_004 + i * 4096);
        }
        assert!(wrote.full && wrote.holds(0, 1));
    }

    #[test]
    fn assemble_block_replays_snapshots_chronologically_and_bridges_gaps() {
        let heap_start = 0x2000_0000usize;
        let mut title_mem = vec![0xAAu8; 64];
        let cards_own = vec![(heap_start + 40, heap_start + 48)];
        let mut scratch = Vec::new();
        let mut push_write = |at: u64, bytes: &[u8]| -> SmallWrite {
            let off = scratch.len() as u32;
            scratch.extend_from_slice(bytes);
            SmallWrite { at, scratch_off: off, len: bytes.len() as u32 }
        };
        let w0 = push_write(0, &[0x11; 8]);
        let w1 = push_write(4, &[0x22; 8]);
        title_mem[12..20].fill(0x77);
        let w2 = push_write(20, &[0x33; 8]);
        let w3 = push_write(14, &[0x44; 4]);
        let w4 = push_write(28, &[0x55; 4]);
        let w5 = push_write(50, &[0x66; 4]);
        title_mem[0..12].fill(0xEE);
        title_mem[14..18].fill(0xEE);
        title_mem[20..32].fill(0xEE);

        let mut writes = vec![w0, w1, w2, w3, w4, w5];
        let mut blocks = Vec::new();
        coalesce_spans_into(&mut writes, heap_start, &cards_own, &[], 64, MAX_SPAN_BYTES, MAX_BRIDGED_GAP_BYTES, &mut blocks);
        assert_eq!(blocks.len(), 2, "cards_own must split the two blocks");
        assert_eq!((blocks[0].start, blocks[0].end), (0, 32));
        assert_eq!((blocks[1].start, blocks[1].end), (50, 54));

        let mut out = Vec::new();
        let mut gap_reads = Vec::new();
        let group = &mut writes[blocks[0].first..blocks[0].first + blocks[0].count];
        assemble_block(blocks[0].start, blocks[0].end, group, &scratch, &mut out, |at, dst| {
            gap_reads.push((at, at + dst.len() as u64));
            dst.copy_from_slice(&title_mem[at as usize..at as usize + dst.len()]);
        });
        assert_eq!(gap_reads, vec![(12, 14), (18, 20)]);
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x11; 4]);
        expected.extend_from_slice(&[0x22; 8]);
        expected.extend_from_slice(&[0x77; 2]);
        expected.extend_from_slice(&[0x44; 4]);
        expected.extend_from_slice(&[0x77; 2]);
        expected.extend_from_slice(&[0x33; 8]);
        expected.extend_from_slice(&[0x55; 4]);
        assert_eq!(out, expected);
    }

    #[test]
    fn caps_coalesced_span_and_total_bridged_gap_budget() {
        let heap_start = 0x3000_0000usize;
        let mut writes: Vec<SmallWrite> = (0..2000u32)
            .map(|i| SmallWrite { at: u64::from(i) * (COALESCE_GAP + 1), scratch_off: i, len: 1 })
            .collect();
        let max_span = 64 << 10;
        let max_total_gap = 128 << 10;
        let mut blocks = Vec::new();
        coalesce_spans_into(&mut writes, heap_start, &[], &[], COALESCE_GAP, max_span, max_total_gap, &mut blocks);
        let mut total_gap = 0u64;
        for b in &blocks {
            assert!(b.end - b.start <= max_span, "span {} exceeded cap {}", b.end - b.start, max_span);
            let group = &writes[b.first..b.first + b.count];
            let payload: u64 = group.iter().map(|w| u64::from(w.len)).sum();
            total_gap += (b.end - b.start).saturating_sub(payload);
        }
        assert!(total_gap <= max_total_gap, "total bridged gap {total_gap} exceeded budget {max_total_gap}");
        assert!(blocks.len() > 2, "sparse writes must split once span/gap caps are hit");
    }

    #[test]
    fn pending_metadata_cap_bounds_sparse_one_byte_writes() {
        assert!(!pending_over_cap(MAX_PENDING_WRITES - 1, 0, 1));
        assert!(pending_over_cap(MAX_PENDING_WRITES, 0, 1));
        assert!(!pending_over_cap(0, SCRATCH_CAP - 1, 1));
        assert!(pending_over_cap(0, SCRATCH_CAP, 1));

        let mut writes: Vec<SmallWrite> = (0..600u32)
            .map(|i| SmallWrite { at: u64::from(i) * (COALESCE_GAP + 3), scratch_off: i * 13, len: 13 })
            .collect();
        let mut blocks = Vec::new();
        coalesce_spans_into(&mut writes, 0, &[], &[], COALESCE_GAP, MAX_SPAN_BYTES, MAX_BRIDGED_GAP_BYTES, &mut blocks);
        assert!(blocks.windows(2).all(|w| w[0].end <= w[1].start), "blocks must be disjoint and ordered");
        assert!(blocks.iter().all(|b| b.end - b.start <= MAX_SPAN_BYTES));
    }

    #[test]
    fn compact_keeps_only_unflushed_scratch_bytes_in_order() {
        let mut scratch = vec![1u8, 2, 3, 4, 5, 6];
        let mut pending = vec![
            SmallWrite { at: 10, scratch_off: 2, len: 2 },
            SmallWrite { at: 4, scratch_off: 4, len: 2 },
        ];
        compact_pending_writes(&mut pending, &mut scratch);
        assert_eq!(scratch, vec![3, 4, 5, 6]);
        assert_eq!(pending, vec![
            SmallWrite { at: 10, scratch_off: 0, len: 2 },
            SmallWrite { at: 4, scratch_off: 2, len: 2 },
        ]);
    }
}
