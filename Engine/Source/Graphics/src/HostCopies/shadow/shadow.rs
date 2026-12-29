use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::{HostList, host};
use crate::watch::PAGE;

pub(crate) struct Shadow {
    pub(crate) buffer: ID3D12Resource,
    host_shape: std::sync::OnceLock<(u64, windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS)>,
    data: *mut u8,
    gpu: u64,
    start: u64,
    len: u64,
    copied: Mutex<Vec<u64>>,
    watched: AtomicU8,
    pending: Mutex<Pending>,
    flights: Mutex<Flights>,
    before: Mutex<Option<Vec<u8>>>,
    used: AtomicU64,
    asked: [AtomicU64; 2],
    unsized_asks: AtomicU64,
    id: u64,
    whole_at: AtomicU64,
    card: Option<Card>,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    seen: AtomicU64,
    window: bool,
    skip_taken: bool,
    mapped: bool,
    refused: bool,
    owned: bool,
    taken: bool,
    pieces: bool,
    fed: bool,
    lines: Option<Lines>,
    uploaded: Option<Arc<crate::bufobj::Object>>,
    unzeroed: bool,
    tail_zeroed: AtomicBool,
    bufobj_mirror: Mutex<Option<Vec<u8>>>,
    bufobj_unsent: std::sync::atomic::AtomicU32,
    bufobj_watched: Mutex<compare::Watched>,
    card_writes: AtomicBool,
    readback: Option<Arc<crate::copyback::readbacks::Readback>>,
    held: crate::finals::Held,
    slab: Option<crate::ownedslab::Placed>,
    self_weak: std::sync::OnceLock<std::sync::Weak<Shadow>>,
    direct_map: usize,
    direct_bytes: u64,
}

struct Lines {
    bytes: u64,
    home: Mutex<Home>,
    mapped: usize,
    in_window: bool,
}

struct Home {
    heap: windows::Win32::Graphics::Direct3D12::ID3D12Heap,
    made: Vec<(u64, ID3D12Resource)>,
    written: Option<ID3D12Resource>,
    movable: bool,
}

const LEAD: u64 = 2 << 16;

fn grid_start(offset: u64, element: u64, lead: u64) -> Option<u64> {
    const LINE: u64 = 1 << 16;
    if element == 0 {
        return None;
    }
    let at = lead.checked_add(offset)?;
    let above = (1..element).map(|k| lead + k * LINE);
    let below = (1..element).filter_map(|k| lead.checked_sub(k * LINE));
    above.chain(below).find(|&from| from <= at && (at - from).is_multiple_of(element))
}

struct Card {
    staging: ID3D12Resource,
    before: Mutex<Option<ID3D12Resource>>,
    dirty: Mutex<Vec<(usize, usize)>>,
    sent: Mutex<Vec<(usize, usize, u64)>>,
    touched: AtomicBool,
    size: u64,
}

pub(crate) static SMALL: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) static MERGE_SETTLES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

const CARD_LEAST: u64 = 1 << 20;

fn card_least() -> u64 {
    static LEAST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LEAST.get_or_init(|| {
        let asked = std::env::var("LEILA_CARD_LEAST_KB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        let least = asked.map_or(CARD_LEAST, |kb| kb.max(64) << 10);
        if asked.is_some() {
            tracing::info!(kb = least >> 10, "copies in the card's memory: from this size up (LEILA_CARD_LEAST_KB)");
        }
        least
    })
}
const CARD_MOST: u64 = 1024 << 20;

fn card_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        let asked = std::env::var("LEILA_COPY_CARD_MAX_MB").ok();
        let most = card_most_for(asked.as_deref(), crate::cardmem::figures().map(|f| f.budget));
        if asked.is_some_and(|v| !v.trim().is_empty()) {
            tracing::info!(mb = most >> 20, "copies in the card's memory: at most this much (LEILA_COPY_CARD_MAX_MB)");
        }
        most
    })
}

fn card_most_for(asked: Option<&str>, budget: Option<u64>) -> u64 {
    let Some(asked) = asked.map(str::trim).filter(|v| !v.is_empty()) else {
        return CARD_MOST;
    };
    if asked.eq_ignore_ascii_case("auto") {
        return budget.map_or(CARD_MOST, |budget| (budget / 4).clamp(1024 << 20, 4096 << 20));
    }
    match asked.parse::<u64>() {
        Ok(mb) => mb.clamp(64, 8192) << 20,
        Err(_) => {
            tracing::warn!(value = asked, "LEILA_COPY_CARD_MAX_MB: not MiB or `auto`; the default holds");
            CARD_MOST
        }
    }
}

#[cfg(test)]
mod card_most_tests {
    use super::{CARD_MOST, card_most_for};

    #[test]
    fn the_card_copy_ceiling_is_unchanged_unless_asked_for() {
        let gb = |n: u64| n << 30;
        assert_eq!(card_most_for(None, Some(15 * gb(1))), CARD_MOST);
        assert_eq!(card_most_for(Some(""), Some(15 * gb(1))), CARD_MOST);
        assert_eq!(card_most_for(Some("  "), None), CARD_MOST);
        assert_eq!(card_most_for(Some("lots"), Some(15 * gb(1))), CARD_MOST);
    }

    #[test]
    fn a_number_is_megabytes_clamped_and_auto_follows_the_card_budget() {
        assert_eq!(card_most_for(Some("3072"), None), 3072 << 20);
        assert_eq!(card_most_for(Some(" 2048 "), None), 2048 << 20);
        assert_eq!(card_most_for(Some("1"), None), 64 << 20);
        assert_eq!(card_most_for(Some("999999"), None), 8192 << 20);
        let gb = |n: u64| n << 30;
        assert_eq!(card_most_for(Some("auto"), Some(15 * gb(1))), 15 * gb(1) / 4);
        assert_eq!(card_most_for(Some("AUTO"), Some(20 * gb(1))), 4096 << 20);
        assert_eq!(card_most_for(Some("auto"), Some(7 * gb(1))), 7 * gb(1) / 4);
        assert_eq!(card_most_for(Some("auto"), Some(2 * gb(1))), 1024 << 20);
        assert_eq!(card_most_for(Some("auto"), None), CARD_MOST);
    }
}

static CARD_BYTES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

static CARDED: Mutex<Vec<std::sync::Weak<Shadow>>> = Mutex::new(Vec::new());

static TOUCHED: Mutex<Vec<std::sync::Weak<Shadow>>> = Mutex::new(Vec::new());
static TOUCHED_CALLS: AtomicU64 = AtomicU64::new(0);

fn touched_switch(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

fn touched_only() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LEILA_CARD_DIRTY_TOUCHED").ok();
        let on = touched_switch(raw.as_deref());
        if on {
            tracing::info!("copies in the card's memory: only touched copies checked at a submission (LEILA_CARD_DIRTY_TOUCHED)");
        }
        on
    })
}

pub(crate) static CARD_STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

#[inline(always)]
pub(crate) fn count_card_stat(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    CARD_STATS[i].fetch_add(n, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n);
}

pub(crate) fn card_stats() -> [u64; 10] {
    let mut out = [0u64; 10];
    for (i, stat) in CARD_STATS.iter().enumerate() {
        out[i] = stat.swap(0, Ordering::Relaxed);
    }
    out[7] = CARDED.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|w| w.strong_count() > 0).count() as u64;
    out[8] = CARD_BYTES[0].load(Ordering::Relaxed);
    out[9] = CARD_BYTES[1].load(Ordering::Relaxed);
    out
}

pub(crate) fn card_hash_bytes(size: u64) -> u64 {
    (size / PIECE as u64 + 2) * 16
}

fn uma_single_copy() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_UMA_SINGLE_COPY"))
}

fn single_copy(switch_on: bool, uma: bool) -> bool {
    switch_on && uma
}

fn card_for(size: u64) -> Option<ID3D12Resource> {
    let (least, most) = (card_least(), card_most());
    if size < least || size >= 1 << 30 {
        return None;
    }
    let host = host()?;
    if single_copy(uma_single_copy(), host.is_uma()) {
        static SAID: Once = Once::new();
        SAID.call_once(|| tracing::info!("host copy: single-copy UMA mode active (LEILA_UMA_SINGLE_COPY=1)"));
        return None;
    }
    if !host.card_ready() {
        return None;
    }
    if !crate::host::host_ram_ok() {
        return None;
    }
    if !crate::cardmem::may_place(size) {
        return None;
    }
    if CARD_BYTES[0].fetch_add(size, Ordering::Relaxed) + size > most {
        CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
        return None;
    }
    let buffer = host.uav_buffer(crate::hostmem::Pool::Copies, size);
    if buffer.is_none() {
        CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
    }
    buffer
}

const WINDOW_MAPPED_MOST: u64 = 4096 << 20;

fn window_mapped_most_for(budget: Option<u64>) -> u64 {
    match budget {
        Some(budget) => WINDOW_MAPPED_MOST.max(budget / 2),
        None => WINDOW_MAPPED_MOST,
    }
}

fn window_mapped_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        let auto = std::env::var("LEILA_COPY_CARD_MAX_MB")
            .ok()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("auto"));
        if auto {
            window_mapped_most_for(crate::cardmem::figures().map(|f| f.budget))
        } else {
            WINDOW_MAPPED_MOST
        }
    })
}

pub(crate) static MAPPED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(crate) static MAPPED_READ: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn mapped_read(caller: usize, bytes: usize) {
    #[cfg(feature = "diagnostics")]
    MAPPED_READ[caller].fetch_add(bytes as u64, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (caller, bytes);
}

pub(crate) static RACE: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

pub(crate) fn race(kind: usize, what: impl FnOnce() -> String) {
    let n = RACE[kind].fetch_add(1, Ordering::Relaxed);
    static SAID: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
    if kind != 6 && SAID[kind].fetch_add(1, Ordering::Relaxed) < 8 {
        tracing::warn!(kind, count = n + 1, "shader-written bytes at risk: {}", what());
    }
}

fn object_direct_wanted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_OBJECT_DIRECT"))
}

static DIRECT_ALIVE: AtomicU64 = AtomicU64::new(0);
static DIRECT_MADE: AtomicU64 = AtomicU64::new(0);
static DIRECT_FALLBACK: AtomicU64 = AtomicU64::new(0);
const DIRECT_MOST: u64 = 1024 << 20;

static DIRECT_UPLOADS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) fn direct_uploads() -> [u64; 2] {
    DIRECT_UPLOADS.each_ref().map(|v| v.swap(0, Ordering::Relaxed))
}

fn direct_ptr(shadow: &Shadow) -> Option<*mut u8> {
    (shadow.direct_map != 0 && shadow.readback.is_none()).then_some(shadow.direct_map as *mut u8)
}

fn direct_mapped_for(size: u64) -> Option<(ID3D12Resource, *mut u8, u64)> {
    if !object_direct_wanted() {
        return None;
    }
    let host = host()?;
    if size <= crate::copyheaps::MOST && host.upload_heaps_supported() {
        let charge = size;
        if reserve_direct(charge) {
            let h = &host;
            if let Some((buffer, data)) =
                crate::copyheaps::mapped_buffer(size, |heap, offset| h.mapped_buffer_from(heap, offset, size))
            {
                note_direct();
                return Some((buffer, data, charge));
            }
            DIRECT_ALIVE.fetch_sub(charge, Ordering::Relaxed);
        }
    }
    let charge = size.max(crate::copyheaps::SLAB);
    if reserve_direct(charge) {
        if let Some((buffer, data)) = host.card_mapped_buffer_as(crate::hostmem::Pool::Copies, size, true) {
            note_direct();
            return Some((buffer, data, charge));
        }
        DIRECT_ALIVE.fetch_sub(charge, Ordering::Relaxed);
    }
    if !host.upload_heaps_supported() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                "buffer objects' and taken buffers' copies stay on the copy queue: the host has no GPU upload heaps \
                 (LEILA_OBJECT_DIRECT=1)"
            );
        });
    }
    None
}

fn direct_within_cap(alive: u64, charge: u64) -> bool {
    alive.saturating_add(charge) <= DIRECT_MOST
}

fn reserve_direct(charge: u64) -> bool {
    let before = DIRECT_ALIVE.fetch_add(charge, Ordering::Relaxed);
    if !direct_within_cap(before, charge) || !crate::cardmem::may_place(charge) {
        DIRECT_ALIVE.fetch_sub(charge, Ordering::Relaxed);
        DIRECT_FALLBACK.fetch_add(1, Ordering::Relaxed);
        return false;
    }
    true
}

fn note_direct() {
    if DIRECT_MADE.fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::info!(
            "buffer objects' and taken buffers' copies in card memory the CPU maps (LEILA_OBJECT_DIRECT=1): first uses \
             and write lock closes written in place, not through the copy queue"
        );
    }
}

pub(crate) fn object_direct_line(frames: f64) {
    if !object_direct_written() {
        return;
    }
    let [objects, taken] = direct_uploads();
    let alive = DIRECT_ALIVE.load(Ordering::Relaxed);
    let made = DIRECT_MADE.load(Ordering::Relaxed);
    let fallback = DIRECT_FALLBACK.load(Ordering::Relaxed);
    if objects != 0 || taken != 0 {
        tracing::info!(
            "buffer objects' and taken buffers' copies written in place (LEILA_OBJECT_DIRECT=1) per frame: buffer \
             objects {:.2} MB, taken buffers {:.2} MB; mapped copies alive {:.1} MB, made {made}, refused for room {fallback}",
            objects as f64 / 1e6 / frames,
            taken as f64 / 1e6 / frames,
            alive as f64 / 1e6,
        );
    }
}

fn object_direct_written() -> bool {
    DIRECT_MADE.load(Ordering::Relaxed) != 0
}

fn window_mapped_for(size: u64) -> Result<(ID3D12Resource, *mut u8), bool> {
    let host = host().ok_or(false)?;
    let room = crate::cardmem::may_place(size);
    let most = window_mapped_most();
    if !room || MAPPED[0].fetch_add(size, Ordering::Relaxed) + size > most {
        if room {
            MAPPED[0].fetch_sub(size, Ordering::Relaxed);
        }
        MAPPED[2].fetch_add(1, Ordering::Relaxed);
        return Err(!room);
    }
    let made = host.card_mapped_buffer_as(crate::hostmem::Pool::Copies, size, true);
    if made.is_none() {
        MAPPED[0].fetch_sub(size, Ordering::Relaxed);
    } else {
        MAPPED[1].fetch_add(1, Ordering::Relaxed);
    }
    made.ok_or(false)
}

static ASKED_AGAIN: AtomicU64 = AtomicU64::new(0);

const AGAIN_ROOM: u64 = 384 << 20;

fn asked_again(refused: impl Iterator<Item = ((u64, u64), u64)>, room: u64, most: u64) -> Vec<(u64, u64)> {
    if room < AGAIN_ROOM {
        return Vec::new();
    }
    let mut bytes = 0;
    refused
        .filter(|&(_, len)| {
            let fits = bytes + len <= most;
            bytes += if fits { len } else { 0 };
            fits
        })
        .map(|(key, _)| key)
        .collect()
}

fn ask_again() {
    use crate::cardmem::back;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if !back::on() || now < NEXT.load(Ordering::Relaxed) || !crate::cardhome::plays(now) {
        return;
    }
    NEXT.store(now + back::LOOK_MS, Ordering::Relaxed);
    let room = crate::cardmem::place_room();
    if room < AGAIN_ROOM {
        return;
    }
    let gone: Vec<Arc<Shadow>> = {
        let mut map = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
        let free = map.iter().filter(|(_, s)| {
            s.refused
                && !s.owned
                && Arc::strong_count(s) == 1
                && crate::host::long_ago(s.used.load(Ordering::Relaxed), 0, 4)
                && crate::host::references(&s.buffer) == 1
        });
        let keys = asked_again(free.map(|(key, s)| (*key, s.len)), room, back::LOOK_BYTES);
        keys.into_iter().filter_map(|key| map.remove(&key)).collect()
    };
    if gone.is_empty() {
        return;
    }
    let count = ASKED_AGAIN.fetch_add(gone.len() as u64, Ordering::Relaxed) + gone.len() as u64;
    if count.ilog2() != (count - gone.len() as u64).checked_ilog2().unwrap_or(u32::MAX) {
        tracing::info!("host copy: {count} windows refused a place on the card were asked for again since the start (LEILA_CARD_RETURN)");
    }
    for shadow in gone {
        crate::host::retire_release(shadow.len as usize, shadow);
    }
}

fn note_carded_in<T>(carded: &Mutex<Vec<std::sync::Weak<T>>>, shadow: &Arc<T>) {
    let mut carded = carded.lock().unwrap_or_else(|e| e.into_inner());
    carded.retain(|weak| weak.strong_count() > 0);
    carded.push(Arc::downgrade(shadow));
}

fn card_dirty_from<T>(
    carded: &Mutex<Vec<std::sync::Weak<T>>>,
    mut take_dirty: impl FnMut(&T) -> Vec<(usize, usize)>,
) -> Vec<(Arc<T>, Vec<(usize, usize)>)> {
    let mut out = Vec::new();
    let mut carded = carded.lock().unwrap_or_else(|e| e.into_inner());
    carded.retain(|weak| {
        let Some(shadow) = weak.upgrade() else {
            return false;
        };
        let ranges = take_dirty(&shadow);
        if !ranges.is_empty() {
            out.push((shadow, joined(ranges)));
        }
        true
    });
    out
}

pub(crate) fn card_dirty(sent_as: u64) -> Vec<(Arc<Shadow>, Vec<(usize, usize)>)> {
    if touched_only() {
        return card_dirty_touched(sent_as);
    }
    let fetched = RELAY_FETCHED.load(Ordering::Acquire);
    card_dirty_from(&CARDED, |shadow| {
        shadow
            .card
            .as_ref()
            .map(|c| {
                let mut dirty = c.dirty.lock().unwrap_or_else(|e| e.into_inner());
                let ranges = std::mem::take(&mut *dirty);
                let mut sent = c.sent.lock().unwrap_or_else(|e| e.into_inner());
                sent.retain(|s| s.2 > fetched);
                sent.extend(ranges.iter().map(|&(a, b)| (a, b, sent_as)));
                ranges
            })
            .unwrap_or_default()
    })
}

fn card_dirty_touched(sent_as: u64) -> Vec<(Arc<Shadow>, Vec<(usize, usize)>)> {
    let fetched = RELAY_FETCHED.load(Ordering::Acquire);
    let touched = {
        let mut queue = TOUCHED.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *queue)
    };
    if TOUCHED_CALLS.fetch_add(1, Ordering::Relaxed) % 256 == 255 {
        CARDED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|weak| weak.strong_count() > 0);
    }
    let mut out = Vec::new();
    for weak in touched {
        let Some(shadow) = weak.upgrade() else {
            continue;
        };
        let Some(card) = shadow.card.as_ref() else {
            continue;
        };
        if !card.touched.swap(false, Ordering::AcqRel) {
            continue;
        }
        let ranges = {
            let mut dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
            let ranges = std::mem::take(&mut *dirty);
            let mut sent = card.sent.lock().unwrap_or_else(|e| e.into_inner());
            sent.retain(|s| s.2 > fetched);
            sent.extend(ranges.iter().map(|&(a, b)| (a, b, sent_as)));
            drop(sent);
            drop(dirty);
            ranges
        };
        if !ranges.is_empty() {
            out.push((shadow, joined(ranges)));
        }
    }
    out
}

pub(crate) fn joined(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.sort_unstable();
    ranges.dedup_by(|next, last| {
        if next.0 > last.1 {
            return false;
        }
        last.1 = last.1.max(next.1);
        true
    });
    ranges
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CardSpan {
    pub(crate) from: u32,
    pub(crate) to: u32,
    pub(crate) first: u32,
    pub(crate) pieces: u32,
    pub(crate) skew: u32,
}

fn card_span_of(start: usize, from: usize, to: usize) -> CardSpan {
    let pieces = pieces_of(start, from, to);
    CardSpan {
        from: from as u32,
        to: to as u32,
        first: pieces.start as u32,
        pieces: pieces.len() as u32,
        skew: (start % PIECE) as u32,
    }
}

fn card_piece_of(start: usize, len: usize, span: &CardSpan, i: u32) -> (usize, usize) {
    let (lo, hi) = piece_at(start, len, (span.first + i) as usize);
    (lo.max(span.from as usize), hi.min(span.to as usize))
}

static PREPARED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn preparing(number: u64) {
    PREPARED.store(number, Ordering::Relaxed);
}

static RELAY_FETCHED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn relay_fetched(number: u64) {
    RELAY_FETCHED.fetch_max(number, Ordering::AcqRel);
}

#[derive(Default)]
struct Pending {
    list: Vec<(usize, usize)>,
    set: crate::host::FastSet<(usize, usize)>,
    closed: crate::host::FastSet<(usize, usize)>,
}

impl Pending {
    fn contains(&self, range: &(usize, usize)) -> bool {
        self.set.contains(range)
    }

    fn push(&mut self, range: (usize, usize)) {
        if self.set.insert(range) {
            self.list.push(range);
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&(usize, usize)) -> bool) {
        let (set, closed) = (&mut self.set, &mut self.closed);
        self.list.retain(|r| {
            let kept = keep(r);
            if !kept {
                set.remove(r);
                closed.remove(r);
            }
            kept
        });
    }

    fn closed(&self, range: &(usize, usize)) -> bool {
        !self.closed.is_empty() && self.closed.contains(range)
    }
}

impl std::ops::Deref for Pending {
    type Target = [(usize, usize)];
    fn deref(&self) -> &[(usize, usize)] {
        &self.list
    }
}

#[derive(Default)]
struct Flights(crate::host::FastMap<(usize, usize), (u32, u64)>);

impl Flights {
    fn declare(&mut self, range: (usize, usize), number: u64) {
        let f = self.0.entry(range).or_insert((0, 0));
        if f.0 == 0 || f.1 != number {
            f.0 += 1;
            f.1 = number;
        }
    }

    fn done(&mut self, ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut free = Vec::new();
        for range in ranges {
            match self.0.get_mut(range) {
                Some(f) => {
                    f.0 = f.0.saturating_sub(1);
                    if f.0 == 0 {
                        self.0.remove(range);
                        free.push(*range);
                    }
                }
                None => free.push(*range),
            }
        }
        free
    }
}

fn merge_piece(now: &[u8], was: &[u8], title: &mut [u8], at: usize, runs: &mut Vec<(usize, usize)>) {
    for (a, n) in changed_runs(now, was) {
        let (card, title) = (&now[a..a + n], &mut title[a..a + n]);
        if title != card {
            title.copy_from_slice(card);
            runs.push((at + a, n));
        }
    }
}

fn store_runs(start: usize, bytes: &[u8], runs: &[(usize, usize)], failed: &mut Vec<(usize, usize)>) -> usize {
    let (Some(&(first, _)), Some(&(last, n))) = (runs.first(), runs.last()) else {
        return 0;
    };
    let mut stored = 0;
    crate::watch::our_write(start + first, last + n - first, || {
        for &(a, n) in runs {
            if crate::host::write_mapped((start + a) as *mut u8, bytes[a..a + n].as_ptr(), n) {
                stored += n;
            } else {
                failed.push((a, n));
            }
        }
    });
    #[cfg(feature = "diagnostics")]
    for (count, v) in STORED.iter().zip([1, runs.len(), last + n - first, stored]) {
        count.fetch_add(v as u64, Ordering::Relaxed);
    }
    stored
}

fn take_stored(held: &mut [u8], now: &[u8], from: usize, failed: &[(usize, usize)]) {
    let end = from + held.len();
    let mut at = from;
    for &(a, n) in failed {
        let (a, b) = (a.max(from), (a + n).min(end));
        if a >= b {
            continue;
        }
        if at < a {
            held[at - from..a - from].copy_from_slice(&now[at - from..a - from]);
        }
        at = at.max(b);
    }
    if at < end {
        held[at - from..].copy_from_slice(&now[at - from..]);
    }
}

#[cfg(feature = "diagnostics")]
static STORED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(crate) fn outside(from: usize, to: usize, skip: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    outside_many(&[(from, to)], skip)
}

#[inline]
fn copy_parts(
    from: usize,
    to: usize,
    window: bool,
    owned: bool,
    skip_taken: bool,
    taken: impl FnOnce() -> Vec<(usize, usize)>,
) -> Option<Vec<(usize, usize)>> {
    if !window || owned || !skip_taken {
        return None;
    }
    let taken = taken();
    (!taken.is_empty()).then(|| outside(from, to, taken))
}

#[inline]
fn copy_guarded_parts<G>(
    parts: impl IntoIterator<Item = (usize, usize)>,
    mut guard: impl FnMut(usize, usize) -> Option<G>,
    mut copy: impl FnMut(usize, usize) -> usize,
    mut changed: impl FnMut(usize, usize),
) -> usize {
    let mut copied = 0;
    for (lo, hi) in parts {
        let Some(ownership) = guard(lo, hi - lo) else {
            continue;
        };
        copied += copy(lo, hi);
        drop(ownership);
        changed(lo, hi);
    }
    copied
}

fn outside_many(ranges: &[(usize, usize)], mut skip: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    skip.sort_unstable();
    let mut out = Vec::new();
    let mut rest = skip.as_slice();
    for &(mut at, to) in ranges {
        while let Some(&(a, b)) = rest.first() {
            if a >= to {
                break;
            }
            if b > at {
                if a > at {
                    out.push((at, a));
                }
                at = b;
                if at >= to {
                    break;
                }
            }
            rest = &rest[1..];
        }
        if at < to {
            out.push((at, to));
        }
    }
    out
}

#[test]
fn exact_refresh_subtracts_spanning_writes_from_each_read() {
    let reads = joined(vec![(30, 40), (1, 5), (10, 20), (4, 8), (31, 33), (40, 42)]);
    assert_eq!(reads, [(1, 8), (10, 20), (30, 42)]);
    let busy = vec![(36, 38), (3, 32), (5, 6), (0, 1), (12, 31), (42, 44), (38, 41)];
    assert_eq!(outside_many(&reads, busy), [(1, 3), (32, 36), (41, 42)]);
    assert_eq!(outside_many(&reads, vec![]), reads);
    assert!(outside_many(&reads, vec![(0, 50)]).is_empty());

    for seed in 0..128 {
        let spans = |step: usize| {
            (1..=12).map(|k| {
                let a = (seed * k + step * k * k) % 97;
                (a, a + 1 + (seed ^ k) % 8)
            }).collect::<Vec<_>>()
        };
        let (asked, busy) = (spans(11), spans(17));
        let gaps = outside_many(&joined(asked.clone()), busy.clone());
        assert!(gaps.windows(2).all(|pair| pair[0].1 < pair[1].0));
        for i in 0..105 {
            let has = |v: &[(usize, usize)]| v.iter().any(|&(a, b)| a <= i && i < b);
            assert_eq!(has(&gaps), has(&asked) && !has(&busy));
        }
    }
}

static POOL: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

fn pooled(n: usize) -> Vec<u8> {
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    let most = n.saturating_mul(4).max(1 << 20);
    let fit = pool
        .iter()
        .enumerate()
        .filter(|(_, v)| v.capacity() >= n && v.capacity() <= most)
        .min_by_key(|(_, v)| v.capacity())
        .map(|(i, _)| i);
    let mut v = match fit {
        Some(i) => pool.swap_remove(i),
        None => Vec::with_capacity(n),
    };
    v.clear();
    v
}

const SNAPSHOT_POOL_KEPT: usize = 64 << 20;

fn give_back(v: Vec<u8>) {
    if v.capacity() == 0 || v.capacity() > SNAPSHOT_POOL_KEPT {
        return;
    }
    let dropped = {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        pool.push(v);
        pool.sort_by_key(|v| std::cmp::Reverse(v.capacity()));
        let mut dropped = if pool.len() > 8 {
            pool.drain(8..).collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let mut total = 0usize;
        let mut i = 0;
        while i < pool.len() {
            let next = total.saturating_add(pool[i].capacity());
            if next <= SNAPSHOT_POOL_KEPT {
                total = next;
                i += 1;
            } else {
                dropped.push(pool.remove(i));
            }
        }
        dropped
    };
    drop(dropped);
}

const NOT_WATCHED: u8 = 2;

const DIFF_CHUNK: usize = 32;

#[derive(Clone, Copy)]
struct SimdChoice {
    avx2: bool,
    avx512: bool,
}

fn simd_choice() -> SimdChoice {
    static CHOICE: std::sync::OnceLock<SimdChoice> = std::sync::OnceLock::new();
    *CHOICE.get_or_init(|| {
        let off = SimdChoice { avx2: false, avx512: false };
        if !crate::perf_flags::opt_shadow_simd() {
            return off;
        }
        #[cfg(target_arch = "x86_64")]
        {
            let avx2 = std::arch::is_x86_feature_detected!("avx2");
            let avx512 = avx2
                && std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("avx512bw");
            return SimdChoice { avx2, avx512 };
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            off
        }
    })
}

fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    #[cfg(target_arch = "x86_64")]
    if len > 0 {
        let choice = simd_choice();
        if choice.avx512 && len >= 64 {
            return unsafe { first_difference_avx512(&a[..len], &b[..len]) };
        }
        if choice.avx2 && len >= 32 {
            return unsafe { first_difference_avx2(&a[..len], &b[..len]) };
        }
    }
    first_difference_generic(a, b)
}

fn first_difference_generic(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    let (a_chunks, a_tail) = a[..len].as_chunks::<DIFF_CHUNK>();
    let (b_chunks, b_tail) = b[..len].as_chunks::<DIFF_CHUNK>();
    let (offset, a, b) = match a_chunks.iter().zip(b_chunks).position(|(x, y)| x != y) {
        Some(i) => (i * DIFF_CHUNK, &a_chunks[i][..], &b_chunks[i][..]),
        None => (len - a_tail.len(), a_tail, b_tail),
    };
    a.iter().zip(b).position(|(x, y)| x != y).map(|i| offset + i)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn first_difference_avx2(a: &[u8], b: &[u8]) -> Option<usize> {
    use std::arch::x86_64::{__m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8};
    let n = a.len().min(b.len());
    let (pa, pb) = (a.as_ptr(), b.as_ptr());
    let mut i = 0usize;
    while i + 32 <= n {
        let eq = unsafe {
            let va = _mm256_loadu_si256(pa.add(i) as *const __m256i);
            let vb = _mm256_loadu_si256(pb.add(i) as *const __m256i);
            _mm256_movemask_epi8(_mm256_cmpeq_epi8(va, vb)) as u32
        };
        if eq != u32::MAX {
            return Some(i + (!eq).trailing_zeros() as usize);
        }
        i += 32;
    }
    while i + 8 <= n {
        if a[i..i + 8] != b[i..i + 8] {
            break;
        }
        i += 8;
    }
    while i < n {
        if a[i] != b[i] {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[target_feature(enable = "avx512bw")]
unsafe fn first_difference_avx512(a: &[u8], b: &[u8]) -> Option<usize> {
    use std::arch::x86_64::{_mm512_cmpeq_epi8_mask, _mm512_loadu_si512};
    let n = a.len().min(b.len());
    let (pa, pb) = (a.as_ptr(), b.as_ptr());
    let mut i = 0usize;
    while i + 64 <= n {
        let eq = unsafe {
            let va = _mm512_loadu_si512(pa.add(i) as *const _);
            let vb = _mm512_loadu_si512(pb.add(i) as *const _);
            _mm512_cmpeq_epi8_mask(va, vb)
        };
        if eq != u64::MAX {
            return Some(i + (!eq).trailing_zeros() as usize);
        }
        i += 64;
    }
    while i + 8 <= n {
        if a[i..i + 8] != b[i..i + 8] {
            break;
        }
        i += 8;
    }
    while i < n {
        if a[i] != b[i] {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn last_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    #[cfg(target_arch = "x86_64")]
    if len > 0 {
        let choice = simd_choice();
        if choice.avx512 && len >= 64 {
            return unsafe { last_difference_avx512(&a[..len], &b[..len]) };
        }
        if choice.avx2 && len >= 32 {
            return unsafe { last_difference_avx2(&a[..len], &b[..len]) };
        }
    }
    last_difference_generic(a, b)
}

fn last_difference_generic(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    let (a_chunks, a_tail) = a[..len].as_chunks::<DIFF_CHUNK>();
    let (b_chunks, b_tail) = b[..len].as_chunks::<DIFF_CHUNK>();
    if let Some(i) = a_tail.iter().zip(b_tail).rposition(|(x, y)| x != y) {
        return Some(len - a_tail.len() + i);
    }
    let chunk = a_chunks.iter().zip(b_chunks).rposition(|(x, y)| x != y)?;
    a_chunks[chunk]
        .iter()
        .zip(&b_chunks[chunk])
        .rposition(|(x, y)| x != y)
        .map(|i| chunk * DIFF_CHUNK + i)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn last_difference_avx2(a: &[u8], b: &[u8]) -> Option<usize> {
    use std::arch::x86_64::{__m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8};
    let n = a.len().min(b.len());
    let (pa, pb) = (a.as_ptr(), b.as_ptr());
    let mut i = n;
    while i >= 32 {
        let base = i - 32;
        let eq = unsafe {
            let va = _mm256_loadu_si256(pa.add(base) as *const __m256i);
            let vb = _mm256_loadu_si256(pb.add(base) as *const __m256i);
            _mm256_movemask_epi8(_mm256_cmpeq_epi8(va, vb)) as u32
        };
        if eq != u32::MAX {
            let diff = !eq;
            return Some(base + (31 - diff.leading_zeros() as usize));
        }
        i = base;
    }
    while i >= 8 {
        let base = i - 8;
        if a[base..i] != b[base..i] {
            let mut j = i;
            while j > base {
                j -= 1;
                if a[j] != b[j] {
                    return Some(j);
                }
            }
        }
        i = base;
    }
    let mut j = i;
    while j > 0 {
        j -= 1;
        if a[j] != b[j] {
            return Some(j);
        }
    }
    None
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[target_feature(enable = "avx512bw")]
unsafe fn last_difference_avx512(a: &[u8], b: &[u8]) -> Option<usize> {
    use std::arch::x86_64::{_mm512_cmpeq_epi8_mask, _mm512_loadu_si512};
    let n = a.len().min(b.len());
    let (pa, pb) = (a.as_ptr(), b.as_ptr());
    let mut i = n;
    while i >= 64 {
        let base = i - 64;
        let eq = unsafe {
            let va = _mm512_loadu_si512(pa.add(base) as *const _);
            let vb = _mm512_loadu_si512(pb.add(base) as *const _);
            _mm512_cmpeq_epi8_mask(va, vb)
        };
        if eq != u64::MAX {
            let diff = !eq;
            return Some(base + (63 - diff.leading_zeros() as usize));
        }
        i = base;
    }
    while i >= 8 {
        let base = i - 8;
        if a[base..i] != b[base..i] {
            let mut j = i;
            while j > base {
                j -= 1;
                if a[j] != b[j] {
                    return Some(j);
                }
            }
        }
        i = base;
    }
    let mut j = i;
    while j > 0 {
        j -= 1;
        if a[j] != b[j] {
            return Some(j);
        }
    }
    None
}

const PIECE: usize = 64 << 10;

mod compare;
pub(crate) use compare::{idle as compare_idle, line as compare_line};
#[cfg(not(feature = "diagnostics"))]
mod later;
mod wide_small;
pub(crate) use wide_small::Work;

type Job = Box<dyn FnOnce() + Send>;

struct Workers {
    jobs: Mutex<Vec<WideBatch>>,
    more: std::sync::Condvar,
}

struct WideBatch {
    id: u64,
    jobs: std::collections::VecDeque<Job>,
}

thread_local! {
    static WIDE_BEHIND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn wide_behind() {
    WIDE_BEHIND.with(|b| b.set(true));
}

#[cfg(feature = "diagnostics")]
static WIDE_POOL: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

#[cfg(feature = "diagnostics")]
pub(crate) fn wide_stats() -> [u64; 7] {
    std::array::from_fn(|i| WIDE_POOL[i].swap(0, Ordering::Relaxed))
}

fn next_job(batches: &mut Vec<WideBatch>) -> Option<Job> {
    let pick = batches.iter().position(|b| !b.jobs.is_empty())?;
    let job = batches[pick].jobs.pop_front();
    batches.retain(|b| !b.jobs.is_empty());
    job
}

fn wide_threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get() / 4).clamp(2, 6)
}

fn workers() -> &'static Workers {
    static WORKERS: std::sync::OnceLock<Workers> = std::sync::OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let workers = WORKERS.get_or_init(|| Workers {
        jobs: Mutex::new(Vec::new()),
        more: std::sync::Condvar::new(),
    });
    STARTED.call_once(|| {
        let n = wide_threads();
        for i in 0..n {
            let _ = std::thread::Builder::new().name(format!("leila-wide-{i}")).spawn(move || {
                crate::host::frame_thread();
                let workers = WORKERS.get().expect("made above");
                loop {
                    let job = {
                        let mut jobs = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
                        let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                        loop {
                            if let Some(job) = next_job(&mut jobs) {
                                break job;
                            }
                            jobs = workers.more.wait(jobs).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let _zone = leila_tracy::zone!("refresh job");
                    job();
                }
            });
        }
    });
    workers
}

fn wide(work: Work, jobs: Vec<Job>) {
    wide_with(wide_small::on(), work, jobs);
}

fn wide_with(small: bool, work: Work, jobs: Vec<Job>) {
    let _zone = leila_tracy::zone!("refreshes spread over threads");
    let threads = wide_threads();
    let wide_small::Plan::Wake(wake) = wide_small::plan(small, work, jobs.len(), threads) else {
        for job in jobs {
            job();
        }
        return;
    };
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let id = CALLS.fetch_add(1, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    let behind = WIDE_BEHIND.with(|b| b.get());
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let workers = workers();
    let left = Arc::new((Mutex::new(jobs.len()), std::sync::Condvar::new()));
    {
        let mut queue = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let jobs = jobs
            .into_iter()
            .map(|job| {
                let left = left.clone();
                Box::new(move || {
                    job();
                    let mut n = left.0.lock().unwrap_or_else(|e| e.into_inner());
                    *n -= 1;
                    if *n == 0 {
                        left.1.notify_all();
                    }
                }) as Job
            })
            .collect();
        queue.push(WideBatch { id, jobs });
    }
    for _ in 0..wake {
        workers.more.notify_one();
    }
    loop {
        let job = {
            let mut queue = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
            let foreign = queue.iter().position(|b| !b.jobs.is_empty()).is_some_and(|i| queue[i].id != id);
            let job = next_job(&mut queue);
            if foreign && job.is_some() {
                #[cfg(feature = "diagnostics")]
                WIDE_POOL[6].fetch_add(1, Ordering::Relaxed);
            }
            job
        };
        match job {
            Some(job) => {
                let _zone = leila_tracy::zone!("refresh job");
                job()
            }
            None => break,
        }
    }
    #[cfg(feature = "diagnostics")]
    let ran = started.elapsed();
    let mut n = left.0.lock().unwrap_or_else(|e| e.into_inner());
    let _noted = crate::stall::doing(crate::stall::Doing::WideWait, *n as u64);
    while *n > 0 {
        n = left.1.wait(n).unwrap_or_else(|e| e.into_inner());
    }
    drop(n);
    #[cfg(feature = "diagnostics")]
    {
        let at = if behind { 3 } else { 0 };
        WIDE_POOL[at].fetch_add(1, Ordering::Relaxed);
        WIDE_POOL[at + 1].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        WIDE_POOL[at + 2].fetch_add(started.elapsed().saturating_sub(ran).as_micros() as u64, Ordering::Relaxed);
    }
}

pub(crate) fn wide_run(work: Work, jobs: Vec<Box<dyn FnOnce() + Send>>) {
    wide(work, jobs);
}

const WIDE_JOB: usize = 1 << 20;

static SNAPS: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());

pub(crate) fn take_snapshots() {
    let _zone = leila_tracy::zone!("snapshots of ranges shaders may write");
    let snaps = std::mem::take(&mut *SNAPS.lock().unwrap_or_else(|e| e.into_inner()));
    if snaps.is_empty() {
        return;
    }
    RACE[6].fetch_add(snaps.len() as u64, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    let _timed = Timed(std::time::Instant::now(), 9);
    #[cfg(feature = "diagnostics")]
    SNAP_STATS[8].fetch_add(1, Ordering::Relaxed);
    crate::submitzones::count(11, snaps.iter().map(|s| s.2 as u64).sum());
    let work = Work::bytes(snaps.len(), snaps.iter().map(|s| s.2).sum());
    wide(work, copy_jobs(snaps));
}

#[cfg(feature = "diagnostics")]
static GAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

#[cfg(feature = "diagnostics")]
pub(crate) fn gaps_stats() -> [u64; 2] {
    std::array::from_fn(|i| GAPS[i].swap(0, Ordering::Relaxed))
}

#[cfg(feature = "diagnostics")]
static SNAP_STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

#[cfg(feature = "diagnostics")]
pub(crate) fn snap_stats() -> [u64; 13] {
    std::array::from_fn(|i| SNAP_STATS[i].swap(0, Ordering::Relaxed))
}

#[cfg(feature = "diagnostics")]
struct Timed(std::time::Instant, usize);

#[cfg(feature = "diagnostics")]
impl Drop for Timed {
    fn drop(&mut self) {
        SNAP_STATS[self.1].fetch_add(self.0.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

fn locked<T>(m: &Mutex<T>, slot: usize) -> std::sync::MutexGuard<'_, T> {
    match m.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            #[cfg(feature = "diagnostics")]
            let waiting = std::time::Instant::now();
            let g = m.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "diagnostics")]
            SNAP_STATS[slot].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            #[cfg(not(feature = "diagnostics"))]
            let _ = slot;
            g
        }
    }
}

fn copy_jobs(copies: Vec<(usize, usize, usize)>) -> Vec<Job> {
    let mut jobs: Vec<Job> = Vec::new();
    let mut group: Vec<(usize, usize, usize)> = Vec::new();
    let mut bytes = 0;
    let flush = |group: &mut Vec<(usize, usize, usize)>, jobs: &mut Vec<Job>| {
        let group = std::mem::take(group);
        if !group.is_empty() {
            jobs.push(Box::new(move || {
                for (src, dst, len) in group {
                    unsafe { crate::simdbytes::copy(src as *const u8, dst as *mut u8, len) };
                }
            }));
        }
    };
    for (src, dst, len) in copies {
        let mut at = 0;
        while at < len {
            let n = (WIDE_JOB - bytes).min(len - at);
            group.push((src + at, dst + at, n));
            at += n;
            bytes += n;
            if bytes >= WIDE_JOB {
                flush(&mut group, &mut jobs);
                bytes = 0;
            }
        }
    }
    flush(&mut group, &mut jobs);
    jobs
}

pub(crate) fn find_all(work: &[(Arc<Shadow>, usize, usize)]) -> Vec<Vec<(usize, usize)>> {
    let _zone = leila_tracy::zone!("what shaders wrote: find changed pieces");
    let scans = work
        .iter()
        .map(|(shadow, address, end)| {
            let (from, to) = shadow.inside(*address, end.saturating_sub(*address));
            if shadow.mapped {
                mapped_read(1, to.saturating_sub(from));
            }
            match shadow.before.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                Some(before) => (shadow.data as usize, before.as_ptr() as usize, shadow.start as usize, from, to),
                None => {
                    if from < to {
                        let id = shadow.id;
                        race(4, || format!("copy {id}: compare of {address:#x}..{end:#x} found no snapshot"));
                    }
                    (0, 0, 0, 0, 0)
                }
            }
        })
        .collect();
    find_pieces(scans)
}

fn find_pieces(scans: Vec<(usize, usize, usize, usize, usize)>) -> Vec<Vec<(usize, usize)>> {
    type Found = Vec<(usize, usize, Vec<(usize, usize)>)>;
    type Part = (usize, usize, usize, usize, usize, usize, usize);
    let found: Arc<Mutex<Found>> = Arc::default();
    let mut jobs: Vec<Job> = Vec::new();
    let mut group: Vec<Part> = Vec::new();
    let mut bytes = 0;
    let flush = |group: &mut Vec<Part>, jobs: &mut Vec<Job>| {
        let group = std::mem::take(group);
        if group.is_empty() {
            return;
        }
        let found = found.clone();
        jobs.push(Box::new(move || {
            let mut mine: Found = Vec::with_capacity(group.len());
            for (data, before, start, from, to, which, place) in group {
                let mut pieces = Vec::new();
                let mut at = from;
                while at < to {
                    let n = (PIECE - (start + at) % PIECE).min(to - at);
                    let (now, old) = unsafe {
                        (
                            std::slice::from_raw_parts((data + at) as *const u8, n),
                            std::slice::from_raw_parts((before + at) as *const u8, n),
                        )
                    };
                    if !crate::simdbytes::equal(now, old) {
                        pieces.push((at, n));
                    }
                    at += n;
                }
                mine.push((which, place, pieces));
            }
            found.lock().unwrap_or_else(|e| e.into_inner()).extend(mine);
        }));
    };
    let count = scans.len();
    let work = Work::bytes(count, scans.iter().map(|s| s.4.saturating_sub(s.3)).sum());
    for (which, (data, before, start, from, to)) in scans.into_iter().enumerate() {
        let (mut at, mut place) = (from, 0);
        while at < to {
            let room = (WIDE_JOB - bytes).max(PIECE);
            let mut next = (at + room).min(to);
            if next < to {
                next -= (start + next) % PIECE;
                if next <= at {
                    next = (at + PIECE - (start + at) % PIECE).min(to);
                }
            }
            group.push((data, before, start, at, next, which, place));
            bytes += next - at;
            place += 1;
            at = next;
            if bytes >= WIDE_JOB {
                flush(&mut group, &mut jobs);
                bytes = 0;
            }
        }
    }
    flush(&mut group, &mut jobs);
    wide(work, jobs);
    let mut found = std::mem::take(&mut *found.lock().unwrap_or_else(|e| e.into_inner()));
    found.sort_unstable_by_key(|f| (f.0, f.1));
    let mut out = vec![Vec::new(); count];
    for (which, _, pieces) in found {
        out[which].extend(pieces);
    }
    out
}

static BACK_CLASS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

#[inline(always)]
fn count_back_class(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    BACK_CLASS[i].fetch_add(n, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n);
}

pub(crate) fn back_line(frames: f64) {
    #[cfg(feature = "diagnostics")]
    {
        let s = STORED.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
        if s[0] > 0.0 {
            tracing::debug!(
                "what the card changed, stored into title memory per frame: {:.1} stores of {:.1} runs, {:.1} KB stored \
                 of {:.1} KB from each store's first run to its last",
                s[0],
                s[1],
                s[3] / 1024.0,
                s[2] / 1024.0,
            );
        }
    }
    let c: Vec<f64> = BACK_CLASS.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if c.iter().all(|&v| v == 0.0) {
        return;
    }
    let mb = |v: f64| v / (1 << 20) as f64;
    tracing::debug!(
        "shader writes looked for on the CPU per frame: {:.1} MB compared in {:.0} ranges of windows outside buffers ({:.1} MB \
         snapshotted), {:.1} MB in {:.0} ranges of title buffers' copies ({:.1} MB snapshotted), of them {:.1} MB in copies \
         of 1 MiB or more (the card would look there)",
        mb(c[2]),
        c[5],
        mb(c[0]),
        mb(c[3]),
        c[6],
        mb(c[1]),
        mb(c[4]),
    );
}

fn title_scratch<'a>(title: &'a mut Vec<u8>, n: usize, reuse: bool) -> &'a mut [u8] {
    if reuse {
        if title.len() < n {
            title.resize(n, 0);
        }
    } else {
        title.clear();
        title.resize(n, 0);
    }
    &mut title[..n]
}

fn back_piece(
    host: &mut [u8],
    old: &[u8],
    title: &mut Vec<u8>,
    runs: &mut Vec<(usize, usize)>,
    read: impl FnOnce(usize, &mut [u8]) -> bool,
) -> Option<usize> {
    let first = first_difference(host, old)?;
    let last = last_difference(host, old).unwrap_or(first);
    let n = last + 1 - first;
    let (host, old) = (&mut host[first..=last], &old[first..=last]);
    let title = title_scratch(title, n, crate::perf_flags::opt_shadow_scratch());
    if !read(first, title) {
        return None;
    }
    runs.clear();
    merge_piece(host, old, title, 0, runs);
    unsafe { crate::simdbytes::copy(title.as_ptr(), host.as_mut_ptr(), title.len()) };
    (!runs.is_empty()).then_some(first)
}

static MERGED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

#[inline(always)]
fn count_merged(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    MERGED[i].fetch_add(n, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n);
}

#[inline(always)]
fn count_merge_settle(settle: &AtomicU64) {
    #[cfg(feature = "diagnostics")]
    settle.fetch_add(1, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = settle;
}

pub(crate) fn merged_stats() -> [u64; 3] {
    [0, 1, 2].map(|i| MERGED[i].swap(0, Ordering::Relaxed))
}

fn changed_runs_scalar(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    let n = now.len().min(was.len());
    let mut runs = Vec::new();
    let mut i = 0;
    while i < n {
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        while i < n && now[i] != was[i] {
            i += 1;
        }
        runs.push((first, i - first));
    }
    runs
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn changed_runs_avx2(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    use std::arch::x86_64::{__m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8};

    let n = now.len().min(was.len());
    let now_ptr = now.as_ptr();
    let was_ptr = was.as_ptr();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < n {
        while i + 32 <= n {
            let eq = unsafe {
                let a = _mm256_loadu_si256(now_ptr.add(i) as *const __m256i);
                let b = _mm256_loadu_si256(was_ptr.add(i) as *const __m256i);
                _mm256_movemask_epi8(_mm256_cmpeq_epi8(a, b)) as u32
            };
            if eq == u32::MAX {
                i += 32;
            } else {
                i += (!eq).trailing_zeros() as usize;
                break;
            }
        }
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        while i + 32 <= n {
            let eq = unsafe {
                let a = _mm256_loadu_si256(now_ptr.add(i) as *const __m256i);
                let b = _mm256_loadu_si256(was_ptr.add(i) as *const __m256i);
                _mm256_movemask_epi8(_mm256_cmpeq_epi8(a, b)) as u32
            };
            if eq == 0 {
                i += 32;
            } else {
                i += eq.trailing_zeros() as usize;
                break;
            }
        }
        while i < n && now[i] != was[i] {
            i += 1;
        }
        runs.push((first, i - first));
    }
    runs
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[target_feature(enable = "avx512bw")]
unsafe fn changed_runs_avx512(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    use std::arch::x86_64::{_mm512_cmpeq_epi8_mask, _mm512_loadu_si512};

    let n = now.len().min(was.len());
    let now_ptr = now.as_ptr();
    let was_ptr = was.as_ptr();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < n {
        while i + 64 <= n {
            let eq = unsafe {
                let a = _mm512_loadu_si512(now_ptr.add(i) as *const _);
                let b = _mm512_loadu_si512(was_ptr.add(i) as *const _);
                _mm512_cmpeq_epi8_mask(a, b)
            };
            if eq == u64::MAX {
                i += 64;
            } else {
                i += (!eq).trailing_zeros() as usize;
                break;
            }
        }
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        while i + 64 <= n {
            let eq = unsafe {
                let a = _mm512_loadu_si512(now_ptr.add(i) as *const _);
                let b = _mm512_loadu_si512(was_ptr.add(i) as *const _);
                _mm512_cmpeq_epi8_mask(a, b)
            };
            if eq == 0 {
                i += 64;
            } else {
                i += eq.trailing_zeros() as usize;
                break;
            }
        }
        while i < n && now[i] != was[i] {
            i += 1;
        }
        runs.push((first, i - first));
    }
    runs
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn changed_runs_sse2(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    use std::arch::x86_64::{__m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8};

    let n = now.len().min(was.len());
    let now_ptr = now.as_ptr();
    let was_ptr = was.as_ptr();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < n {
        while i + 16 <= n {
            let eq = unsafe {
                let a = _mm_loadu_si128(now_ptr.add(i) as *const __m128i);
                let b = _mm_loadu_si128(was_ptr.add(i) as *const __m128i);
                _mm_movemask_epi8(_mm_cmpeq_epi8(a, b)) as u16
            };
            if eq == u16::MAX {
                i += 16;
            } else {
                i += (!eq).trailing_zeros() as usize;
                break;
            }
        }
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        while i + 16 <= n {
            let eq = unsafe {
                let a = _mm_loadu_si128(now_ptr.add(i) as *const __m128i);
                let b = _mm_loadu_si128(was_ptr.add(i) as *const __m128i);
                _mm_movemask_epi8(_mm_cmpeq_epi8(a, b)) as u16
            };
            if eq == 0 {
                i += 16;
            } else {
                i += eq.trailing_zeros() as usize;
                break;
            }
        }
        while i < n && now[i] != was[i] {
            i += 1;
        }
        runs.push((first, i - first));
    }
    runs
}

fn changed_runs(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    #[cfg(target_arch = "x86_64")]
    {
        let n = now.len().min(was.len());
        let choice = simd_choice();
        if choice.avx512 && n >= 64 {
            return unsafe { changed_runs_avx512(now, was) };
        }
        if choice.avx2 && n >= 32 {
            return unsafe { changed_runs_avx2(now, was) };
        }
        if n >= 16 && crate::perf_flags::opt_shadow_simd() {
            return unsafe { changed_runs_sse2(now, was) };
        }
    }
    changed_runs_scalar(now, was)
}

pub(crate) static LIVE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

static OWNED_LIVE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn owned_copies() -> [u64; 3] {
    std::array::from_fn(|i| OWNED_LIVE[i].load(Ordering::Relaxed))
}

#[cfg(feature = "diagnostics")]
pub(crate) fn owned_in(from: u64, to: u64) -> Vec<(u64, u64, bool)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut add = |s: &Arc<Shadow>| {
        if s.owned && !s.taken && !s.fed && !s.pieces && s.uploaded.is_none() && seen.insert(Arc::as_ptr(s) as usize) {
            out.push((s.start, s.len, s.window));
        }
    };
    for entry in buffers().range((from, 0)..(to, 0)) {
        if let Some(s) = &entry.1.shadow {
            add(s);
        }
    }
    for s in LOOSE.lock().unwrap_or_else(|e| e.into_inner()).range((from, 0)..(to, 0)) {
        add(s.1);
    }
    out
}

static TAKEN_LIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn taken_copies() -> [u64; 2] {
    std::array::from_fn(|i| TAKEN_LIVE[i].load(Ordering::Relaxed))
}

static UPLOADED_LIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn uploaded_copies() -> [u64; 2] {
    std::array::from_fn(|i| UPLOADED_LIVE[i].load(Ordering::Relaxed))
}

impl Drop for Shadow {
    fn drop(&mut self) {
        if self.pieces {
            return;
        }
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        LIVE[1].fetch_sub(self.len, Ordering::Relaxed);
        if self.direct_bytes != 0 {
            DIRECT_ALIVE.fetch_sub(self.direct_bytes, Ordering::Relaxed);
        }
        let window = self.window;
        if self.mapped {
            MAPPED[0].fetch_sub(self.len, Ordering::Relaxed);
        }
        if self.uploaded.is_some() {
            UPLOADED_LIVE[0].fetch_sub(1, Ordering::Relaxed);
            UPLOADED_LIVE[1].fetch_sub(self.len.next_multiple_of(1 << 16), Ordering::Relaxed);
            if let Some(mirror) = self.bufobj_mirror.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
                release_bufobj_mirror_bytes(mirror.len() as u64);
            }
        } else if self.fed {
        } else if self.owned {
            OWNED_LIVE[0].fetch_sub(1, Ordering::Relaxed);
            OWNED_LIVE[1].fetch_sub(self.len.next_multiple_of(1 << 16), Ordering::Relaxed);
            if window {
                OWNED_LIVE[2].fetch_sub(1, Ordering::Relaxed);
            }
            if self.taken {
                TAKEN_LIVE[0].fetch_sub(1, Ordering::Relaxed);
                TAKEN_LIVE[1].fetch_sub(self.len.next_multiple_of(1 << 16), Ordering::Relaxed);
            }
        } else if self.card.is_none() && !window && !self.mapped && self.len.next_multiple_of(1 << 16) < card_least() {
            #[cfg(feature = "diagnostics")]
            SMALL[0].fetch_sub(1, Ordering::Relaxed);
        }
        if let Some(card) = &mut self.card {
            CARD_BYTES[0].fetch_sub(card.size, Ordering::Relaxed);
            if card.before.get_mut().unwrap_or_else(|e| e.into_inner()).is_some() {
                CARD_BYTES[1].fetch_sub(card_hash_bytes(card.size), Ordering::Relaxed);
            }
        }
    }
}

fn pieces_of(start: usize, from: usize, to: usize) -> std::ops::Range<usize> {
    let first = start / PIECE;
    (start + from) / PIECE - first..(start + to - 1) / PIECE - first + 1
}

fn piece_at(start: usize, len: usize, piece: usize) -> (usize, usize) {
    let first = start / PIECE;
    let lo = ((first + piece) * PIECE).saturating_sub(start);
    let hi = ((first + piece + 1) * PIECE - start).min(len);
    (lo, hi)
}

static LET_GO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

#[cfg(feature = "diagnostics")]
pub(crate) fn windows() -> [u64; 3] {
    let asked: u64 = {
        let loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
        loose
            .values()
            .map(|s| {
                let low = s.asked[0].load(Ordering::Relaxed);
                let high = s.asked[1].load(Ordering::Relaxed);
                high.saturating_sub(low)
            })
            .sum()
    };
    [LET_GO[0].load(Ordering::Relaxed), LET_GO[1].load(Ordering::Relaxed), asked]
}

#[cfg(feature = "diagnostics")]
pub(crate) fn window_use() -> [u64; 7] {
    let mut out = [0u64; 7];
    let loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
    for s in loose.values() {
        let copied = s.copied.lock().unwrap_or_else(|e| e.into_inner());
        let pages = copied.iter().filter(|&&at| at != 0).count() as u64;
        out[0] += (pages * PAGE as u64).min(s.len);
        if crate::host::references(&s.buffer) > 1 {
            out[1] += 1;
            out[2] += s.len;
        }
        if Arc::strong_count(s) > 1 {
            out[3] += 1;
            out[4] += s.len;
        }
        if s.unsized_asks.load(Ordering::Relaxed) > 0 {
            out[5] += 1;
            out[6] += s.len;
        }
    }
    out
}

pub(crate) fn let_go_idle() {
    ask_again();
    const IDLE_FRAMES: u64 = 4;
    let gone: Vec<Arc<Shadow>> = {
        let mut map = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
        if map.is_empty() {
            return;
        }
        let idle_ms = crate::host::ram_idle_ms(crate::host::available_physical_ram());
        let vram_tight = crate::cardmem::figures().is_some_and(|f| f.used + f.reserve() >= f.target());
        let vram_idle_ms = if vram_tight { idle_ms.min(2_000) } else { idle_ms };
        let idle: Vec<(u64, u64)> = map
            .iter()
            .filter(|(_, s)| {
                let limit_ms = if s.mapped || s.card.is_some() { vram_idle_ms } else { idle_ms };
                !s.owned
                    && Arc::strong_count(s) == 1
                    && crate::host::long_ago(s.used.load(Ordering::Relaxed), limit_ms, IDLE_FRAMES)
                    && crate::host::references(&s.buffer) == 1
            })
            .map(|(key, _)| *key)
            .collect();
        idle.into_iter().filter_map(|key| map.remove(&key)).collect()
    };
    if !gone.is_empty() {
        let (went, bytes) = (gone.len(), gone.iter().map(|s| s.len).sum::<u64>());
        crate::host::trail(|| {
            format!("sweep: {went} host copies of windows of title memory let go ({} KiB), held by no list and no slot", bytes >> 10)
        });
    }
    for shadow in gone {
        LET_GO[0].fetch_add(1, Ordering::Relaxed);
        LET_GO[1].fetch_add(shadow.len, Ordering::Relaxed);
        crate::host::retire_release(shadow.len as usize, shadow);
    }
}

pub(crate) fn let_go_dead() -> usize {
    const IDLE_MS: u64 = 500;
    const IDLE_FRAMES: u64 = 4;
    let gone: Vec<Arc<Shadow>> = {
        let mut map = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
        let dead: Vec<(u64, u64)> = map
            .iter()
            .filter(|(_, s)| {
                s.owned()
                    && s.window
                    && !s.taken
                    && !s.pieces
                    && Arc::strong_count(s) == 1
                    && crate::host::long_ago(s.used.load(Ordering::Relaxed), IDLE_MS, IDLE_FRAMES)
                    && !crate::regions::touches_owned(s.start as usize, s.len as usize)
                    && crate::host::references(&s.buffer) == 1
            })
            .map(|(key, _)| *key)
            .collect();
        dead.into_iter().filter_map(|key| map.remove(&key)).collect()
    };
    let went = gone.len();
    for shadow in gone {
        LET_GO[0].fetch_add(1, Ordering::Relaxed);
        LET_GO[1].fetch_add(shadow.len, Ordering::Relaxed);
        crate::host::retire_release(shadow.len as usize, shadow);
    }
    went
}

fn windows_held(windows: impl Iterator<Item = (usize, u64, usize, u32)>) -> [u64; 6] {
    let mut seen = std::collections::HashSet::new();
    let mut out = [0u64; 6];
    for (copy, bytes, holders, references) in windows {
        if !seen.insert(copy) {
            continue;
        }
        out[0] += 1;
        out[1] += bytes;
        if holders > 1 {
            out[2] += 1;
            out[3] += bytes;
        }
        if references > 1 {
            out[4] += 1;
            out[5] += bytes;
        }
    }
    out
}

pub(crate) fn memory_line() {
    const EVERY_MS: u64 = 60_000;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let next = NEXT.load(Ordering::Relaxed);
    if now < next || NEXT.compare_exchange(next, now + EVERY_MS, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let windows = {
        let loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
        windows_held(loose.values().map(|s| {
            (Arc::as_ptr(s) as usize, s.len, Arc::strong_count(s), crate::host::references(&s.buffer))
        }))
    };
    let kept: u64 = POOL.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|v| v.capacity() as u64).sum();
    let numbered = crate::memory::held();
    let (started, finished) = crate::host::submissions();
    let waiting = crate::host::retired_waiting();
    tracing::info!(
        "memory: process {} MB private and resident; host copies of title memory {} alive {} MB; placed textures kept \
         {}; snapshot buffers kept {} MB; submissions started and not finished {}; objects waiting for one to finish {}",
        crate::host::private_resident() >> 20,
        LIVE[0].load(Ordering::Relaxed),
        LIVE[1].load(Ordering::Relaxed) >> 20,
        crate::resource::placed_textures(),
        kept >> 20,
        started.saturating_sub(finished),
        waiting,
    );
    tracing::info!(
        "  windows of title memory outside buffers {} alive {} MB ({} MB mapped in the card's memory), {} of them {} MB \
         held beside their table, {} of them {} MB shown by a view slot, {} let go so far {} MB",
        windows[0],
        windows[1] >> 20,
        MAPPED[0].load(Ordering::Relaxed) >> 20,
        windows[2],
        windows[3] >> 20,
        windows[4],
        windows[5] >> 20,
        LET_GO[0].load(Ordering::Relaxed),
        LET_GO[1].load(Ordering::Relaxed) >> 20,
    );
    tracing::info!(
        "  copies numbered for shaders that read title memory by address {} alive {} MB, {} of them {} MB named by \
         none lately, {} held by nothing else let go so far {} MB",
        numbered[0],
        numbered[1] >> 20,
        numbered[2],
        numbered[3] >> 20,
        numbered[4],
        numbered[5] >> 20,
    );
    let [shapes, shapes_most, entries, room, free, ownerless, cap, entry_bytes] = crate::descriptor::views_counts();
    let cap = if cap == 0 { "no cap".to_owned() } else { format!("at most {cap}, LEILA_OWNERLESS_VIEWS") };
    tracing::info!(
        "  placed views' shapes {shapes} of {shapes_most}; views table {entries} entries ({} MB of room for {room}, {free} free for reuse), {ownerless} of them views without a resource ({cap})",
        (room * entry_bytes) >> 20,
    );
}

#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 6] {
    let (windows, window_bytes) = {
        let loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
        let mut seen = std::collections::HashSet::new();
        let bytes: u64 = loose
            .values()
            .filter(|s| seen.insert(Arc::as_ptr(s) as usize))
            .map(|s| s.len)
            .sum();
        (seen.len() as u64, bytes)
    };
    let (kept, kept_bytes) = {
        let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        (pool.len() as u64, pool.iter().map(|v| v.capacity() as u64).sum::<u64>())
    };
    [
        LIVE[0].load(Ordering::Relaxed),
        LIVE[1].load(Ordering::Relaxed),
        windows,
        window_bytes,
        kept,
        kept_bytes,
    ]
}

unsafe impl Send for Shadow {}
unsafe impl Sync for Shadow {}

fn advance_whole_stamp(whole_at: &AtomicU64, frame: u64) -> bool {
    let stamp = frame.saturating_add(1);
    whole_at.fetch_max(stamp, Ordering::Relaxed) < stamp
}

impl Shadow {
    pub(crate) fn gpu(&self, address: u64) -> u64 {
        self.gpu + self.gpu_offset(address)
    }

    pub(crate) fn gpu_offset(&self, address: u64) -> u64 {
        address - self.start
    }

    pub(crate) fn span(&self) -> (u64, u64) {
        (self.start, self.len)
    }

    pub(crate) fn offset_in(&self, address: u64) -> Option<u64> {
        address.checked_sub(self.start).filter(|&at| at < self.len)
    }

    pub(crate) fn left(&self, address: u64) -> u64 {
        (self.start + self.len).saturating_sub(address)
    }

    pub(crate) fn room(&self, address: u64) -> u64 {
        let width = if self.owned { self.len.next_multiple_of(1 << 16) } else { self.len };
        (self.start + width).saturating_sub(address)
    }

    pub(crate) fn unwatched(&self) -> bool {
        self.watched.load(Ordering::Relaxed) == NOT_WATCHED
    }

    pub(crate) fn whole_due(&self, frame: u64) -> bool {
        advance_whole_stamp(&self.whole_at, frame)
    }

    #[allow(dead_code)]
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn used_again(&self) {
        if self.window {
            crate::host::note_used(&self.used);
        }
    }

    pub(crate) fn used_by(self: &Arc<Self>, list: &HostList, address: u64, len: u64, ask: crate::askwhy::Ask) {
        self.used_again();
        if let Some(object) = &self.uploaded
            && object.lock_open()
            && list.note_open_use(object)
        {
            #[cfg(feature = "diagnostics")]
            crate::bufobj::rings::used(object, address, len, len.min(self.start + self.len - address), ask.who_words());
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = (address, len, ask);
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn window(&self) -> bool {
        self.window
    }

    pub(crate) fn offset(&self, address: u64) -> u64 {
        address - self.start
    }

    pub(crate) fn refresh(self: &Arc<Self>, list: &HostList, address: u64, len: u64, ask: crate::askwhy::Ask) {
        let _zone = leila_tracy::zone_fine!("mirror: refresh asked");
        if self.owned {
            self.owned_use(list, address, len, ask);
            return;
        }
        let len = len.min(self.start + self.len - address);
        list.defer_refresh(self, address as usize, len as usize, ask);
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn refresh_asked(self: &Arc<Self>, list: &HostList, address: u64, len: u64) -> bool {
        if self.owned {
            return list.holds_copy(self);
        }
        let len = len.min(self.start + self.len - address);
        list.refresh_asked(self, address as usize, len as usize)
    }

    pub(crate) fn only_held(&self) -> bool {
        self.owned
    }

    pub(crate) fn owned_use(self: &Arc<Self>, list: &HostList, address: u64, asked: u64, ask: crate::askwhy::Ask) -> bool {
        let len = asked.min(self.start + self.len - address);
        let first = list.hold_copy(self);
        if let Some(object) = &self.uploaded {
            if object.lock_open() && list.note_open_use(object) {
                #[cfg(feature = "diagnostics")]
                crate::bufobj::rings::used(object, address, asked, len, ask.who_words());
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = (address, len, asked, ask);
            return first;
        }
        if self.fed {
            #[cfg(feature = "diagnostics")]
            if crate::heapfeed::check_on() {
                list.fed_read(address, len, ask);
            }
            return first;
        }
        #[cfg(feature = "diagnostics")]
        crate::regions::kept(address as usize, len as usize);
        #[cfg(not(feature = "diagnostics"))]
        let _ = (address, len);
        first
    }

    pub(crate) fn refresh_exact(self: &Arc<Self>, list: &HostList, address: u64, len: u64, ask: crate::askwhy::Ask) {
        let _zone = leila_tracy::zone_fine!("mirror: exact refresh asked");
        if self.owned {
            self.owned_use(list, address, len, ask);
            return;
        }
        let len = len.min(self.start + self.len - address);
        list.defer_exact(self, address as usize, len as usize, ask);
    }

    pub(crate) fn host_shape(&self) -> (u64, windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS) {
        *self.host_shape.get_or_init(|| {
            let d = unsafe { self.buffer.GetDesc() };
            (d.Width, d.Flags)
        })
    }

    fn new(buffer: ID3D12Resource, data: *mut u8, gpu: u64, start: u64, len: u64) -> Shadow {
        let pages = (start + len).div_ceil(PAGE as u64) - start / PAGE as u64;
        LIVE[0].fetch_add(1, Ordering::Relaxed);
        LIVE[1].fetch_add(len, Ordering::Relaxed);
        Shadow {
            buffer,
            host_shape: std::sync::OnceLock::new(),
            data,
            gpu,
            start,
            len,
            copied: Mutex::new(vec![0; pages as usize]),
            watched: AtomicU8::new(0),
            pending: Mutex::default(),
            flights: Mutex::default(),
            before: Mutex::default(),
            used: AtomicU64::new(crate::host::moment()),
            asked: [AtomicU64::new(u64::MAX), AtomicU64::new(0)],
            unsized_asks: AtomicU64::new(0),
            id: {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                NEXT.fetch_add(1, Ordering::Relaxed)
            },
            whole_at: AtomicU64::new(0),
            card: None,
            seen: AtomicU64::new(u64::MAX),
            window: false,
            skip_taken: true,
            mapped: false,
            refused: false,
            owned: false,
            taken: false,
            pieces: false,
            fed: false,
            lines: None,
            uploaded: None,
            unzeroed: false,
            tail_zeroed: AtomicBool::new(false),
            bufobj_mirror: Mutex::new(None),
            bufobj_unsent: std::sync::atomic::AtomicU32::new(0),
            bufobj_watched: Mutex::default(),
            card_writes: AtomicBool::new(false),
            readback: None,
            held: Default::default(),
            slab: None,
            self_weak: std::sync::OnceLock::new(),
            direct_map: 0,
            direct_bytes: 0,
        }
    }

    fn into_arc(self) -> Arc<Shadow> {
        let arc = Arc::new(self);
        let _ = arc.self_weak.set(Arc::downgrade(&arc));
        arc
    }

    pub(crate) fn pieces(buffer: ID3D12Resource, start: u64, len: u64) -> Shadow {
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, std::ptr::null_mut(), gpu, start, 0);
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        shadow.len = len;
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.owned = true;
        shadow.pieces = true;
        shadow
    }

    pub(crate) fn pieces_buffer(&self) -> bool {
        self.pieces
    }

    fn owned_copy(start: u64, len: u64, window: bool) -> Option<Shadow> {
        let size = len.next_multiple_of(1 << 16);
        let taken = !window && crate::regions::in_taken(start as usize, len as usize);
        let readback = taken && crate::copyback::readbacks::of(start as usize, len as usize).is_some();
        let direct = if taken && !readback { direct_mapped_for(size) } else { None };
        let mut slab = None;
        let (buffer, direct_map, direct_bytes) = if let Some((buffer, data, charge)) = direct {
            (buffer, data as usize, charge)
        } else {
            let pooled = if window { None } else { crate::poolheap::buffer(start as usize, size) }.and_then(|(heap, offset)| {
                let buffer = host()?.owned_title_buffer(size, Some((&heap, offset))).filter(|buffer| crate::poolheap::hold(buffer, &heap));
                match &buffer {
                    Some(buffer) => crate::poolheap::note(buffer),
                    None => crate::poolheap::refused(),
                }
                buffer
            });
            let pooled = pooled.or_else(|| {
                let (heap, offset, placed) = crate::ownedslab::place(size)?;
                let buffer = host()?
                    .owned_title_buffer(size, Some((&heap, offset)))
                    .filter(|buffer| crate::poolheap::hold(buffer, &heap))?;
                slab = Some(placed);
                Some(buffer)
            });
            let buffer = match pooled {
                Some(buffer) => buffer,
                None => crate::copyheaps::buffer(size, |heap, offset| host()?.owned_title_buffer(size, Some((heap, offset))))
                    .or_else(|| host()?.owned_title_buffer(size, None))?,
            };
            (buffer, 0, 0)
        };
        crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x}, the GPU's"));
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, std::ptr::null_mut(), gpu, start, len);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.window = window;
        shadow.owned = true;
        shadow.slab = slab;
        shadow.taken = taken;
        shadow.direct_map = direct_map;
        shadow.direct_bytes = direct_bytes;
        OWNED_LIVE[0].fetch_add(1, Ordering::Relaxed);
        OWNED_LIVE[1].fetch_add(size, Ordering::Relaxed);
        if window {
            OWNED_LIVE[2].fetch_add(1, Ordering::Relaxed);
        }
        if shadow.taken {
            TAKEN_LIVE[0].fetch_add(1, Ordering::Relaxed);
            TAKEN_LIVE[1].fetch_add(size, Ordering::Relaxed);
            shadow.readback = crate::copyback::readbacks::of(start as usize, len as usize);
        }
        tracing::trace!(
            start = format_args!("{start:#x}"),
            len,
            window,
            "host copy: of memory the GPU owns, made in the card's memory"
        );
        Some(shadow)
    }

    pub(crate) fn owned(&self) -> bool {
        self.owned && self.uploaded.is_none() && !self.fed
    }

    fn fed_copy(start: u64, len: u64) -> Option<Shadow> {
        let size = len.next_multiple_of(1 << 16);
        let host = host()?;
        let window = crate::heapfeed::window_wanted()
            .then(|| host.uav_buffer_in_window(crate::hostmem::Pool::FedHeap, size, LEAD))
            .flatten();
        let in_window = window.is_some();
        let mapped = window.or_else(|| {
            crate::heapfeed::direct_wanted()
                .then(|| host.uav_buffer_in_mapped_heap(crate::hostmem::Pool::FedHeap, size, LEAD))
                .flatten()
        });
        let mut written = None;
        let (buffer, heap, mapped) = match mapped {
            Some((buffer, heap, data)) => {
                let movable = in_window.then(|| crate::cardhome::movable(host, &heap, LEAD, size)).flatten();
                let buffer = match movable {
                    Some(movable) => {
                        written = Some(buffer);
                        movable
                    }
                    None => buffer,
                };
                (buffer, heap, data as usize)
            }
            None => {
                let (buffer, heap) = host.uav_buffer_in_heap(crate::hostmem::Pool::FedHeap, size, LEAD)?;
                (buffer, heap, 0)
            }
        };
        crate::host::name(&buffer, || format!("the title's graphics heap {start:#x}+{len:#x}, fed in the card's memory"));
        crate::carduploads::open(host);
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, std::ptr::null_mut(), gpu, start, len);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.owned = true;
        shadow.fed = true;
        let movable = written.is_some();
        shadow.lines = Some(Lines { bytes: size, home: Mutex::new(Home { heap, made: Vec::new(), written, movable }), mapped, in_window });
        Some(shadow)
    }

    #[cfg(test)]
    pub(crate) fn test_fed(start: u64, len: u64) -> Option<std::sync::Arc<Shadow>> {
        Self::fed_copy(start, len).map(std::sync::Arc::new)
    }

    pub(crate) fn fed_mapping(&self) -> Option<*mut u8> {
        self.lines.as_ref().map(|l| l.mapped).filter(|&m| m != 0).map(|m| m as *mut u8)
    }

    pub(crate) fn fed_in_window(&self) -> bool {
        self.lines.as_ref().is_some_and(|l| l.in_window)
    }

    pub(crate) fn has_grids(&self) -> bool {
        self.lines.is_some()
    }

    pub(crate) fn on_element(&self, address: u64, element: u64) -> Option<(ID3D12Resource, u64, u64)> {
        let lines = self.lines.as_ref()?;
        let offset = address.checked_sub(self.start)?;
        let from = grid_start(offset, element, LEAD)?;
        let end = LEAD + lines.bytes;
        if from >= end {
            return None;
        }
        let bytes = end - from;
        let at = LEAD + offset - from;
        let mut home = lines.home.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(buffer) = home.made.iter().find(|m| m.0 == from) {
            return Some((buffer.1.clone(), at, bytes));
        }
        let host = host()?;
        let movable = home.movable.then(|| crate::cardhome::movable(host, &home.heap, from, bytes)).flatten();
        let buffer = match movable {
            Some(buffer) => buffer,
            None => host.uav_buffer_from(&home.heap, from, bytes)?,
        };
        crate::host::name(&buffer, || {
            format!("the title's graphics heap fed in the card's memory from {from:#x}, for typed views on an element")
        });
        tracing::debug!(
            "fed graphics heap: a buffer of {} MB placed at {from:#x} of its host heap of {} MB for typed buffer views of \
             {element}-byte elements on its element grid",
            bytes >> 20,
            end >> 20
        );
        home.made.push((from, buffer.clone()));
        Some((buffer, at, bytes))
    }

    pub(crate) fn leaves_with(&self) -> Option<u64> {
        let lines = self.lines.as_ref()?;
        let movable = lines.home.lock().unwrap_or_else(|e| e.into_inner()).movable;
        (movable && crate::cardhome::can()).then_some(LEAD + lines.bytes)
    }

    pub(crate) fn leave_window(&self, host: &crate::host::Host, heap: windows::Win32::Graphics::Direct3D12::ID3D12Heap) -> bool {
        let Some(lines) = &self.lines else { return false };
        let mut home = lines.home.lock().unwrap_or_else(|e| e.into_inner());
        if !home.movable || !crate::cardhome::can() {
            return false;
        }
        let end = LEAD + lines.bytes;
        let mut buffers = vec![(self.buffer.clone(), LEAD, lines.bytes)];
        buffers.extend(home.made.iter().map(|(from, buffer)| (buffer.clone(), *from, end - from)));
        if let Err(e) = crate::cardhome::turn(host, &home.heap, &heap, end, &buffers) {
            tracing::warn!(error = %e, "card window (LEILA_CARD_WINDOW): the graphics heap could not leave it");
            return false;
        }
        home.written = None;
        home.heap = heap;
        true
    }

    pub(crate) fn fed(&self) -> bool {
        self.fed
    }

    pub(crate) fn writes_stay(&self) -> bool {
        self.fed
    }

    pub(crate) fn readback(&self) -> Option<&Arc<crate::copyback::readbacks::Readback>> {
        self.readback.as_ref()
    }

    pub(crate) fn uploaded(&self) -> bool {
        self.uploaded.is_some()
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn object(&self) -> Option<&Arc<crate::bufobj::Object>> {
        self.uploaded.as_ref()
    }

    fn uploaded_copy(object: Arc<crate::bufobj::Object>, zeroed: bool) -> Option<Shadow> {
        let (start, len) = (object.start as u64, object.len as u64);
        let size = len.next_multiple_of(1 << 16);
        let host = host()?;
        let committed = || host.uav_buffer(crate::hostmem::Pool::Copies, size);
        let (buffer, made_zeroed, direct_map, direct_bytes) = if let Some((buffer, data, charge)) = direct_mapped_for(size) {
            (buffer, true, data as usize, charge)
        } else {
            let packed = crate::copyheaps::buffer(size, |heap, offset| host.uav_buffer_from(heap, offset, size));
            let (buffer, made_zeroed) = match packed {
                Some(buffer) => (buffer, true),
                None => uploaded_buffer(&host.device, size, zeroed || host.zeros().is_none(), committed)?,
            };
            (buffer, made_zeroed, 0, 0)
        };
        crate::host::name(&buffer, || format!("buffer object {start:#x}+{len:#x}, uploaded"));
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, std::ptr::null_mut(), gpu, start, len);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.owned = true;
        shadow.uploaded = Some(object);
        shadow.unzeroed = !made_zeroed;
        shadow.direct_map = direct_map;
        shadow.direct_bytes = direct_bytes;
        UPLOADED_LIVE[0].fetch_add(1, Ordering::Relaxed);
        UPLOADED_LIVE[1].fetch_add(size, Ordering::Relaxed);
        Some(shadow)
    }

    pub(crate) fn card_may_write(&self) {
        if !self.card_writes.load(Ordering::Relaxed) {
            self.card_writes.store(true, Ordering::Release);
        }
    }

    fn inside(&self, address: usize, len: usize) -> (usize, usize) {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let from = address.clamp(start, end);
        (from - start, (address + len).clamp(from, end) - start)
    }

    #[track_caller]
    pub(crate) fn gpu_writes(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        let _zone = leila_tracy::zone_fine!("mirror: shader writes declared");
        if self.fed {
            crate::heapfeed::card_writes(address, len);
            list.hold_copy(self);
            return;
        }
        let len = len.min(self.left(address));
        if let Some(object) = &self.uploaded {
            object.leave(crate::bufobj::Leave::ShaderWrites);
            list.hold_copy(self);
            return;
        }
        if self.owned {
            if self.pieces {
                crate::pieces::gpu_written(address, len);
            }
            self.card_may_write();
            list.hold_copy(self);
            if self.readback.is_some() {
                list.note_readback(self, address as usize, len as usize);
            }
            #[cfg(feature = "diagnostics")]
            crate::regions::unbacked(address as usize, len as usize);
            return;
        }
        list.defer_gpu_write(self, address as usize, len as usize);
    }

    pub(crate) fn closing(&self, address: usize, len: usize) {
        if self.owned {
            return;
        }
        let range = (address, address + len);
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        self.flights.lock().unwrap_or_else(|e| e.into_inner()).declare(range, PREPARED.load(Ordering::Relaxed));
        if pending.contains(&range) {
            return;
        }
        pending.push(range);
        pending.closed.insert(range);
    }

    pub(crate) fn writing(&self, address: usize, len: usize) {
        if self.owned {
            return;
        }
        if self.mapped {
            MAPPED[3].fetch_add(1, Ordering::Relaxed);
        }
        let range = (address, address + len);
        let mut pending = locked(&self.pending, 2);
        #[cfg(feature = "diagnostics")]
        {
            SNAP_STATS[0].fetch_add(1, Ordering::Relaxed);
            SNAP_STATS[1].fetch_add(pending.len() as u64, Ordering::Relaxed);
        }
        {
            let mut flights = locked(&self.flights, 3);
            #[cfg(feature = "diagnostics")]
            SNAP_STATS[11].fetch_add(flights.0.len() as u64, Ordering::Relaxed);
            flights.declare(range, PREPARED.load(Ordering::Relaxed));
        }
        if pending.contains(&range) {
            if !pending.closed(&range) || self.card.is_some() {
                return;
            }
            pending.closed.remove(&range);
        }
        if self.card.is_some() {
            pending.push(range);
            return;
        }
        let mut parts = vec![self.inside(address, len)];
        for &(a, e) in pending.iter() {
            if e <= address || a >= address + len || (a, e) == range || pending.closed(&(a, e)) {
                continue;
            }
            let (a, e) = self.inside(a, e - a);
            let mut rest = Vec::with_capacity(parts.len() + 1);
            for (from, to) in parts {
                if e <= from || a >= to {
                    rest.push((from, to));
                    continue;
                }
                if from < a {
                    rest.push((from, a));
                }
                if e < to {
                    rest.push((e, to));
                }
            }
            parts = rest;
        }
        pending.push(range);
        let taken: usize = parts.iter().map(|&(from, to)| to.saturating_sub(from)).sum();
        count_back_class(usize::from(!self.window), taken as u64);
        if self.mapped {
            mapped_read(0, taken);
        }
        let total = self.len as usize;
        let mut before = locked(&self.before, 4);
        #[cfg(feature = "diagnostics")]
        let made = std::time::Instant::now();
        let snapshot = before.get_or_insert_with(|| {
            #[cfg(feature = "diagnostics")]
            SNAP_STATS[6].fetch_add(1, Ordering::Relaxed);
            pooled(total)
        });
        #[cfg(feature = "diagnostics")]
        SNAP_STATS[7].fetch_add(made.elapsed().as_micros() as u64, Ordering::Relaxed);
        let at = snapshot.as_mut_ptr() as usize;
        #[cfg(feature = "diagnostics")]
        SNAP_STATS[10].fetch_add(taken as u64, Ordering::Relaxed);
        let mut snaps = SNAPS.lock().unwrap_or_else(|e| e.into_inner());
        let data = self.data as usize;
        snaps.extend(parts.into_iter().filter(|&(from, to)| from < to).map(|(from, to)| (data + from, at + from, to - from)));
    }

    pub(crate) fn copy_back_with(&self, address: usize, len: usize, found: Vec<(usize, usize)>) -> usize {
        let _zone = leila_tracy::zone!("what shaders wrote: copy back");
        if self.owned {
            return 0;
        }
        let snapshot = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let mut written = 0;
        let (from, to) = self.inside(address, len);
        let start = self.start as usize;
        self.compared(from, to);
        if let Some(before) = &*snapshot
            && from < to
        {
            let before = unsafe { std::slice::from_raw_parts(before.as_ptr().add(from), to - from) };
            let differing = found;
            #[cfg(feature = "diagnostics")]
            let syncing = {
                use crate::copystat::{C, add};
                add(C::BackDiffer, differing.len() as u64);
                std::time::Instant::now()
            };
            self.opening(differing.iter().copied());
            let (mut title, mut runs) = (Vec::new(), Vec::new());
            for (at, n) in differing {
                let host = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), n) };
                let old = &before[at - from..at - from + n];
                let read = |first: usize, title: &mut [u8]| crate::host::read_into((start + at + first) as *const u8, title);
                let Some(first) = back_piece(host, old, &mut title, &mut runs, read) else {
                    continue;
                };
                written += store_runs(start + at + first, &title, &runs, &mut Vec::new());
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::BackSyncUs, syncing.elapsed().as_micros() as u64);
        }
        written
    }

    fn compared(&self, from: usize, to: usize) {
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackCompared, (to - from) as u64);
        let (bytes, ranges) = if self.window { (2, 5) } else { (3, 6) };
        count_back_class(bytes, (to - from) as u64);
        count_back_class(ranges, 1);
        if !self.window && self.len >= 1 << 20 {
            count_back_class(4, (to - from) as u64);
        }
    }

    pub(crate) fn relay_compared(&self, address: usize, len: usize) {
        let (from, to) = self.inside(address, len);
        self.compared(from, to);
    }

    pub(crate) fn relay_merge(&self, at: usize, n: usize, now: &mut Vec<u8>, title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        if self.card.is_some() || self.owned || n == 0 || at + n > self.len as usize {
            return 0;
        }
        let mut snapshot = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let Some(before) = snapshot.as_mut() else {
            let (id, start) = (self.id, self.start as usize);
            race(4, || format!("copy {id}: merge of {:#x}+{n:#x} found no snapshot", start + at));
            return 0;
        };
        if self.mapped {
            mapped_read(3, n);
        }
        now.clear();
        now.reserve(n);
        unsafe {
            crate::simdbytes::copy(self.data.add(at), now.as_mut_ptr(), n);
            now.set_len(n);
        }
        let held = unsafe { std::slice::from_raw_parts_mut(before.as_mut_ptr().add(at), n) };
        let Some(first) = first_difference(now, held) else {
            return 0;
        };
        let last = last_difference(now, held).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (now, held) = (&now[first..=last], &mut held[first..=last]);
        let title = title_scratch(title, n, crate::perf_flags::opt_shadow_scratch());
        if !crate::host::read_into((start + at) as *const u8, title) {
            let id = self.id;
            race(5, || format!("copy {id}: merge of {:#x}+{n:#x} left, title memory not there", start + at));
            return 0;
        }
        let mut runs = Vec::new();
        merge_piece(now, held, title, 0, &mut runs);
        let mut failed = Vec::new();
        let stored = store_runs(start + at, title, &runs, &mut failed);
        take_stored(held, now, 0, &failed);
        stored
    }

    pub(crate) fn copy_back_done(&self, ranges: &[(usize, usize)]) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let free = self.flights.lock().unwrap_or_else(|e| e.into_inner()).done(ranges);
        if !free.is_empty() {
            if free.len() <= 8 {
                pending.retain(|r| !free.contains(r));
            } else {
                let free: crate::host::FastSet<(usize, usize)> = free.into_iter().collect();
                pending.retain(|r| !free.contains(r));
            }
        }
        if !pending.is_empty() || self.card.is_some() {
            return;
        }
        let mut before = self.before.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(bytes) = before.take() {
            drop(before);
            {
                let (lo, hi) = (bytes.as_ptr() as usize, bytes.as_ptr() as usize + bytes.capacity());
                let snaps = SNAPS.lock().unwrap_or_else(|e| e.into_inner());
                let noted = snaps.iter().filter(|&&(_, to, _)| to >= lo && to < hi).count();
                if noted > 0 {
                    let (id, start) = (self.id, self.start);
                    race(2, || format!("copy {id} at {start:#x}: snapshot given back with {noted} parts noted, {} ranges released now", ranges.len()));
                }
            }
            give_back(bytes);
        }
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn holds(&self, range: (usize, usize)) -> bool {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).contains(&range)
    }

    pub(crate) fn writes_pending(&self) -> bool {
        !self.pending.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    pub(crate) fn stale_why(&self, address: usize, len: usize) -> Option<usize> {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return None;
        }
        let busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|&&(a, e)| a < to && e > from)
            .map(|&(a, e)| (a.max(from), e.min(to)))
            .collect();
        if busy.is_empty() {
            return None;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            return Some(0);
        }
        let base = start / PAGE;
        let copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        busy.into_iter().find_map(|(a, e)| match crate::watch::asked_any(a, e, |page, write| {
            page >= base && copied.get(page - base).is_none_or(|&at| at == 0 || write > at)
        }) {
            Some(true) => Some(2),
            Some(false) => None,
            None => Some(1),
        })
    }

    pub(crate) fn merge_under_writes(&self, address: usize, len: usize, runs_left: &mut usize) -> bool {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to || self.owned {
            return false;
        }
        let busy: Vec<(usize, usize)> = {
            let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending
                .iter()
                .filter(|&&(a, e)| a < to && e > from && !pending.closed(&(a, e)))
                .map(|&(a, e)| (a.max(from), e.min(to)))
                .collect()
        };
        if busy.is_empty() {
            return false;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            count_merge_settle(&MERGE_SETTLES[0]);
            return true;
        }
        let base = start / PAGE;
        let reuse_scratch = crate::perf_flags::opt_shadow_scratch();
        let mut title: Vec<u8> = Vec::new();
        for (a, e) in busy {
            let Some((now, written)) = crate::watch::writes(a, e) else {
                count_merge_settle(&MERGE_SETTLES[1]);
                return true;
            };
            let stale: Vec<usize> = {
                let copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
                written
                    .into_iter()
                    .filter(|&(page, write)| page >= base && copied.get(page - base).is_none_or(|&at| at == 0 || write > at))
                    .map(|(page, _)| page)
                    .collect()
            };
            for page in stale {
                let (lo, hi) = ((page * PAGE).max(a), ((page + 1) * PAGE).min(e));
                if lo >= hi {
                    continue;
                }
                let n = hi - lo;
                let title = title_scratch(&mut title, n, reuse_scratch);
                let mut before = self.before.lock().unwrap_or_else(|e| e.into_inner());
                if !crate::host::read_into(lo as *const u8, title) {
                    continue;
                }
                count_merged(0, 1);
                let at = lo - start;
                if self.card.is_some() {
                    let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), n) };
                    let runs = changed_runs(title, held);
                    if runs.len() > *runs_left {
                        count_merge_settle(&MERGE_SETTLES[3]);
                        return true;
                    }
                    *runs_left -= runs.len();
                    for (r, m) in runs {
                        held[r..r + m].copy_from_slice(&title[r..r + m]);
                        self.card_changed(at + r, at + r + m);
                        count_merged(1, 1);
                        count_merged(2, m as u64);
                    }
                } else {
                    let Some(snapshot) = before.as_mut() else {
                        count_merge_settle(&MERGE_SETTLES[2]);
                        return true;
                    };
                    let held = unsafe { std::slice::from_raw_parts_mut(snapshot.as_mut_ptr().add(at), n) };
                    for (r, m) in changed_runs(title, held) {
                        unsafe { std::ptr::copy_nonoverlapping(title.as_ptr().add(r), self.data.add(at + r), m) };
                        held[r..r + m].copy_from_slice(&title[r..r + m]);
                        count_merged(1, 1);
                        count_merged(2, m as u64);
                    }
                }
                drop(before);
                if (page * PAGE).max(start) >= a && ((page + 1) * PAGE).min(end) <= e {
                    let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(at) = copied.get_mut(page - base) {
                        *at = now;
                    }
                }
            }
        }
        false
    }

    pub(crate) fn update(&self, address: usize, len: usize) -> usize {
        let _zone = leila_tracy::zone_fine!("mirror: bring a range up to date");
        if self.owned {
            return 0;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return 0;
        }
        let mut busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .filter(|&(a, e)| a < to && e > from)
            .collect();
        #[cfg(feature = "diagnostics")]
        if !busy.is_empty() && crate::askwhy::on() {
            let left: usize = outside(from, to, busy.clone()).iter().map(|r| r.1 - r.0).sum();
            crate::askwhy::busy(to - from - left);
        }
        #[cfg(feature = "diagnostics")]
        if crate::regions::meets_wc_heap(from, to - from) {
            crate::wcheap::refresh(&self.held, &outside(from, to, busy.clone()));
        }
        if crate::finals::touches(from, to) {
            if let Some(bytes) = self.update_final(&outside(from, to, busy.clone())) {
                return bytes;
            }
        }
        if !busy.is_empty() {
            busy.sort_unstable();
            let mut gaps = Vec::new();
            let mut at = from;
            for (a, e) in busy {
                if a > at {
                    gaps.push((at, a));
                }
                at = at.max(e);
            }
            if at < to {
                gaps.push((at, to));
            }
            #[cfg(feature = "diagnostics")]
            {
                GAPS[0].fetch_add(1, Ordering::Relaxed);
                GAPS[1].fetch_add(gaps.len() as u64, Ordering::Relaxed);
            }
            return gaps.into_iter().map(|(a, e)| self.update_free(a, e)).sum();
        }
        self.update_free(from, to)
    }

    fn update_final(&self, gaps: &[(usize, usize)]) -> Option<usize> {
        let mut any = false;
        let mut bytes = 0;
        let mut pieces: Vec<(usize, usize, (usize, usize))> = Vec::new();
        for &(from, to) in gaps {
            let once = |a: usize, b: usize| {
                #[cfg(feature = "diagnostics")]
                crate::regions::why(a, b, crate::regions::Why::Final);
                self.copy(a, b)
            };
            match crate::finals::refresh(&self.held, from, to, crate::finals::Path::Refresh, once) {
                Some((plain, copied)) => {
                    any = true;
                    bytes += copied;
                    pieces.extend(plain.into_iter().map(|(a, b)| (a, b, (from, to))));
                }
                None => pieces.push((from, to, (from, to))),
            }
        }
        if !any {
            return None;
        }
        #[cfg(feature = "diagnostics")]
        if crate::askwhy::on() {
            let all: usize = gaps.iter().map(|g| g.1 - g.0).sum();
            let plain: usize = pieces.iter().map(|p| p.1 - p.0).sum();
            crate::askwhy::finals(all - plain);
        }
        Some(bytes + self.update_pieces(&pieces))
    }

    fn update_pieces(&self, pieces: &[(usize, usize, (usize, usize))]) -> usize {
        let mut bytes = 0;
        let mut i = 0;
        while i < pieces.len() {
            let span = pieces[i].2;
            let mut k = i + 1;
            while k < pieces.len() && pieces[k].2 == span && pieces[k].0 / PAGE <= (pieces[k - 1].1 - 1) / PAGE + 1 {
                k += 1;
            }
            let group: Vec<(usize, usize)> = pieces[i..k].iter().map(|&(a, b, _)| (a, b)).collect();
            i = k;
            let (first, last) = (group[0].0, group[group.len() - 1].1);
            if self.watched.load(Ordering::Relaxed) != NOT_WATCHED {
                #[cfg(feature = "diagnostics")]
                let asking = std::time::Instant::now();
                if let Some((now, written)) = crate::watch::writes(first, last) {
                    self.watched.store(1, Ordering::Relaxed);
                    #[cfg(feature = "diagnostics")]
                    {
                        crate::watch::observe(first, last);
                        let us = asking.elapsed().as_micros() as u64;
                        crate::regions::asked(first, us);
                        crate::askwhy::asked(first, last, us);
                    }
                    let copied = self.copy_stale_pieces(&group, span, now, &written);
                    #[cfg(feature = "diagnostics")]
                    {
                        use crate::copystat::{C, add};
                        let asked: usize = group.iter().map(|r| r.1 - r.0).sum();
                        add(C::Checked, asked as u64);
                        add(C::Unchanged, asked.saturating_sub(copied) as u64);
                    }
                    bytes += copied;
                    continue;
                }
                self.watched.store(NOT_WATCHED, Ordering::Relaxed);
            }
            bytes += group.iter().map(|&(a, b)| self.update_free(a, b)).sum::<usize>();
        }
        bytes
    }

    fn copy_stale_pieces(&self, pieces: &[(usize, usize)], span: (usize, usize), now: u64, written: &[(usize, u64)]) -> usize {
        let base = self.start as usize / PAGE;
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let first = pieces[0].0 / PAGE;
        let last = (pieces[pieces.len() - 1].1 - 1) / PAGE;
        let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        let mut writes = written.iter().skip_while(|&&(p, _)| p < first).peekable();
        let mut stale: Vec<Option<bool>> = Vec::with_capacity(last + 1 - first);
        for page in first..=last {
            let write = match writes.peek() {
                Some(&&(p, w)) if p == page => {
                    writes.next();
                    w
                }
                _ => 0,
            };
            let at = &mut copied[page - base];
            if *at == 0 || write > *at {
                stale.push(Some(*at == 0));
                if (page * PAGE).max(start) >= span.0 && ((page + 1) * PAGE).min(end) <= span.1 {
                    *at = now;
                }
            } else {
                stale.push(None);
            }
        }
        let mut bytes = 0;
        for &(a, b) in pieces {
            let mut run: Option<usize> = None;
            let (lo, hi) = (a / PAGE, (b - 1) / PAGE);
            for page in lo..=hi + 1 {
                let is_stale = page <= hi && stale[page - first].is_some();
                #[cfg(feature = "diagnostics")]
                if let Some(Some(never)) = (page <= hi).then(|| stale[page - first]) {
                    let (x, y) = ((page * PAGE).max(a), ((page + 1) * PAGE).min(b));
                    crate::regions::why(x, y, if never { crate::regions::Why::First } else { crate::regions::Why::Written });
                    crate::askwhy::said(y - x);
                }
                if is_stale {
                    run.get_or_insert(page);
                } else if let Some(r) = run.take() {
                    bytes += self.copy((r * PAGE).max(a), (page * PAGE).min(b));
                }
            }
        }
        bytes
    }

    fn update_free(&self, from: usize, to: usize) -> usize {
        if self.watched.load(Ordering::Relaxed) != NOT_WATCHED {
            #[cfg(feature = "diagnostics")]
            let asking = std::time::Instant::now();
            if let Some((now, written)) = crate::watch::writes(from, to) {
                self.watched.store(1, Ordering::Relaxed);
                #[cfg(feature = "diagnostics")]
                {
                    crate::watch::observe(from, to);
                    let us = asking.elapsed().as_micros() as u64;
                    crate::regions::asked(from, us);
                    crate::askwhy::asked(from, to, us);
                }
                let copied = self.copy_stale(from, to, now, &written);
                #[cfg(feature = "diagnostics")]
                {
                    use crate::copystat::{C, add};
                    add(C::Checked, (to - from) as u64);
                    add(C::Unchanged, (to - from).saturating_sub(copied) as u64);
                }
                return copied;
            }
            self.watched.store(NOT_WATCHED, Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::WholeBytes, (to - from) as u64);
        #[cfg(feature = "diagnostics")]
        crate::askwhy::whole(to - from);
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::regions::why(from, to, crate::regions::Why::Unwatched);
        self.copy(from, to);
        #[cfg(feature = "diagnostics")]
        crate::copystat::whole(from, to - from, started.elapsed().as_micros() as u64);
        to - from
    }

    fn copy_stale(&self, from: usize, to: usize, now: u64, written: &[(usize, u64)]) -> usize {
        let base = self.start as usize / PAGE;
        let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        let mut writes = written.iter().peekable();
        let (mut bytes, mut run) = (0, None);
        let last = (to - 1) / PAGE;
        for page in from / PAGE..=last {
            let write = match writes.peek() {
                Some(&&(p, w)) if p == page => {
                    writes.next();
                    w
                }
                _ => 0,
            };
            let at = &mut copied[page - base];
            if *at == 0 || write > *at {
                #[cfg(feature = "diagnostics")]
                {
                    let (x, y) = ((page * PAGE).max(from), ((page + 1) * PAGE).min(to));
                    crate::regions::why(x, y, if *at == 0 { crate::regions::Why::First } else { crate::regions::Why::Written });
                    crate::askwhy::said(y - x);
                }
                let (start, end) = (self.start as usize, (self.start + self.len) as usize);
                if (page * PAGE).max(start) >= from && ((page + 1) * PAGE).min(end) <= to {
                    *at = now;
                }
                run.get_or_insert(page);
            } else if let Some(first) = run.take() {
                bytes += self.copy((first * PAGE).max(from), (page * PAGE).min(to));
            }
        }
        if let Some(first) = run {
            bytes += self.copy((first * PAGE).max(from), ((last + 1) * PAGE).min(to));
        }
        bytes
    }

    fn copy(&self, from: usize, to: usize) -> usize {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (from.max(start), to.min(end));
        if from >= to {
            return 0;
        }
        if self.window && !self.owned && self.skip_taken {
            if let Some(ownership) = crate::regions::guard_not_taken(from, to - from) {
                let copied = self.copy_range_unowned(from, to);
                drop(ownership);
                self.card_changed(from - start, to - start);
                return copied;
            }
            let taken = crate::regions::taken_in(from, to);
            if let Some(parts) = copy_parts(from, to, self.window, self.owned, self.skip_taken, || taken) {
                return copy_guarded_parts(
                    parts,
                    crate::regions::guard_not_taken,
                    |lo, hi| self.copy_range_unowned(lo, hi),
                    |lo, hi| self.card_changed(lo - start, hi - start),
                );
            }
            if let Some(ownership) = crate::regions::guard_not_taken(from, to - from) {
                let copied = self.copy_range_unowned(from, to);
                drop(ownership);
                self.card_changed(from - start, to - start);
                return copied;
            }
            return 0;
        }
        self.copy_range(from, to)
    }

    #[inline]
    fn copy_range(&self, from: usize, to: usize) -> usize {
        let start = self.start as usize;
        #[cfg(feature = "diagnostics")]
        if from < to {
            crate::regions::read(from, to);
        }
        let at = unsafe { self.data.add(from - start) };
        crate::host::copy_mapped(at, from as *const u8, to - from, false);
        self.card_changed(from - start, to - start);
        to - from
    }

    #[inline]
    fn copy_range_unowned(&self, from: usize, to: usize) -> usize {
        let start = self.start as usize;
        #[cfg(feature = "diagnostics")]
        crate::regions::read(from, to);
        let at = unsafe { self.data.add(from - start) };
        crate::host::copy_mapped_unowned(at, from as *const u8, to - from);
        self.card_changed(from - start, to - start);
        to - from
    }

    pub(crate) fn take_exact(&self, ranges: &[(usize, usize)]) -> (usize, usize, usize) {
        if self.owned {
            return (0, 0, 0);
        }
        let ranges = self.cut(ranges);
        let (Some(&(from, _)), Some(&(_, to))) = (ranges.first(), ranges.last()) else {
            return (0, 0, 0);
        };
        let busy = self.busy(from, to);
        let count = ranges.len();
        let (free, skipped) = if busy.is_empty() {
            (ranges, 0)
        } else {
            let free = outside_many(&ranges, busy);
            let asked: usize = ranges.iter().map(|r| r.1 - r.0).sum();
            let free_bytes: usize = free.iter().map(|r| r.1 - r.0).sum();
            (free, asked - free_bytes)
        };
        let mut copied = 0;
        for (lo, hi) in free {
            let once = |a: usize, b: usize| {
                crate::regions::why(a, b, crate::regions::Why::Final);
                self.copy(a, b)
            };
            let final_parts = crate::finals::refresh(&self.held, lo, hi, crate::finals::Path::BySize, once);
            let whole = [(lo, hi)];
            let plain = match &final_parts {
                Some((plain, bytes)) => {
                    copied += *bytes;
                    plain.as_slice()
                }
                None => &whole[..],
            };
            for &(a, b) in plain {
                crate::regions::why(a, b, crate::regions::Why::BySize);
                copied += self.copy(a, b);
            }
        }
        (count, copied, skipped)
    }

    fn cut(&self, ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        joined(ranges.iter().map(|&(a, b)| (a.max(start), b.min(end))).filter(|r| r.0 < r.1).collect())
    }

    fn busy(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|&&(a, e)| a < to && e > from)
            .map(|&(a, e)| (a.max(from), e.min(to)))
            .collect()
    }

    pub(crate) fn carded(&self) -> bool {
        self.card.is_some()
    }

    fn card_changed(&self, from: usize, to: usize) {
        let Some(card) = &self.card else {
            return;
        };
        if from >= to {
            return;
        }
        let mut dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
        match dirty.last_mut() {
            Some(last) if from <= last.1 && to >= last.0 => *last = (last.0.min(from), last.1.max(to)),
            _ => dirty.push((from, to)),
        }
        if touched_only() && !card.touched.swap(true, Ordering::AcqRel) {
            if let Some(weak) = self.self_weak.get() {
                TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).push(weak.clone());
            }
        }
    }

    pub(crate) fn card_sides(&self) -> Option<(&ID3D12Resource, Option<ID3D12Resource>, u64)> {
        let card = self.card.as_ref()?;
        let before = card.before.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Some((&card.staging, before, card.size))
    }

    pub(crate) fn card_make_before(&self, make: impl FnOnce(u64) -> Option<ID3D12Resource>) -> bool {
        let Some(card) = &self.card else {
            return false;
        };
        let mut before = card.before.lock().unwrap_or_else(|e| e.into_inner());
        if before.is_some() {
            return false;
        }
        *before = make(card.size);
        if before.is_some() {
            CARD_BYTES[1].fetch_add(card_hash_bytes(card.size), Ordering::Relaxed);
        }
        before.is_some()
    }

    pub(crate) fn card_span(&self, address: usize, end: usize) -> Option<CardSpan> {
        let (from, to) = self.inside(address, end.saturating_sub(address));
        (from < to).then(|| card_span_of(self.start as usize, from, to))
    }

    pub(crate) fn card_run(&self, from: usize, to: usize) -> CardSpan {
        let to = to.min(self.len as usize);
        card_span_of(self.start as usize, from.min(to.saturating_sub(1)), to)
    }

    pub(crate) fn card_piece(&self, span: &CardSpan, i: u32) -> (usize, usize) {
        card_piece_of(self.start as usize, self.len as usize, span, i)
    }

    pub(crate) fn opening(&self, pieces: impl Iterator<Item = (usize, usize)>) {
        let start = self.start as usize;
        crate::watch::opening(pieces.map(|(at, n)| (start + at, n)));
    }

    pub(crate) fn card_merge(&self, at: usize, gpu: &[u8], title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        if self.card.is_none() || at + gpu.len() > self.len as usize {
            return 0;
        }
        let old = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), gpu.len()) };
        let Some(first) = first_difference(gpu, old) else {
            return 0;
        };
        let last = last_difference(gpu, old).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (gpu, old) = (&gpu[first..=last], &mut old[first..=last]);
        let title = title_scratch(title, n, crate::perf_flags::opt_shadow_scratch());
        let mut written = 0;
        if crate::host::read_into((start + at) as *const u8, title) {
            let mut runs = Vec::new();
            merge_piece(gpu, old, title, 0, &mut runs);
            old.copy_from_slice(title);
            written = store_runs(start + at, title, &runs, &mut Vec::new());
        } else {
            old.copy_from_slice(gpu);
        }
        self.card_changed(at, at + n);
        written
    }

    pub(crate) fn card_merge_relay(&self, at: usize, gpu: &[u8], fetched_after: u64, title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        let Some(card) = &self.card else {
            return 0;
        };
        if at + gpu.len() > self.len as usize {
            return 0;
        }
        let _side = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), gpu.len()) };
        let Some(first) = first_difference(gpu, held) else {
            return 0;
        };
        let last = last_difference(gpu, held).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (gpu, held) = (&gpu[first..=last], &mut held[first..=last]);
        let skip: Vec<(usize, usize)> = {
            let dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
            let sent = card.sent.lock().unwrap_or_else(|e| e.into_inner());
            dirty
                .iter()
                .copied()
                .chain(sent.iter().filter(|s| s.2 > fetched_after).map(|s| (s.0, s.1)))
                .filter(|&(a, b)| a < at + n && b > at)
                .collect()
        };
        let title = title_scratch(title, n, crate::perf_flags::opt_shadow_scratch());
        let mapped = crate::host::read_into((start + at) as *const u8, title);
        if !mapped {
            title.fill(0);
        }
        let mut runs = Vec::new();
        let parts = outside(at, at + n, skip);
        for &(a, b) in &parts {
            let (a, b) = (a - at, b - at);
            merge_piece(&gpu[a..b], &held[a..b], &mut title[a..b], a, &mut runs);
        }
        if !mapped {
            for &(a, b) in &parts {
                held[a - at..b - at].copy_from_slice(&gpu[a - at..b - at]);
            }
            if !runs.is_empty() {
                let id = self.id;
                race(5, || format!("copy {id} (card): merge of {:#x}+{n:#x} into its CPU side only, title memory not there", start + at));
            }
            return 0;
        }
        let mut failed = Vec::new();
        let stored = store_runs(start + at, title, &runs, &mut failed);
        for &(a, b) in &parts {
            let (a, b) = (a - at, b - at);
            take_stored(&mut held[a..b], &gpu[a..b], a, &failed);
        }
        stored
    }
}

#[cfg(feature = "diagnostics")]
impl Shadow {
    pub(crate) fn placement(&self) -> &'static str {
        if self.pieces {
            "pieces"
        } else if self.uploaded.is_some() {
            "uploaded"
        } else if self.fed {
            "fed"
        } else if self.owned {
            "owned"
        } else if self.card.is_some() {
            "card"
        } else if self.mapped {
            "mapped"
        } else if self.window {
            "pcw"
        } else {
            "pcb"
        }
    }
}

struct Entry<S = Arc<Shadow>> {
    end: u64,
    shadow: Option<S>,
    taken: bool,
    upload: bool,
    object: Option<Arc<crate::bufobj::Object>>,
}

static BUFFERS: RwLock<BTreeMap<(u64, usize), Entry>> = RwLock::new(BTreeMap::new());

type Buffers = BTreeMap<(u64, usize), Entry>;

fn buffers() -> std::sync::RwLockReadGuard<'static, Buffers> {
    BUFFERS.read().unwrap_or_else(|e| e.into_inner())
}

fn buffers_mut() -> std::sync::RwLockWriteGuard<'static, Buffers> {
    let map = BUFFERS.write().unwrap_or_else(|e| e.into_inner());
    OPENED.fetch_add(1, Ordering::Release);
    map
}

static OPENED: AtomicU64 = AtomicU64::new(0);

struct Kept {
    opened: u64,
    from: u64,
    until: u64,
    end: u64,
    copy: std::rc::Rc<Arc<Shadow>>,
}

pub(crate) enum Found {
    Kept(std::rc::Rc<Arc<Shadow>>),
    Shared(Arc<Shadow>),
}

impl std::ops::Deref for Found {
    type Target = Arc<Shadow>;

    fn deref(&self) -> &Arc<Shadow> {
        match self {
            Found::Kept(copy) => copy,
            Found::Shared(copy) => copy,
        }
    }
}

impl Found {
    pub(crate) fn shared(self) -> Arc<Shadow> {
        match self {
            Found::Kept(copy) => Arc::clone(&copy),
            Found::Shared(copy) => copy,
        }
    }
}

const KEPT: usize = 4;

thread_local! {
    static KEPT_ANSWERS: std::cell::RefCell<(Vec<Kept>, usize)> = const { std::cell::RefCell::new((Vec::new(), 0)) };
}

#[cfg(feature = "diagnostics")]
static KEPT_ASKS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

#[cfg(feature = "diagnostics")]
static OPENED_SEEN: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
pub(crate) fn kept_report(frames: f64) {
    let n = |k: usize| KEPT_ASKS[k].swap(0, Ordering::Relaxed) as f64 / frames;
    let opened = OPENED.load(Ordering::Relaxed);
    tracing::debug!(
        "the fed heap's copy found by address per frame: {:.0} by an answer the thread kept, {:.0} by the table \
         of title buffers; the table opened for a change {:.1} times a frame; copies made and let go, another \
         thread's stored first or the buffer changed, {:.2} a frame",
        n(0),
        n(1),
        opened.abs_diff(OPENED_SEEN.swap(opened, Ordering::Relaxed)) as f64 / frames,
        LOST.swap(0, Ordering::Relaxed) as f64 / frames
    );
}

fn kept<R>(address: u64, end: u64, f: impl FnOnce(&std::rc::Rc<Arc<Shadow>>) -> R) -> Option<R> {
    let opened = OPENED.load(Ordering::Acquire);
    KEPT_ANSWERS.with_borrow(|(kept, _)| {
        kept.iter()
            .find(|k| k.opened == opened && k.from <= address && address < k.until && end <= k.end)
            .map(|k| f(&k.copy))
    })
}

fn keep(answer: Kept) {
    KEPT_ANSWERS.with_borrow_mut(|(kept, next)| {
        kept.retain(|k| k.opened == answer.opened);
        if kept.len() < KEPT {
            kept.push(answer);
        } else {
            *next %= KEPT;
            kept[*next] = answer;
            *next = (*next + 1) % KEPT;
        }
    });
}

pub(crate) enum Registered {
    Mirrored,
    Taken(bool),
    Uploaded(Arc<crate::bufobj::Object>),
}

pub(crate) fn register(resource: usize, start: u64, len: u64) {
    let class = crate::wcheap::registering(start as usize, len as usize);
    insert(resource, start, len, class);
}

pub(crate) fn register_object(object: Arc<crate::bufobj::Object>) {
    let (start, len) = (object.start as u64, object.len as u64);
    insert(0, start, len, Registered::Uploaded(object));
}

pub(crate) fn meets_registered(start: usize, len: usize) -> bool {
    let (start, end) = (start as u64, (start + len.max(1)) as u64);
    buffers().range(..(end, 0)).rev().take(256).any(|(_, e)| e.end > start)
}

fn insert(resource: usize, start: u64, len: u64, class: Registered) {
    let end = start + len;
    let take = match class {
        Registered::Taken(data) => Some(data),
        _ => None,
    };
    let uploaded = matches!(class, Registered::Uploaded(_));
    let mut stale: Vec<Arc<Shadow>> = Vec::new();
    let mut told = end;
    {
        let mut map = buffers_mut();
        if !uploaded
            && crate::bufobj::any()
            && map
                .range(..(end, 0))
                .rev()
                .take(256)
                .any(|(_, e)| e.end > start && e.object.as_ref().is_some_and(|o| o.in_class()))
        {
            crate::bufobj::registered_over(start as usize, len as usize);
        }
        if take.is_some() || uploaded {
            let over: Vec<(u64, usize)> = map
                .range(..(end, 0))
                .rev()
                .take(256)
                .filter(|(k, e)| e.end > start && (k.1 != resource || uploaded))
                .map(|(k, _)| *k)
                .collect();
            for key in over {
                let gone = map.remove(&key);
                if let Some(entry) = &gone {
                    crate::descriptor::stage::changed(key.0, entry.end);
                }
                let gone = gone.and_then(|e| e.shadow);
                if take.is_some() {
                    crate::wcheap::stale_entry(gone.is_some());
                }
                stale.extend(gone);
            }
        }
        let (taken, upload, object) = match class {
            Registered::Mirrored => (false, false, None),
            Registered::Taken(data) => (true, data, None),
            Registered::Uploaded(object) => (false, false, Some(object)),
        };
        insert_entry(
            &mut map,
            (start, resource),
            Entry { end, shadow: None, taken, upload, object },
            &mut told,
            &mut stale,
        );
        crate::descriptor::stage::changed(start, told);
    }
    for shadow in stale {
        crate::host::retire(shadow);
    }
    if take.is_some() {
        let windows = {
            let loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
            loose.range((start.saturating_sub(WINDOW), 0)..(end, 0)).filter(|(k, _)| k.0 + k.1 > start).count()
        };
        for _ in 0..windows {
            crate::regions::refused(crate::regions::Refused::WindowBefore, start as usize, len as usize);
        }
    }
}

pub(crate) fn let_go_object(object: &Arc<crate::bufobj::Object>) {
    lock_opens(object);
    let start = object.start as u64;
    let gone: Vec<Arc<Shadow>> = {
        let mut map = buffers_mut();
        let keys: Vec<(u64, usize)> = map
            .range((start, 0)..=(start, usize::MAX))
            .filter(|(_, e)| e.object.as_ref().is_some_and(|o| Arc::ptr_eq(o, object)))
            .map(|(k, _)| *k)
            .collect();
        keys.into_iter()
            .filter_map(|k| map.remove(&k))
            .filter_map(|e| {
                crate::descriptor::stage::changed(start, e.end);
                e.shadow
            })
            .collect()
    };
    for shadow in gone {
        crate::host::retire(shadow);
    }
}

fn copy_of(object: &Arc<crate::bufobj::Object>) -> Option<Arc<Shadow>> {
    let start = object.start as u64;
    let map = buffers();
    map.range((start, 0)..=(start, usize::MAX))
        .find(|(_, e)| e.object.as_ref().is_some_and(|o| Arc::ptr_eq(o, object)))
        .and_then(|(_, e)| e.shadow.clone())
        .filter(|s| s.uploaded.is_some())
}

#[inline]
pub(crate) fn compares_wait() -> bool {
    #[cfg(not(feature = "diagnostics"))]
    return later::wait();
    #[cfg(feature = "diagnostics")]
    false
}

pub(crate) fn lock_opens(object: &Arc<crate::bufobj::Object>) {
    #[cfg(not(feature = "diagnostics"))]
    later::settle(object);
    #[cfg(feature = "diagnostics")]
    let _ = object;
}

pub(crate) fn object_written_queued(object: &Arc<crate::bufobj::Object>) -> (crate::bufobj::Closed, u64) {
    match copy_of(object) {
        Some(shadow) => (crate::bufobj::Closed::Sent, owned_upload(&shadow, Upload::Written)),
        None => (crate::bufobj::Closed::BeforeUse, 0),
    }
}

pub(crate) fn object_written(object: &Arc<crate::bufobj::Object>) -> crate::bufobj::Closed {
    #[cfg(not(feature = "diagnostics"))]
    if later::wanted()
        && bufobj_lean()
        && object.in_class()
        && let Some(shadow) = copy_of(object)
        && (BUFOBJ_DIFF_MIN..=BUFOBJ_DIFF_MAX).contains(&shadow.len)
        && later::leave(&shadow)
    {
        return crate::bufobj::Closed::Sent;
    }
    object_written_queued(object).0
}

pub(crate) fn taken_written(start: u64) -> Option<bool> {
    let made = buffers()
        .range((start, 0)..=(start, usize::MAX))
        .map(|(_, e)| e)
        .find(|e| e.taken)
        .and_then(|e| e.shadow.clone().filter(|s| s.taken));
    if let Some(shadow) = made {
        owned_upload(&shadow, Upload::Written);
        return Some(true);
    }
    let shadow = {
        let mut map = buffers_mut();
        let entry = map.range_mut((start, 0)..=(start, usize::MAX)).map(|(_, e)| e).find(|e| e.taken)?;
        match &entry.shadow {
            Some(shadow) if shadow.taken => shadow.clone(),
            _ => {
                entry.upload = true;
                return Some(false);
            }
        }
    };
    owned_upload(&shadow, Upload::Written);
    Some(true)
}

pub(crate) fn readback_written(start: u64) -> bool {
    let shadow = {
        let mut map = buffers_mut();
        let Some(entry) = map.range_mut((start, 0)..=(start, usize::MAX)).map(|(_, e)| e).find(|e| e.taken) else {
            return false;
        };
        match &entry.shadow {
            Some(shadow) if shadow.readback.is_some() => shadow.clone(),
            _ => {
                entry.upload = true;
                return false;
            }
        }
    };
    owned_upload(&shadow, Upload::Readback);
    true
}

pub(crate) fn let_go_taken(start: u64) -> bool {
    let gone: Vec<Option<Arc<Shadow>>> = {
        let mut map = buffers_mut();
        let keys: Vec<(u64, usize)> =
            map.range((start, 0)..=(start, usize::MAX)).filter(|(_, e)| e.taken).map(|(k, _)| *k).collect();
        keys.into_iter()
            .filter_map(|k| map.remove(&k))
            .map(|e| {
                crate::descriptor::stage::changed(start, e.end);
                e.shadow
            })
            .collect()
    };
    let any = !gone.is_empty();
    for shadow in gone.into_iter().flatten() {
        crate::host::retire(shadow);
    }
    any
}

#[derive(Clone, Copy)]
pub(crate) enum Upload {
    First,
    Written,
    Readback,
}

pub(crate) enum OwnedSpans {
    Single { at: u64, offset: u64, len: u64 },
    Parts(Vec<(u64, u64, u64)>),
}

impl OwnedSpans {
    pub(crate) fn copy_count(&self) -> usize {
        match self {
            OwnedSpans::Single { .. } => 1,
            OwnedSpans::Parts(parts) => parts.len(),
        }
    }

    pub(crate) fn for_each(&self, mut f: impl FnMut(u64, u64, u64)) {
        match self {
            OwnedSpans::Single { at, offset, len } => f(*at, *offset, *len),
            OwnedSpans::Parts(parts) => {
                for &(at, offset, len) in parts {
                    f(at, offset, len);
                }
            }
        }
    }
}

pub(crate) struct OwnedSend {
    pub(crate) copy: Arc<Shadow>,
    pub(crate) upload: ID3D12Resource,
    pub(crate) spans: OwnedSpans,
    pub(crate) tail: u64,
    arena: Option<usize>,
    own_bytes: u64,
    pub(crate) lease: Option<crate::carduploads::Lease>,
}

impl OwnedSend {
    pub(crate) fn own_buffer(&self) -> bool {
        self.arena.is_none()
    }

    pub(crate) fn own_buffer_bytes(&self) -> u64 {
        self.own_bytes
    }

    pub(crate) fn copy_len(&self) -> u64 {
        self.copy.len
    }
}

const BUFOBJ_DIFF_MIN: u64 = 256;
const BUFOBJ_DIFF_MAX: u64 = 8 << 20;
const BUFOBJ_MIRROR_BUDGET: u64 = 64 << 20;
const BUFOBJ_SCRATCH_KEEP: usize = 1 << 20;
const BUFOBJ_DIFF_BLOCK: usize = 256;
const BUFOBJ_MAX_SPANS: usize = 32;

struct DiffScratch {
    cur: Vec<u8>,
    spans: Vec<(usize, usize)>,
}

impl DiffScratch {
    const fn new() -> Self {
        Self { cur: Vec::new(), spans: Vec::new() }
    }

    fn trim(&mut self) {
        self.cur.clear();
        if self.cur.capacity() > BUFOBJ_SCRATCH_KEEP {
            self.cur.shrink_to_fit();
        }
        self.spans.clear();
        if self.spans.capacity() > BUFOBJ_MAX_SPANS * 2 {
            self.spans.shrink_to_fit();
        }
    }
}

struct ScratchGuard<'a>(&'a mut DiffScratch);

impl Drop for ScratchGuard<'_> {
    fn drop(&mut self) {
        self.0.trim();
    }
}

static BUFOBJ_MIRROR_BYTES: AtomicU64 = AtomicU64::new(0);

fn try_reserve_mirror_in(counter: &AtomicU64, budget: u64, bytes: u64) -> bool {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
            let next = cur.checked_add(bytes)?;
            (next <= budget).then_some(next)
        })
        .is_ok()
}

fn try_reserve_bufobj_mirror_bytes(bytes: u64) -> bool {
    try_reserve_mirror_in(&BUFOBJ_MIRROR_BYTES, BUFOBJ_MIRROR_BUDGET, bytes)
}

fn release_bufobj_mirror_bytes(bytes: u64) {
    BUFOBJ_MIRROR_BYTES.fetch_sub(bytes, Ordering::Relaxed);
}

fn clear_bufobj_mirror(shadow: &Shadow) {
    if let Some(old) = shadow.bufobj_mirror.lock().unwrap_or_else(|e| e.into_inner()).take() {
        release_bufobj_mirror_bytes(old.len() as u64);
    }
}

fn bufobj_dirty_spans(prev: &[u8], cur: &[u8], out: &mut Vec<(usize, usize)>) {
    debug_assert_eq!(prev.len(), cur.len());
    out.clear();
    if prev == cur {
        return;
    }
    if crate::perf_flags::opt_bufobj_scan() {
        bufobj_dirty_spans_scan(prev, cur, out);
    } else {
        bufobj_dirty_spans_blocks(prev, cur, out);
    }
    let len = cur.len();
    if out.len() > 1 {
        let dirty_bytes: usize = out.iter().map(|&(a, b)| b - a).sum();
        if out.len() > BUFOBJ_MAX_SPANS || dirty_bytes.saturating_mul(4) >= len.saturating_mul(3) {
            let first = out[0].0;
            let last = out[out.len() - 1].1;
            out.clear();
            out.push((first, last));
        }
    }
}

fn bufobj_dirty_spans_blocks(prev: &[u8], cur: &[u8], out: &mut Vec<(usize, usize)>) {
    let len = cur.len();
    let mut pos = 0usize;
    while pos < len {
        let end = (pos + BUFOBJ_DIFF_BLOCK).min(len);
        if prev[pos..end] != cur[pos..end] {
            if let Some(last) = out.last_mut()
                && pos <= last.1 + BUFOBJ_DIFF_BLOCK
            {
                last.1 = end;
            } else {
                out.push((pos, end));
            }
        }
        pos = end;
    }
}

fn bufobj_dirty_spans_scan(prev: &[u8], cur: &[u8], out: &mut Vec<(usize, usize)>) {
    let len = cur.len();
    let mut pos = 0usize;
    while pos < len {
        let Some(off) = first_difference(&prev[pos..], &cur[pos..]) else {
            break;
        };
        let diff = pos + off;
        let start = diff - diff % BUFOBJ_DIFF_BLOCK;
        let end = (start + BUFOBJ_DIFF_BLOCK).min(len);
        if let Some(last) = out.last_mut()
            && start <= last.1 + BUFOBJ_DIFF_BLOCK
        {
            last.1 = end;
        } else {
            out.push((start, end));
        }
        pos = end;
    }
}

struct Sends {
    sends: Vec<OwnedSend>,
    staging: crate::staging::Staging,
    diff_scratch: DiffScratch,
}

static OWNED_SENDS: Mutex<Sends> = Mutex::new(Sends {
    sends: Vec::new(),
    staging: crate::staging::Staging::new("upload memory of buffer objects and taken buffers", crate::bufobj::upload_memory),
    diff_scratch: DiffScratch::new(),
});

pub(crate) fn trim_uploads(finished: u64, now: u64) {
    let released = match OWNED_SENDS.try_lock() {
        Ok(mut sends) => sends.staging.trim(finished, now),
        Err(_) => return,
    };
    if !released.is_empty() {
        tracing::debug!(arenas = released.len(), "buffer objects: released idle upload arenas");
    }
}

static OWNED_WAITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) static OWNED_UPLOADS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn first_sends(
    len: u64,
    direct: bool,
    made: &mut Option<crate::staging::Made>,
) -> Result<(std::sync::MutexGuard<'static, Sends>, Option<crate::staging::Piece>), crate::staging::Want> {
    let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
    if direct {
        OWNED_WAITING.store(true, Ordering::Release);
        return Ok((sends, None));
    }
    let piece = sends.staging.cut_from(len, made)?;
    OWNED_WAITING.store(true, Ordering::Release);
    Ok((sends, Some(piece)))
}

fn owned_upload(shadow: &Arc<Shadow>, why: Upload) -> u64 {
    owned_upload_answered(shadow, why, compare::Answer::Ask)
}

fn owned_upload_answered(shadow: &Arc<Shadow>, why: Upload, answer: compare::Answer) -> u64 {
    #[cfg(feature = "diagnostics")]
    let _ = answer;
    let direct = direct_ptr(shadow);
    if matches!(why, Upload::Written)
        && let Some(object) = &shadow.uploaded
    {
        if object.in_class() && (BUFOBJ_DIFF_MIN..=BUFOBJ_DIFF_MAX).contains(&shadow.len) {
            #[cfg(not(feature = "diagnostics"))]
            if bufobj_lean() {
                if let Some(queued) = owned_upload_bufobj_lean(shadow, object, direct, answer) {
                    wait_unsent(shadow);
                    return queued;
                }
            } else if bufobj_unchanged(shadow) {
                return 0;
            }
            return match direct {
                Some(ptr) => owned_upload_bufobj_written_direct(shadow, object, ptr),
                None => owned_upload_bufobj_written(shadow, object),
            };
        }
        clear_bufobj_mirror(shadow);
    }
    #[cfg(not(feature = "diagnostics"))]
    if matches!(why, Upload::Written)
        && shadow.taken
        && shadow.readback.is_none()
        && compare::taken_on()
        && let Some(queued) = taken_upload_written(shadow, direct)
    {
        return queued;
    }
    let (queued, readable) = owned_upload_whole(shadow, why, direct);
    if !readable && shadow.taken {
        shadow.bufobj_watched.lock().unwrap_or_else(|e| e.into_inner()).lost();
    }
    queued
}

#[cfg(not(feature = "diagnostics"))]
fn taken_upload_written(shadow: &Arc<Shadow>, direct: Option<*mut u8>) -> Option<u64> {
    let (start, len) = (shadow.start as usize, shadow.len as usize);
    let (mut pages, mut runs) = (Vec::new(), Vec::new());
    let mut watched = shadow.bufobj_watched.lock().unwrap_or_else(|e| e.into_inner());
    let card_writes = shadow.card_writes.load(Ordering::Acquire);
    let now = compare::to_send(&mut watched, start, len, card_writes, &mut pages, &mut runs)?;
    if runs.len() > BUFOBJ_MAX_SPANS {
        runs = vec![(runs[0].0, runs[runs.len() - 1].1)];
    }
    let dirty = compare::bytes(&runs);
    if dirty < len {
        if dirty == 0 {
            watched.taken(now);
            return Some(0);
        }
        if taken_upload_runs(shadow, direct, &runs, dirty) {
            watched.taken(now);
            OWNED_UPLOADS[Upload::Written as usize * 2].fetch_add(1, Ordering::Relaxed);
            OWNED_UPLOADS[Upload::Written as usize * 2 + 1].fetch_add(dirty as u64, Ordering::Relaxed);
            return Some(dirty as u64);
        }
    }
    let (queued, readable) = owned_upload_whole(shadow, Upload::Written, direct);
    if queued == 0 || !readable {
        watched.lost();
    } else {
        watched.taken(now);
    }
    Some(queued)
}

#[cfg(not(feature = "diagnostics"))]
fn taken_upload_runs(shadow: &Arc<Shadow>, direct: Option<*mut u8>, runs: &[(usize, usize)], dirty: usize) -> bool {
    let start = shadow.start as usize;
    let read = |at: usize, into: &mut [u8]| {
        let readable = crate::host::read_title((start + at) as *const u8, into);
        if !readable {
            into.fill(0);
        }
        readable
    };
    let mut readable = true;
    if let Some(ptr) = direct {
        let sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
        for &(a, b) in runs {
            readable &= read(a, unsafe { std::slice::from_raw_parts_mut(ptr.add(a), b - a) });
        }
        std::sync::atomic::fence(Ordering::SeqCst);
        DIRECT_UPLOADS[1].fetch_add(dirty as u64, Ordering::Relaxed);
        OWNED_WAITING.store(true, Ordering::Release);
        drop(sends);
        return readable;
    }
    let mut made: Option<crate::staging::Made> = None;
    loop {
        let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
        match sends.staging.cut_from(dirty as u64, &mut made) {
            Ok(piece) => {
                let crate::staging::Piece { buffer: upload, offset, data, arena, own_bytes, lease } = piece;
                let into = unsafe { std::slice::from_raw_parts_mut(data, dirty) };
                let mut done = 0;
                let mut parts = Vec::with_capacity(runs.len());
                for &(a, b) in runs {
                    readable &= read(a, &mut into[done..done + (b - a)]);
                    parts.push((a as u64, offset + done as u64, (b - a) as u64));
                    done += b - a;
                }
                sends.sends.push(OwnedSend {
                    copy: shadow.clone(),
                    upload,
                    spans: OwnedSpans::Parts(parts),
                    tail: 0,
                    arena,
                    own_bytes,
                    lease,
                });
                OWNED_WAITING.store(true, Ordering::Release);
                drop(sends);
                drop(made);
                return readable;
            }
            Err(want) => {
                drop(sends);
                drop(made.take());
                match want.make() {
                    Some(m) => made = Some(m),
                    None => return false,
                }
            }
        }
    }
}

fn owned_upload_whole(shadow: &Arc<Shadow>, why: Upload, direct: Option<*mut u8>) -> (u64, bool) {
    if direct.is_some() {
        let sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
        let readable = owned_upload_held(sends, None, shadow, why);
        return (shadow.len, readable);
    }
    if shadow.uploaded.is_none()
        && shadow.readback.is_none()
        && let Some(place) = crate::carduploads::cut(shadow.len)
    {
        let crate::carduploads::Place { buffer, offset, data, lease } = place;
        let piece = crate::staging::Piece { buffer, offset, data, arena: None, own_bytes: 0, lease: Some(lease) };
        let sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
        return (shadow.len, owned_upload_held(sends, Some(piece), shadow, why));
    }
    let mut made: Option<crate::staging::Made> = None;
    loop {
        let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
        match sends.staging.cut_from(shadow.len, &mut made) {
            Ok(piece) => {
                let readable = owned_upload_held(sends, Some(piece), shadow, why);
                drop(made);
                return (shadow.len, readable);
            }
            Err(want) => {
                drop(sends);
                drop(made.take());
                match want.make() {
                    Some(m) => made = Some(m),
                    None => {
                        no_upload(shadow);
                        return (0, true);
                    }
                }
            }
        }
    }
}

#[cfg(not(feature = "diagnostics"))]
fn bufobj_unchanged(shadow: &Shadow) -> bool {
    let step = compare_step();
    thread_local! {
        static BESIDE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let mirror = shadow.bufobj_mirror.lock().unwrap_or_else(|e| e.into_inner());
    let Some(prev) = mirror.as_deref() else {
        return false;
    };
    if prev.len() != shadow.len as usize {
        return false;
    }
    BESIDE.with(|beside| {
        let mut beside = beside.borrow_mut();
        beside.resize(step, 0);
        let mut at = 0usize;
        while at < prev.len() {
            let n = step.min(prev.len() - at);
            let src = (shadow.start as usize + at) as *const u8;
            if !crate::host::read_title(src, &mut beside[..n]) || beside[..n] != prev[at..at + n] {
                return false;
            }
            at += n;
        }
        true
    })
}

#[cfg(not(feature = "diagnostics"))]
fn compare_step() -> usize {
    static STEP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *STEP.get_or_init(|| {
        let kb = std::env::var("LEILA_COMPARE_STEP_KB")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|kb| kb.is_power_of_two() && (4..=256).contains(kb))
            .unwrap_or(64);
        const _: () = assert!((4 << 10) % BUFOBJ_DIFF_BLOCK == 0);
        kb << 10
    })
}

#[cfg(not(feature = "diagnostics"))]
fn compare_in_place() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_COMPARE_IN_PLACE");
        tracing::info!(on, "buffer objects: closes compared in place (LEILA_COMPARE_IN_PLACE)");
        on
    });
    configured != crate::flip::on(crate::flip::COMPARE_IN_PLACE)
}

pub(crate) static COMPARED_IN_PLACE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
static IN_PLACE_FAULTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(target_arch = "x86_64")]
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
fn in_place_fault() {
    let faults = IN_PLACE_FAULTS.fetch_add(1, Ordering::Relaxed) + 1;
    if faults.is_power_of_two() {
        tracing::info!(faults, "buffer objects: a compare in place met a page that was gone");
    }
}

#[cfg_attr(feature = "diagnostics", allow(dead_code))]
fn add_span(spans: &mut Vec<(usize, usize)>, a: usize, b: usize) {
    if let Some(last) = spans.last_mut()
        && a <= last.1 + BUFOBJ_DIFF_BLOCK
    {
        last.1 = b;
    } else {
        spans.push((a, b));
    }
}

#[cfg(not(feature = "diagnostics"))]
fn bufobj_lean() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_BUFOBJ_LEAN");
        if on {
            tracing::info!("buffer objects: a close is compared with the mirror in one pass (LEILA_BUFOBJ_LEAN=1)");
        }
        on
    })
}

#[cfg(not(feature = "diagnostics"))]
struct Unsent<'a>(&'a Shadow);

#[cfg(not(feature = "diagnostics"))]
impl Drop for Unsent<'_> {
    fn drop(&mut self) {
        self.0.bufobj_unsent.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(not(feature = "diagnostics"))]
fn wait_unsent(shadow: &Shadow) {
    if shadow.bufobj_unsent.load(Ordering::Acquire) == 0 {
        return;
    }
    let start = std::time::Instant::now();
    while shadow.bufobj_unsent.load(Ordering::Acquire) != 0 && start.elapsed().as_millis() < 2 {
        std::thread::yield_now();
    }
}

#[cfg(not(feature = "diagnostics"))]
fn owned_upload_bufobj_lean(
    shadow: &Arc<Shadow>,
    object: &Arc<crate::bufobj::Object>,
    direct: Option<*mut u8>,
    answer: compare::Answer,
) -> Option<u64> {
    compare::take_owed().iter().for_each(upload_again);
    let step = compare_step();
    thread_local! {
        static BESIDE: std::cell::RefCell<(Vec<u8>, [Vec<(usize, usize)>; 3])> =
            const { std::cell::RefCell::new((Vec::new(), [const { Vec::new() }; 3])) };
    }
    let len = shadow.len as usize;
    BESIDE.with(|beside| {
        let mut beside = beside.borrow_mut();
        let (beside, [spans, pages, runs]) = &mut *beside;
        spans.clear();
        let start = shadow.start as usize;
        let once = compare::once(start, len);
        let begun = compare::counting().then(std::time::Instant::now);
        let read;
        {
            let mut mirror = shadow.bufobj_mirror.lock().unwrap_or_else(|e| e.into_inner());
            let prev = mirror.as_deref_mut().filter(|p| p.len() == len)?;
            if compare::left_out(len, object.bind()) {
                compare::owe(shadow);
                return Some(0);
            }
            let mut watched = shadow.bufobj_watched.lock().unwrap_or_else(|e| e.into_inner());
            let asked = compare::to_compare(&mut watched, start, len, answer, pages, runs);
            read = compare::bytes(runs);
            let how = compare::How::new(once, step, compare_in_place());
            let readable = compare::walk(start, prev, runs, how, beside, spans);
            if readable && let Some(asked) = asked {
                watched.taken(asked);
            }
            if !readable {
                if let Some(old) = mirror.take() {
                    release_bufobj_mirror_bytes(old.len() as u64);
                }
                return None;
            }
            if !spans.is_empty() {
                shadow.bufobj_unsent.fetch_add(1, Ordering::AcqRel);
            }
        }
        compare::took(begun);
        compare::compared(start, len, object.bind(), object.lock_open(), read, once, spans);
        if crate::faultlog::on() {
            crate::faultlog::compared(read, spans.iter().map(|&(a, b)| b - a).sum());
        }
        if spans.is_empty() {
            crate::bufobj::sent_partial(object, &[], 0);
            return Some(0);
        }
        let _unsent = Unsent(shadow);
        if spans.len() > 1 {
            let dirty: usize = spans.iter().map(|&(a, b)| b - a).sum();
            if spans.len() > BUFOBJ_MAX_SPANS || dirty.saturating_mul(4) >= len.saturating_mul(3) {
                let cover = (spans[0].0, spans[spans.len() - 1].1);
                spans.clear();
                spans.push(cover);
            }
        }
        let dirty_len: usize = spans.iter().map(|&(a, b)| b - a).sum();
        if let Some(ptr) = direct {
            let sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
            {
                let mirror = shadow.bufobj_mirror.lock().unwrap_or_else(|e| e.into_inner());
                let now = mirror.as_deref().filter(|p| p.len() == len)?;
                for &(a, b) in spans.iter() {
                    let dst = unsafe { std::slice::from_raw_parts_mut(ptr.add(a), b - a) };
                    dst.copy_from_slice(&now[a..b]);
                }
            }
            crate::bufobj::sent_partial(object, &[], dirty_len as u64);
            std::sync::atomic::fence(Ordering::SeqCst);
            DIRECT_UPLOADS[0].fetch_add(dirty_len as u64, Ordering::Relaxed);
            OWNED_WAITING.store(true, Ordering::Release);
            drop(sends);
            return Some(dirty_len as u64);
        }
        let mut made: Option<crate::staging::Made> = None;
        loop {
            let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
            let mirror = shadow.bufobj_mirror.lock().unwrap_or_else(|e| e.into_inner());
            let now = mirror.as_deref().filter(|p| p.len() == len)?;
            let Sends { sends: queued, staging, .. } = &mut *sends;
            match staging.cut_from(dirty_len as u64, &mut made) {
                Ok(piece) => {
                    let crate::staging::Piece { buffer: upload, offset, data, arena, own_bytes, lease } = piece;
                    let into = unsafe { std::slice::from_raw_parts_mut(data, dirty_len) };
                    let mut cursor = 0usize;
                    for &(a, b) in spans.iter() {
                        into[cursor..cursor + (b - a)].copy_from_slice(&now[a..b]);
                        cursor += b - a;
                    }
                    let owned_spans = if spans.len() == 1 {
                        OwnedSpans::Single { at: spans[0].0 as u64, offset, len: dirty_len as u64 }
                    } else {
                        let mut parts = Vec::with_capacity(spans.len());
                        let mut off = offset;
                        for &(a, b) in spans.iter() {
                            let n = (b - a) as u64;
                            parts.push((a as u64, off, n));
                            off += n;
                        }
                        OwnedSpans::Parts(parts)
                    };
                    crate::bufobj::sent_partial(object, &[], dirty_len as u64);
                    let first = shadow.unzeroed && !shadow.tail_zeroed.swap(true, Ordering::Relaxed);
                    let tail = if first { unfilled_tail(shadow.host_shape().0, shadow.len) } else { 0 };
                    queued.push(OwnedSend { copy: shadow.clone(), upload, spans: owned_spans, tail, arena, own_bytes, lease });
                    OWNED_WAITING.store(true, Ordering::Release);
                    drop(mirror);
                    drop(sends);
                    drop(made);
                    return Some(dirty_len as u64);
                }
                Err(want) => {
                    drop(mirror);
                    drop(sends);
                    drop(made.take());
                    match want.make() {
                        Some(m) => made = Some(m),
                        None => {
                            clear_bufobj_mirror(shadow);
                            no_upload(shadow);
                            return Some(0);
                        }
                    }
                }
            }
        }
    })
}

fn owned_upload_bufobj_written_direct(shadow: &Arc<Shadow>, object: &Arc<crate::bufobj::Object>, ptr: *mut u8) -> u64 {
    let len = shadow.len as usize;
    let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
    let dirty_len = {
        let Sends { diff_scratch, .. } = &mut *sends;
        let guard = ScratchGuard(diff_scratch);
        let DiffScratch { cur, spans } = &mut *guard.0;
        cur.resize(len, 0);
        let readable = crate::host::read_title(shadow.start as *const u8, cur);
        let mut mirror = shadow.bufobj_mirror.lock().unwrap_or_else(|e| e.into_inner());
        if !readable {
            if let Some(old) = mirror.take() {
                release_bufobj_mirror_bytes(old.len() as u64);
            }
            cur.fill(0);
            spans.clear();
            spans.push((0, len));
        } else if let Some(prev) = mirror.as_deref()
            && prev.len() == len
        {
            bufobj_dirty_spans(prev, cur, spans);
            if spans.is_empty() {
                crate::bufobj::sent_partial(object, cur, 0);
                return 0;
            }
        } else {
            spans.clear();
            spans.push((0, len));
        }
        let dirty_len: usize = spans.iter().map(|&(a, b)| b - a).sum();
        for &(a, b) in spans.iter() {
            let dst = unsafe { std::slice::from_raw_parts_mut(ptr.add(a), b - a) };
            dst.copy_from_slice(&cur[a..b]);
        }
        if readable {
            if let Some(prev) = mirror.as_deref_mut().filter(|p| p.len() == len) {
                for &(a, b) in spans.iter() {
                    prev[a..b].copy_from_slice(&cur[a..b]);
                }
            } else {
                if let Some(old) = mirror.take() {
                    release_bufobj_mirror_bytes(old.len() as u64);
                }
                if try_reserve_bufobj_mirror_bytes(len as u64) {
                    *mirror = Some(cur.clone());
                }
            }
        }
        crate::bufobj::sent_partial(object, cur, dirty_len as u64);
        dirty_len
    };
    std::sync::atomic::fence(Ordering::SeqCst);
    DIRECT_UPLOADS[0].fetch_add(dirty_len as u64, Ordering::Relaxed);
    OWNED_WAITING.store(true, Ordering::Release);
    drop(sends);
    dirty_len as u64
}

fn owned_upload_bufobj_written(shadow: &Arc<Shadow>, object: &Arc<crate::bufobj::Object>) -> u64 {
    let len = shadow.len as usize;
    let mut made: Option<crate::staging::Made> = None;
    loop {
        let mut sends = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
        let outcome = (|| -> Result<u64, crate::staging::Want> {
            let Sends { sends: queued, staging, diff_scratch } = &mut *sends;
            let guard = ScratchGuard(diff_scratch);
            let DiffScratch { cur, spans } = &mut *guard.0;
            cur.resize(len, 0);
            let readable = crate::host::read_title(shadow.start as *const u8, cur);
            let mut mirror = shadow.bufobj_mirror.lock().unwrap_or_else(|e| e.into_inner());
            if !readable {
                if let Some(old) = mirror.take() {
                    release_bufobj_mirror_bytes(old.len() as u64);
                }
                cur.fill(0);
                spans.clear();
                spans.push((0, len));
            } else if let Some(prev) = mirror.as_deref()
                && prev.len() == len
            {
                bufobj_dirty_spans(prev, cur, spans);
                if spans.is_empty() {
                    crate::bufobj::sent_partial(object, cur, 0);
                    return Ok(0);
                }
            } else {
                spans.clear();
                spans.push((0, len));
            }
            let dirty_len: usize = spans.iter().map(|&(a, b)| b - a).sum();
            let piece = staging.cut_from(dirty_len as u64, &mut made)?;
            let crate::staging::Piece { buffer: upload, offset, data, arena, own_bytes, lease } = piece;
            let into = unsafe { std::slice::from_raw_parts_mut(data, dirty_len) };
            let mut cursor = 0usize;
            if readable {
                if let Some(prev) = mirror.as_deref_mut().filter(|p| p.len() == len) {
                    for &(a, b) in spans.iter() {
                        let n = b - a;
                        prev[a..b].copy_from_slice(&cur[a..b]);
                        into[cursor..cursor + n].copy_from_slice(&cur[a..b]);
                        cursor += n;
                    }
                } else {
                    into.copy_from_slice(cur);
                    if let Some(old) = mirror.take() {
                        release_bufobj_mirror_bytes(old.len() as u64);
                    }
                    if try_reserve_bufobj_mirror_bytes(len as u64) {
                        *mirror = Some(cur.clone());
                    }
                }
            } else {
                into.fill(0);
            }
            let owned_spans = if spans.len() == 1 {
                OwnedSpans::Single { at: spans[0].0 as u64, offset, len: dirty_len as u64 }
            } else {
                let mut parts = Vec::with_capacity(spans.len());
                let mut off = offset;
                for &(a, b) in spans.iter() {
                    let n = (b - a) as u64;
                    parts.push((a as u64, off, n));
                    off += n;
                }
                OwnedSpans::Parts(parts)
            };
            crate::bufobj::sent_partial(object, cur, dirty_len as u64);
            let first = shadow.unzeroed && !shadow.tail_zeroed.swap(true, Ordering::Relaxed);
            let tail = if first { unfilled_tail(shadow.host_shape().0, shadow.len) } else { 0 };
            queued.push(OwnedSend {
                copy: shadow.clone(),
                upload,
                spans: owned_spans,
                tail,
                arena,
                own_bytes,
                lease,
            });
            OWNED_WAITING.store(true, Ordering::Release);
            Ok(dirty_len as u64)
        })();
        match outcome {
            Ok(queued_bytes) => {
                drop(sends);
                drop(made);
                return queued_bytes;
            }
            Err(want) => {
                drop(sends);
                drop(made.take());
                match want.make() {
                    Some(m) => made = Some(m),
                    None => {
                        clear_bufobj_mirror(shadow);
                        no_upload(shadow);
                        return 0;
                    }
                }
            }
        }
    }
}

pub(crate) fn upload_again(shadow: &std::sync::Weak<Shadow>) {
    let Some(shadow) = shadow.upgrade() else { return };
    let start = shadow.start;
    let held = buffers()
        .range((start, 0)..=(start, usize::MAX))
        .any(|(_, e)| e.shadow.as_ref().is_some_and(|s| Arc::ptr_eq(s, &shadow)));
    if !held || shadow.uploaded.as_ref().is_some_and(|object| !object.in_class()) {
        return;
    }
    owned_upload(&shadow, if shadow.readback.is_some() { Upload::Readback } else { Upload::Written });
}

fn no_upload(shadow: &Arc<Shadow>) {
    crate::uploadretry::copy(shadow);
    if shadow.uploaded.is_some() {
        crate::bufobj::no_upload();
    } else if OWNED_UPLOADS[4].fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::warn!(
            start = format_args!("{:#x}", shadow.start),
            len = shadow.len,
            "taken buffer: its bytes could not go up to its copy, no upload buffer"
        );
    }
}

fn in_place_of_unfilled<T>(
    copy: T,
    unzeroed: bool,
    zeroed: impl FnOnce() -> Option<T>,
    let_go: impl FnOnce(T),
) -> Option<T> {
    if !unzeroed {
        return Some(copy);
    }
    let_go(copy);
    zeroed()
}

fn uploaded_buffer(
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    size: u64,
    zeroed: bool,
    committed: impl FnOnce() -> Option<ID3D12Resource>,
) -> Option<(ID3D12Resource, bool)> {
    if zeroed {
        return committed().map(|buffer| (buffer, true));
    }
    let placed = crate::heaps::buffer(
        device,
        crate::heaps::Kind::Card,
        crate::hostmem::Pool::Copies,
        size,
        windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COMMON,
        windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    );
    match placed {
        Some(buffer) => {
            crate::host::note_buffer("unordered access, placed", &buffer, size);
            Some((buffer, false))
        }
        None => committed().map(|buffer| (buffer, true)),
    }
}

fn owned_upload_held(
    mut sends: std::sync::MutexGuard<'static, Sends>,
    piece: Option<crate::staging::Piece>,
    shadow: &Arc<Shadow>,
    why: Upload,
) -> bool {
    let mut readable = true;
    let len = shadow.len;
    let (data, send) = match piece {
        Some(crate::staging::Piece { buffer, offset, data, arena, own_bytes, lease }) => {
            (data, Some((buffer, offset, arena, own_bytes, lease)))
        }
        None => match direct_ptr(shadow) {
            Some(ptr) => (ptr, None),
            None => {
                drop(sends);
                no_upload(shadow);
                return false;
            }
        },
    };
    let into = unsafe { std::slice::from_raw_parts_mut(data, len as usize) };
    match &shadow.uploaded {
        Some(object) => {
            let why = match why {
                Upload::First => crate::bufobj::Sent::First,
                Upload::Written | Upload::Readback => crate::bufobj::Sent::Close,
            };
            #[cfg(feature = "diagnostics")]
            {
                let mut beside = vec![0u8; len as usize];
                if !crate::host::read_title(shadow.start as *const u8, &mut beside) {
                    beside.fill(0);
                }
                into.copy_from_slice(&beside);
                crate::bufobj::sent(object, why, &beside);
            }
            #[cfg(not(feature = "diagnostics"))]
            {
                if !crate::host::read_title(shadow.start as *const u8, into) {
                    into.fill(0);
                    readable = false;
                }
                crate::bufobj::sent(object, why, into);
            }
        }
        None => {
            if let Some(rb) = &shadow.readback {
                let mut beside = vec![0u8; len as usize];
                if !crate::host::read_title(shadow.start as *const u8, &mut beside) {
                    beside.fill(0);
                }
                into.copy_from_slice(&beside);
                crate::copyback::readbacks::sent_up(rb, &beside);
            } else if !crate::host::read_title(shadow.start as *const u8, into) {
                into.fill(0);
                readable = false;
            }
            if crate::traffic::same_on() {
                crate::traffic::seen(crate::traffic::TAKEN, shadow.start as usize, len as usize);
            }
            if !matches!(why, Upload::Readback) {
                let i = why as usize * 2;
                OWNED_UPLOADS[i].fetch_add(1, Ordering::Relaxed);
                OWNED_UPLOADS[i + 1].fetch_add(len, Ordering::Relaxed);
            }
        }
    }
    let Some((upload, offset, arena, own_bytes, lease)) = send else {
        std::sync::atomic::fence(Ordering::SeqCst);
        DIRECT_UPLOADS[usize::from(shadow.uploaded.is_none())].fetch_add(len, Ordering::Relaxed);
        OWNED_WAITING.store(true, Ordering::Release);
        drop(sends);
        return readable;
    };
    let first = shadow.unzeroed && !shadow.tail_zeroed.swap(true, Ordering::Relaxed);
    let tail = if first { unfilled_tail(shadow.host_shape().0, len) } else { 0 };
    sends.sends.push(OwnedSend {
        copy: shadow.clone(),
        upload,
        spans: OwnedSpans::Single { at: 0, offset, len },
        tail,
        arena,
        own_bytes,
        lease,
    });
    OWNED_WAITING.store(true, Ordering::Release);
    readable
}

fn unfilled_tail(width: u64, len: u64) -> u64 {
    width.saturating_sub(len)
}

pub(crate) fn owned_sends_waiting() -> bool {
    #[cfg(not(feature = "diagnostics"))]
    later::settle_all();
    OWNED_WAITING.load(Ordering::Acquire)
}

pub(crate) fn owned_sends(number: u64) -> Vec<OwnedSend> {
    let mut s = OWNED_SENDS.lock().unwrap_or_else(|e| e.into_inner());
    OWNED_WAITING.store(false, Ordering::Release);
    let sends = std::mem::take(&mut s.sends);
    for send in &sends {
        s.staging.taken(send.arena, number);
    }
    sends
}

fn insert_entry<S>(
    map: &mut BTreeMap<(u64, usize), Entry<S>>,
    key: (u64, usize),
    entry: Entry<S>,
    told: &mut u64,
    stale: &mut Vec<S>,
) {
    if let Some(old) = map.insert(key, entry) {
        *told = (*told).max(old.end);
        stale.extend(old.shadow);
    }
}

fn unregister_from<'a, S: 'a>(
    lock: impl FnOnce() -> std::sync::RwLockWriteGuard<'a, BTreeMap<(u64, usize), Entry<S>>>,
    resource: usize,
    start: u64,
    on_change: impl FnOnce(u64, u64),
    retire: impl FnOnce(S),
) {
    let gone = {
        let mut map = lock();
        map.remove(&(start, resource)).and_then(|entry| {
            on_change(start, entry.end);
            entry.shadow
        })
    };
    if let Some(shadow) = gone {
        retire(shadow);
    }
}

pub(crate) fn unregister(resource: usize, start: u64) {
    unregister_from(
        buffers_mut,
        resource,
        start,
        crate::descriptor::stage::changed,
        crate::host::retire,
    );
}

#[cfg(feature = "diagnostics")]
pub(crate) fn extent(address: u64) -> Option<(u64, u64)> {
    buffers()
        .range(..=(address, usize::MAX))
        .rev()
        .take(64)
        .find(|(_, e)| e.end > address)
        .map(|(k, e)| (k.0, e.end - k.0))
}

#[track_caller]
pub(crate) fn find(address: u64, len: u64) -> Option<Arc<Shadow>> {
    found(address, len).map(Found::shared)
}

#[track_caller]
pub(crate) fn found(address: u64, len: u64) -> Option<Found> {
    let end = address.checked_add(len.max(1))?;
    if crate::pieces::holds(address, len) {
        return crate::pieces::answer(address).map(Found::Shared);
    }
    #[cfg(feature = "diagnostics")]
    if crate::pager::in_arena(address as usize, 1) {
        crate::pieces::arena_asked(address, std::panic::Location::caller());
    }
    if let Some(copy) = kept(address, end, std::rc::Rc::clone) {
        #[cfg(feature = "diagnostics")]
        KEPT_ASKS[0].fetch_add(1, Ordering::Relaxed);
        return Some(Found::Kept(copy));
    }
    let opened = OPENED.load(Ordering::Acquire);
    KEPT_ANSWERS.with_borrow_mut(|(kept, _)| {
        if kept.iter().any(|k| k.opened != opened) {
            kept.retain(|k| k.opened == opened);
        }
    });
    lookup(address, len, end).map(Found::Shared)
}

const NULL_PAGE: u64 = 0x1_0000;

pub(crate) static NULL_ASKS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn in_null_page(address: u64) -> bool {
    address < NULL_PAGE
}

fn zeros_of(
    bytes: u64,
    pool: crate::hostmem::Pool,
    what: &'static str,
) -> Option<(ID3D12Resource, u64)> {
    let (buffer, _) = host()?.shared_buffer(pool, bytes)?;
    crate::host::name(&buffer, || what.into());
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    Some((buffer, gpu))
}

pub(crate) fn kept_once<'a, T>(
    cell: &'a std::sync::OnceLock<T>,
    failed: &std::sync::atomic::AtomicU64,
    frame: u64,
    make: impl FnOnce() -> Option<T>,
) -> Option<&'a T> {
    use std::sync::atomic::Ordering::Relaxed;
    if let Some(kept) = cell.get() {
        return Some(kept);
    }
    if failed.load(Relaxed) == frame.saturating_add(1) {
        return None;
    }
    let Some(made) = make() else {
        failed.store(frame.saturating_add(1), Relaxed);
        return None;
    };
    Some(cell.get_or_init(|| made))
}

pub(crate) fn zeros() -> Option<u64> {
    static ZEROS: std::sync::OnceLock<(ID3D12Resource, u64)> = std::sync::OnceLock::new();
    static FAILED: AtomicU64 = AtomicU64::new(0);
    kept_once(&ZEROS, &FAILED, crate::frame::current(), || {
        zeros_of(
            NULL_PAGE,
            crate::hostmem::Pool::Copies,
            "zeros for views at a null address",
        )
    })
    .map(|z| z.1)
}

const HEAP_TABLE_BYTES: u64 = leila_shader::emit::SLOT_STRIDES_COUNT as u64 * 4;

pub(crate) fn heap_table_zeros() -> Option<u64> {
    static ZEROS: std::sync::OnceLock<(ID3D12Resource, u64)> = std::sync::OnceLock::new();
    static FAILED: AtomicU64 = AtomicU64::new(0);
    kept_once(&ZEROS, &FAILED, crate::frame::current(), || {
        zeros_of(
            HEAP_TABLE_BYTES,
            crate::hostmem::Pool::Bind,
            "zeros for the tables of a view heap that is not set",
        )
    })
    .map(|z| z.1)
}

#[cfg(feature = "diagnostics")]
fn say_null_ask(address: u64, len: u64, at: &'static std::panic::Location<'static>) {
    static SAID: Mutex<Vec<(&'static std::panic::Location<'static>, u64)>> = Mutex::new(Vec::new());
    let times = {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        match said.iter_mut().find(|s| s.0 == at) {
            Some(s) => {
                s.1 += 1;
                s.1
            }
            None => {
                said.push((at, 1));
                1
            }
        }
    };
    if !times.is_power_of_two() {
        return;
    }
    tracing::warn!(
        address = format_args!("{address:#x}"),
        len,
        times,
        asked_at = %at,
        "host copy: of title memory asked for in the first 64 KiB, or outside buffers where its window would begin there, \
         none is made"
    );
}

fn holding(map: &Buffers, address: u64, end: u64) -> Option<(u64, usize)> {
    map.range(..=(address, usize::MAX)).rev().take(64).find(|(_, e)| e.end >= end).map(|(k, _)| *k)
}

fn heap_buffer(map: &Buffers, key: (u64, usize)) -> Option<(u64, u64)> {
    let end = map.get(&key)?.end;
    if !crate::regions::in_graphics_heap(key.0 as usize, end as usize) {
        return None;
    }
    map.range(..=(key.0, usize::MAX))
        .filter(|(k, e)| e.end >= end && crate::regions::in_graphics_heap(k.0 as usize, e.end as usize))
        .map(|(k, e)| (k.0, e.end))
        .min_by_key(|&(start, end)| (start, std::cmp::Reverse(end)))
}

fn holding_span(map: &Buffers, address: u64, end: u64) -> Option<((u64, usize), u64, u64)> {
    let mut from = None;
    let mut passed = 0;
    for (k, e) in map.range(..=(address, usize::MAX)).rev().take(64) {
        let from = *from.get_or_insert(k.0);
        if e.end >= end {
            let until = map
                .range((std::ops::Bound::Excluded((address, usize::MAX)), std::ops::Bound::Unbounded))
                .next()
                .map_or(u64::MAX, |(k, _)| k.0);
            return Some((*k, from.max(passed), until));
        }
        passed = passed.max(e.end);
    }
    None
}

pub(crate) fn view_extent(base: u64, width: u64, read_end: u64) -> u64 {
    if width == 0 || !width.is_multiple_of(16) {
        return width;
    }
    let Some(end) = base.checked_add(width) else { return width };
    if kept(base, end, |_| ()).is_some() {
        return width;
    }
    let map = buffers();
    if holding(&map, base, end).is_some() {
        return width;
    }
    let Some((_, entry)) = map.range((base, 0)..=(base, usize::MAX)).max_by_key(|(_, e)| e.end) else {
        return width;
    };
    let len = entry.end - base;
    let padded = len.next_multiple_of(16) == width;
    let inside = read_end <= entry.end;
    #[cfg(feature = "diagnostics")]
    {
        let tail_held = map.range((entry.end, 0)..(end, 0)).next().is_some();
        let chain = entry.object.as_ref().map(|o| o.chain());
        drop(map);
        padded::seen(base, len, width, padded, inside, tail_held, chain);
    }
    if padded && inside { len } else { width }
}

#[cfg(feature = "diagnostics")]
mod padded {
    use std::collections::{HashMap, HashSet};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use crate::writers::DEPTH;

    const CUT: usize = 0;
    const NOT_PADDED: usize = 16;
    const READ_PAST: usize = 17;
    const TAIL_HELD: usize = 18;
    const WINDOWS: usize = 19;
    const N: usize = 20;
    static COUNTS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
    static LAST: Mutex<[u64; N]> = Mutex::new([0; N]);

    #[derive(Default)]
    struct Site {
        views: u64,
        buffers: u64,
        most: u64,
    }
    type Sites = HashMap<[u64; DEPTH], Site>;
    static SITES: Mutex<Option<Sites>> = Mutex::new(None);
    static CUT_TO: Mutex<Option<HashSet<(u64, u64)>>> = Mutex::new(None);
    const BUFFERS_MOST: usize = 1 << 16;

    pub(super) fn seen(
        base: u64,
        len: u64,
        width: u64,
        padded: bool,
        inside: bool,
        tail_held: bool,
        chain: Option<[u64; DEPTH]>,
    ) {
        let add = |i: usize| COUNTS[i].fetch_add(1, Relaxed);
        if !padded {
            add(NOT_PADDED);
            return;
        }
        if !inside {
            add(READ_PAST);
            return;
        }
        let cut = width - len;
        add(CUT + cut as usize);
        if tail_held {
            add(TAIL_HELD);
        }
        let new = {
            let mut set = CUT_TO.lock().unwrap_or_else(|e| e.into_inner());
            let set = set.get_or_insert_with(HashSet::new);
            set.len() < BUFFERS_MOST && set.insert((base, len))
        };
        let mut sites = SITES.lock().unwrap_or_else(|e| e.into_inner());
        let site = sites.get_or_insert_with(HashMap::new).entry(chain.unwrap_or([0; DEPTH])).or_default();
        site.views += 1;
        site.buffers += u64::from(new);
        site.most = site.most.max(cut);
    }

    pub(super) fn window_made() {
        COUNTS[WINDOWS].fetch_add(1, Relaxed);
    }

    pub(super) fn report(frames: f64) {
        let now: [u64; N] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
        let last = std::mem::replace(&mut *LAST.lock().unwrap_or_else(|e| e.into_inner()), now);
        let per = |i: usize| (now[i] - last[i]) as f64 / frames.max(1.0);
        let cut_now: u64 = now[CUT..CUT + 16].iter().sum();
        let cut_last: u64 = last[CUT..CUT + 16].iter().sum();
        let by_bytes: Vec<String> =
            (1..16).filter(|&b| now[CUT + b] > 0).map(|b| format!("{b} B {}", now[CUT + b])).collect();
        let sites: Vec<String> = {
            let sites = SITES.lock().unwrap_or_else(|e| e.into_inner());
            let mut rows: Vec<(&[u64; DEPTH], &Site)> = sites.iter().flatten().collect();
            rows.sort_by_key(|r| std::cmp::Reverse(r.1.views));
            rows.iter()
                .take(12)
                .map(|(chain, s)| {
                    let by = if chain.iter().all(|&f| f == 0) {
                        "a buffer of the API's".to_owned()
                    } else {
                        crate::writers::chain_text(chain)
                    };
                    format!("{} views, {} buffers, up to {} B cut: {by}", s.views, s.buffers, s.most)
                })
                .collect()
        };
        let (alive, alive_bytes) = super::windows_in_heaps();
        tracing::debug!(
            "  buffer views whose description pads their buffer (the width rounded up to 16 B past it), per frame: \
             found by the buffer cut to its size {:.1} ({cut_now} since the start; by the bytes cut: {}); left to the \
             padded width: not the buffer's size rounded up to 16 B {:.1} ({} since the start), elements past the \
             buffer's end {:.1} ({} since the start); cut with another buffer registered in the bytes left out (must \
             be 0) {} since the start; by the creation of the buffer cut to, since the start: {}. Windows outside \
             buffers for asks in the two heaps: made {:.2} a frame ({} since the start), alive {alive} ({:.1} MB)",
            (cut_now - cut_last) as f64 / frames.max(1.0),
            if by_bytes.is_empty() { "none".to_owned() } else { by_bytes.join(", ") },
            per(NOT_PADDED),
            now[NOT_PADDED],
            per(READ_PAST),
            now[READ_PAST],
            now[TAIL_HELD],
            if sites.is_empty() { "none".to_owned() } else { sites.join("; ") },
            per(WINDOWS),
            now[WINDOWS],
            alive_bytes as f64 / 1e6,
        );
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn padded_report(frames: f64) {
    padded::report(frames);
}

#[cfg(feature = "diagnostics")]
fn windows_in_heaps() -> (u64, u64) {
    let loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
    loose
        .values()
        .filter(|s| crate::bufobj::counts_miss(s.asked[0].load(Ordering::Relaxed) as usize))
        .fold((0, 0), |(n, bytes), s| (n + 1, bytes + s.len))
}

fn note_small(shadow: &Shadow) {
    #[cfg(feature = "diagnostics")]
    if !shadow.owned && !shadow.mapped && shadow.len.next_multiple_of(1 << 16) < card_least() {
        let frame = crate::frame::current();
        if shadow.seen.load(Ordering::Relaxed) != frame && shadow.seen.swap(frame, Ordering::Relaxed) != frame {
            SMALL[if shadow.card.is_some() { 1 } else { 2 }].fetch_add(1, Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = shadow;
}

enum Plan {
    Uploaded(Arc<crate::bufobj::Object>),
    Owned,
    Fed(u64, u64),
    Mirrored,
}

struct Seen {
    end: u64,
    taken: bool,
    object: Option<Arc<crate::bufobj::Object>>,
    in_class: bool,
}

impl Seen {
    fn of(entry: &Entry) -> Seen {
        Seen {
            end: entry.end,
            taken: entry.taken,
            object: entry.object.clone(),
            in_class: entry.object.as_ref().is_some_and(|o| o.in_class()),
        }
    }

    fn holds(&self, entry: &Entry) -> bool {
        entry.end == self.end
            && entry.taken == self.taken
            && match (&entry.object, &self.object) {
                (None, None) => true,
                (Some(now), Some(then)) => Arc::ptr_eq(now, then) && now.in_class() == self.in_class,
                _ => false,
            }
    }
}

#[cfg(feature = "diagnostics")]
static LOST: AtomicU64 = AtomicU64::new(0);

#[track_caller]
fn lookup(address: u64, len: u64, end: u64) -> Option<Arc<Shadow>> {
    let mut upload: Option<crate::staging::Made> = None;
    'ask: loop {
        let (key, seen, plan) = {
            let map = buffers();
            let Some((key, from, until)) = holding_span(&map, address, end) else {
                return missed(map, address, end, len);
            };
            let entry = &map[&key];
            if let Some(shadow) = &entry.shadow {
                if entry.object.is_none() && shadow.fed {
                    #[cfg(feature = "diagnostics")]
                    KEPT_ASKS[1].fetch_add(1, Ordering::Relaxed);
                    keep(Kept {
                        opened: OPENED.load(Ordering::Acquire),
                        from,
                        until,
                        end: entry.end,
                        copy: std::rc::Rc::new(shadow.clone()),
                    });
                }
                match &entry.object {
                    Some(object) if object.in_class() => return Some(shadow.clone()),
                    Some(_) if shadow.uploaded.is_some() => {}
                    _ => {
                        note_small(shadow);
                        return Some(shadow.clone());
                    }
                }
            }
            let bytes = entry.end - key.0;
            let plan = match &entry.object {
                Some(object) if object.in_class() => Plan::Uploaded(object.clone()),
                _ if crate::regions::owned(key.0 as usize, bytes as usize) => Plan::Owned,
                _ if crate::regions::in_graphics_heap(key.0 as usize, (key.0 + bytes) as usize)
                    && crate::heapfeed::feeding(key.0, bytes) =>
                {
                    let heap = if crate::heapfeed::on() && !crate::heapfeed::made() { heap_buffer(&map, key) } else { None };
                    let (from, to) = heap.unwrap_or((key.0, key.0 + bytes));
                    Plan::Fed(from, to)
                }
                _ => Plan::Mirrored,
            };
            (key, Seen::of(entry), plan)
        };
        let bytes = seen.end - key.0;
        let mut copy = match plan {
            Plan::Uploaded(object) => Shadow::uploaded_copy(object, false)?.into_arc(),
            Plan::Owned => Shadow::owned_copy(key.0, bytes, false)?.into_arc(),
            Plan::Fed(from, to) => match fed_for(key.0, bytes, from, to) {
                Some(fed) => fed,
                None => mirrored(key.0, bytes)?.into_arc(),
            },
            Plan::Mirrored => mirrored(key.0, bytes)?.into_arc(),
        };
        if copy.card.is_some() {
            note_carded_in(&CARDED, &copy);
            if touched_only() {
                TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(&copy));
            }
        }
        let mut no_memory = false;
        loop {
            let mut map = buffers_mut();
            let entry = match holding(&map, address, end) {
                Some(k) if k == key => map.get_mut(&key).filter(|e| seen.holds(e)),
                _ => None,
            };
            let Some(entry) = entry else {
                drop(map);
                lost(copy);
                continue 'ask;
            };
            let stale = !seen.in_class && entry.shadow.as_ref().is_some_and(|s| s.uploaded.is_some());
            if !stale && let Some(shadow) = &entry.shadow {
                let shadow = shadow.clone();
                drop(map);
                lost(copy);
                note_small(&shadow);
                return Some(shadow);
            }
            let first = copy.uploaded.is_some() || (entry.taken && entry.upload && copy.taken);
            let sends = if first && !no_memory {
                match first_sends(copy.len, direct_ptr(&copy).is_some(), &mut upload) {
                    Ok(sends) => Some(sends),
                    Err(want) => {
                        drop(map);
                        drop(upload.take());
                        match want.make() {
                            Some(made) => upload = Some(made),
                            None => {
                                no_memory = true;
                                if let Some(object) = copy.uploaded.clone() {
                                    let unzeroed = copy.unzeroed;
                                    let zeroed = || Shadow::uploaded_copy(object, true).map(Arc::new);
                                    copy = in_place_of_unfilled(copy, unzeroed, zeroed, lost)?;
                                }
                            }
                        }
                        continue;
                    }
                }
            } else {
                None
            };
            if let Some(object) = &copy.uploaded {
                object.first_use();
            }
            if let Some(rb) = &copy.readback {
                rb.copy_made(&copy);
            }
            if first && copy.uploaded.is_none() {
                entry.upload = false;
            }
            let old = if stale { entry.shadow.take() } else { None };
            if old.is_some() {
                crate::descriptor::stage::changed(key.0, entry.end);
            }
            entry.shadow = Some(copy.clone());
            drop(map);
            match sends {
                Some((sends, piece)) => {
                    owned_upload_held(sends, piece, &copy, Upload::First);
                }
                None if first => {
                    if direct_ptr(&copy).is_none() {
                        no_upload(&copy);
                    }
                }
                None => {}
            }
            if let Some(old) = old {
                crate::host::retire(old);
            }
            note_small(&copy);
            return Some(copy);
        }
    }
}

fn lost(copy: Arc<Shadow>) {
    #[cfg(feature = "diagnostics")]
    if !copy.fed {
        LOST.fetch_add(1, Ordering::Relaxed);
    }
    drop(copy);
}

fn fed_for(start: u64, len: u64, from: u64, to: u64) -> Option<Arc<Shadow>> {
    static MAKING: Mutex<()> = Mutex::new(());
    let making = MAKING.lock().unwrap_or_else(|e| e.into_inner());
    if !crate::heapfeed::feeding(start, len) {
        return None;
    }
    if let Some(fed) = crate::heapfeed::holding(start, len) {
        return Some(fed);
    }
    if crate::heapfeed::made() {
        crate::heapfeed::beside(start, len);
        return None;
    }
    let fed = Shadow::fed_copy(from, to - from).map(Arc::new);
    if let Some(fed) = &fed
        && crate::heapfeed::fill(fed)
    {
        return Some(fed.clone());
    }
    let filled = crate::heapfeed::holding(start, len);
    if filled.is_none() {
        crate::heapfeed::refused(start, len, "its card buffer, or upload memory for its first fill, could not be made");
    }
    drop(making);
    drop(fed);
    filled
}

fn mirrored(start: u64, len: u64) -> Option<Shadow> {
    let size = len.next_multiple_of(1 << 16);
    let host = host()?;
    let mut slab = None;
    let placed = crate::ownedslab::place_shared(size).and_then(|(heap, offset, placed)| {
        let (buffer, data) = host
            .shared_buffer_from(&heap, offset, size)
            .filter(|(buffer, _)| crate::poolheap::hold(buffer, &heap))?;
        crate::host::note_buffer("shared", &buffer, size);
        slab = Some(placed);
        Some((buffer, data))
    });
    let (buffer, data) = match placed {
        Some(made) => made,
        None => host.shared_buffer(crate::hostmem::Pool::Copies, size)?,
    };
    crate::host::name(&buffer, || format!("title buffer {start:#x}+{len:#x}"));
    let (buffer, card) = match card_for(size) {
        Some(on_card) => {
            crate::host::name(&on_card, || format!("title buffer {start:#x}+{len:#x} on the card"));
            tracing::debug!(start = format_args!("{start:#x}"), len, "host copy: a buffer's is in the card's memory");
            let card = Card {
                staging: buffer,
                before: Mutex::default(),
                dirty: Mutex::default(),
                sent: Mutex::default(),
                touched: AtomicBool::new(false),
                size,
            };
            (on_card, Some(card))
        }
        None => (buffer, None),
    };
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    if len >= 16 << 20 {
        tracing::debug!(start = format_args!("{start:#x}"), len, "host copy: a large buffer's made");
    } else {
        tracing::trace!(start = format_args!("{start:#x}"), len, "host copy: a buffer's made");
    }
    let mut shadow = Shadow::new(buffer, data, gpu, start, len);
    shadow.slab = slab;
    #[cfg(feature = "diagnostics")]
    if card.is_none() && size < card_least() {
        SMALL[0].fetch_add(1, Ordering::Relaxed);
    }
    shadow.card = card;
    Some(shadow)
}

#[track_caller]
fn missed<M: std::ops::Deref<Target = Buffers>>(map: M, address: u64, end: u64, len: u64) -> Option<Arc<Shadow>> {
    #[cfg(feature = "diagnostics")]
    let crossing = crate::bufobj::counts_miss(address as usize).then(|| {
        map.range(..=(address, usize::MAX)).rev().take(64).any(|(k, e)| k.0 <= address && e.end > address)
    });
    drop(map);
    if address < NULL_PAGE {
        #[cfg(feature = "diagnostics")]
        say_null_ask(address, len, std::panic::Location::caller());
        NULL_ASKS.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(crossing) = crossing {
        use crate::bufobj::Miss;
        let what = if crossing { Miss::Crossing } else { Miss::Unknown };
        crate::bufobj::missed(address as usize, (end - address) as usize, std::panic::Location::caller(), what);
    }
    loose(address, end, len <= 1)
}

const WINDOW: u64 = 4 << 20;

fn window_of(address: u64, end: u64, grid: u64) -> (u64, u64) {
    let start = address & !(grid - 1);
    (start, end.next_multiple_of(grid) - start)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn window_cover() -> u64 {
    let loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
    cover(loose.keys().copied())
}

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
fn cover(windows: impl Iterator<Item = (u64, u64)>) -> u64 {
    let (mut covered, mut reached) = (0, 0);
    for (start, bytes) in windows {
        let end = start + bytes;
        if end > reached {
            covered += end - start.max(reached);
            reached = end;
        }
    }
    covered
}

static LOOSE: Mutex<BTreeMap<(u64, u64), Arc<Shadow>>> = Mutex::new(BTreeMap::new());

fn window_reach(address: u64, end: u64, window_end: u64, unsized_ask: bool) -> (u64, u64) {
    let until = if unsized_ask { window_end } else { end };
    (address, until.max(address.saturating_add(1)) - address)
}

#[track_caller]
fn loose(address: u64, end: u64, unsized_ask: bool) -> Option<Arc<Shadow>> {
    let mut map = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
    let (mut start, mut len) = window_of(address, end, WINDOW);
    let (clamped, over_taken) =
        crate::regions::clamp_outside_taken(address as usize, end as usize, start as usize, len as usize);
    if let Some((cs, cl)) = clamped {
        start = cs as u64;
        len = cl as u64;
    }
    if start < NULL_PAGE {
        drop(map);
        #[cfg(feature = "diagnostics")]
        say_null_ask(address, end - address, std::panic::Location::caller());
        NULL_ASKS.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let note = |shadow: &Shadow| {
        crate::host::note_used(&shadow.used);
        shadow.asked[0].fetch_min(address, Ordering::Relaxed);
        shadow.asked[1].fetch_max(end, Ordering::Relaxed);
        if unsized_ask {
            shadow.unsized_asks.fetch_add(1, Ordering::Relaxed);
        }
    };
    if let Some(shadow) = map.get(&(start, len)) {
        let (at, bytes) = window_reach(address, end, start + len, unsized_ask);
        if crate::regions::touches_taken(at as usize, bytes as usize) {
            crate::regions::ask_reaches_taken(
                address as usize,
                bytes as usize,
                start as usize,
                len as usize,
                std::panic::Location::caller(),
            );
        }
        note(shadow);
        return Some(shadow.clone());
    }
    if crate::regions::owned(start as usize, len as usize) {
        crate::regions::refused(crate::regions::Refused::Window, address as usize, (end - address) as usize);
        let shadow = Shadow::owned_copy(start, len, true)?.into_arc();
        note(&shadow);
        map.insert((start, len), shadow.clone());
        crate::descriptor::stage::changed(start, start + len);
        return Some(shadow);
    }
    if over_taken {
        crate::regions::window_over_taken(
            address as usize,
            (end - address) as usize,
            start as usize,
            len as usize,
            std::panic::Location::caller(),
        );
        let (at, bytes) = window_reach(address, end, start + len, unsized_ask);
        if crate::regions::touches_taken(at as usize, bytes as usize) {
            crate::regions::ask_reaches_taken(
                address as usize,
                bytes as usize,
                start as usize,
                len as usize,
                std::panic::Location::caller(),
            );
        }
    }
    let mapped = window_mapped_for(len);
    let is_mapped = mapped.is_ok();
    let refused = mapped.as_ref().is_err_and(|room| *room);
    let (buffer, data) = match mapped {
        Ok(made) => made,
        Err(_) => host()?.shared_buffer(crate::hostmem::Pool::Copies, len)?,
    };
    crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x}"));
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    tracing::trace!(
        start = format_args!("{start:#x}"),
        len,
        "host copy: of loose memory, made"
    );
    #[cfg(feature = "diagnostics")]
    if crate::bufobj::counts_miss(address as usize) {
        padded::window_made();
    }
    let mut shadow = Shadow::new(buffer, data, gpu, start, len);
    shadow.window = true;
    shadow.skip_taken = !over_taken;
    shadow.mapped = is_mapped;
    shadow.refused = refused;
    let shadow = shadow.into_arc();
    note(&shadow);
    map.insert((start, len), shadow.clone());
    crate::descriptor::stage::changed(start, start + len);
    Some(shadow)
}

pub(crate) fn near(va: u64) -> String {
    let mut all: Vec<(u64, u64, u64)> = buffers()
        .values()
        .filter_map(|e| e.shadow.as_deref().map(|s| (s.gpu, s.start, s.len)))
        .collect();
    all.extend(
        LOOSE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|s| (s.gpu, s.start, s.len)),
    );
    let below = all.iter().filter(|c| c.0 <= va).max();
    let above = all.iter().filter(|c| c.0 > va).min();
    let mut text = match below {
        Some(&(gpu, start, len)) => format!(
            "; the nearest title memory copy below it: {start:#x}+{len:#x} at host {gpu:#x}, offset {:#x}",
            va - gpu
        ),
        None => "; no title memory copy below it".into(),
    };
    if let Some(&(gpu, start, len)) = above {
        text.push_str(&format!(
            "; the nearest above: {start:#x}+{len:#x} at host {gpu:#x} ({} copies in all)",
            all.len()
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    #[test]
    fn refused_windows_are_asked_for_again_a_little_at_a_time() {
        const MB: u64 = 1 << 20;
        let refused = || (0..40u64).map(|i| ((i, 4 * MB), 4 * MB));
        assert!(super::asked_again(refused(), 383 * MB, 64 * MB).is_empty(), "no room, and none is made anew");
        let first = super::asked_again(refused(), 384 * MB, 64 * MB);
        assert_eq!(first.len(), 16);
        assert_eq!(super::asked_again([((1, 1), 80 * MB), ((2, 2), 8 * MB)].into_iter(), 900 * MB, 64 * MB), [(2, 2)]);
    }

    #[test]
    fn a_direct_first_upload_takes_the_lock_and_no_upload_memory() {
        let waiting = super::owned_sends_waiting();
        let mut made = None;
        let (sends, piece) = super::first_sends(1 << 20, true, &mut made).unwrap_or_else(|_| panic!("asked for memory"));
        assert!(piece.is_none(), "a direct copy cut upload memory");
        assert!(super::owned_sends_waiting(), "a direct first upload makes the next submission take the lock");
        drop(sends);
        super::OWNED_WAITING.store(waiting, Ordering::Release);
        assert!(made.is_none());
    }

    #[test]
    fn direct_mapped_copies_are_capped_at_one_gib() {
        use super::{DIRECT_MOST, direct_within_cap};
        assert_eq!(DIRECT_MOST, 1024 << 20);
        assert!(direct_within_cap(0, DIRECT_MOST));
        assert!(!direct_within_cap(1, DIRECT_MOST));
        assert!(direct_within_cap(DIRECT_MOST - (64 << 10), 64 << 10));
        assert!(!direct_within_cap(DIRECT_MOST - (64 << 10), (64 << 10) + 1));
        assert!(!direct_within_cap(u64::MAX, 1));
    }
    use super::*;

    #[test]
    fn single_copy_needs_both_the_switch_and_a_uma_host() {
        assert!(single_copy(true, true));
        assert!(!single_copy(false, true));
        assert!(!single_copy(true, false));
        assert!(!single_copy(false, false));
    }

    #[test]
    fn card_dirty_touched_switch_is_off_by_default() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no"), Some("other")] {
            assert!(!touched_switch(off), "{off:?}");
        }
        for on in ["1", "on", "true", "yes", " ON "] {
            assert!(touched_switch(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn taken_ranges_are_skipped_only_for_non_owned_windows() {
        let called = std::cell::Cell::new(false);
        let parts = copy_parts(0x1000, 0x5000, true, false, true, || {
            called.set(true);
            vec![(0x3000, 0x4000), (0x2000, 0x2800)]
        });
        assert!(called.get());
        assert_eq!(
            parts,
            Some(vec![(0x1000, 0x2000), (0x2800, 0x3000), (0x4000, 0x5000)])
        );

        for (window, owned, skip_taken) in [
            (false, false, true),
            (true, true, true),
            (true, false, false),
        ] {
            let called = std::cell::Cell::new(false);
            assert_eq!(
                copy_parts(0x1000, 0x5000, window, owned, skip_taken, || {
                    called.set(true);
                    vec![(0x2000, 0x3000)]
                }),
                None
            );
            assert!(!called.get());
        }
    }

    #[test]
    fn padded_fallback_window_copies_only_unowned_parts() {
        const START: usize = 0x7000_0000_0000;
        const TAKEN_LEN: usize = 0x48;
        let taken_start = START + 0x548;
        assert!(crate::regions::take(taken_start, TAKEN_LEN));
        struct Untake(usize);
        impl Drop for Untake {
            fn drop(&mut self) {
                let _ = crate::regions::untake(self.0);
            }
        }
        let _untake = Untake(taken_start);

        let (window, over_taken) = crate::regions::clamp_outside_taken(
            START + 0x800,
            START + 0x900,
            START,
            0x4000,
        );
        assert!(!over_taken);
        let (start, len) = window.expect("ask is inside an unowned gap");
        assert_eq!((start, len), (START, 0x10000));

        let parts = copy_parts(start, start + len, true, false, true, || {
            crate::regions::taken_in(start, start + len)
        })
        .expect("window has a taken range to exclude");
        let mut copied_ranges = Vec::new();
        let copied = copy_guarded_parts(
            parts,
            crate::regions::guard_not_taken,
            |lo, hi| {
                copied_ranges.push((lo, hi));
                hi - lo
            },
            |_, _| {},
        );

        assert_eq!(
            copied_ranges,
            vec![(START, taken_start), (taken_start + TAKEN_LEN, START + 0x10000)]
        );
        assert_eq!(copied, 0x10000 - TAKEN_LEN);
        assert!(crate::regions::guard_not_taken(taken_start, TAKEN_LEN).is_none());
    }

    #[test]
    fn a_failed_make_is_retried_next_frame_and_a_made_value_is_kept() {
        let cell = std::sync::OnceLock::new();
        let failed = AtomicU64::new(0);
        let makes = std::cell::Cell::new(0);
        let ask = |frame: u64, value: Option<u32>| {
            kept_once(&cell, &failed, frame, || {
                makes.set(makes.get() + 1);
                value
            })
            .copied()
        };
        assert_eq!(ask(5, None), None);
        assert_eq!(makes.get(), 1);
        assert_eq!(ask(5, Some(7)), None);
        assert_eq!(makes.get(), 1);
        assert_eq!(ask(6, None), None);
        assert_eq!(makes.get(), 2);
        assert_eq!(ask(7, Some(7)), Some(7));
        assert_eq!(makes.get(), 3);
        assert_eq!(ask(8, Some(9)), Some(7));
        assert_eq!(makes.get(), 3);
        let cell = std::sync::OnceLock::new();
        let failed = AtomicU64::new(0);
        let makes = std::cell::Cell::new(0);
        let ask = |value: Option<u32>| {
            kept_once(&cell, &failed, 0, || {
                makes.set(makes.get() + 1);
                value
            })
            .copied()
        };
        assert_eq!(ask(None), None);
        assert_eq!(ask(Some(1)), None);
        assert_eq!(makes.get(), 1);
    }

    #[test]
    fn an_unfilled_placed_copy_is_never_stored() {
        let did = std::cell::RefCell::new(Vec::new());
        let make = |made: Option<&'static str>| {
            did.borrow_mut().push("zeroed asked for");
            made
        };
        let let_go = |copy: &'static str| did.borrow_mut().push(copy);
        let stored = in_place_of_unfilled("placed", true, || make(Some("zeroed")), let_go);
        assert_eq!(stored, Some("zeroed"));
        assert_eq!(*did.borrow(), ["placed", "zeroed asked for"]);
        did.borrow_mut().clear();
        let stored = in_place_of_unfilled("placed", true, || make(None), let_go);
        assert_eq!(stored, None, "no committed buffer: no copy, not the placed one");
        assert_eq!(*did.borrow(), ["placed", "zeroed asked for"]);
    }

    #[test]
    fn the_unfilled_tail_is_the_buffer_past_the_upload() {
        assert_eq!(unfilled_tail(1 << 16, 1024), (1 << 16) - 1024);
        assert_eq!(unfilled_tail(3 << 16, (2 << 16) + 1), (1 << 16) - 1);
        assert_eq!(unfilled_tail(1 << 16, 1 << 16), 0);
        assert_eq!(unfilled_tail(1 << 16, (1 << 16) + 1), 0);
    }

    #[test]
    fn an_unfilled_zeroed_copy_is_kept_and_nothing_else_is_made() {
        let did = std::cell::RefCell::new(Vec::new());
        let make = || {
            did.borrow_mut().push("zeroed asked for");
            None
        };
        let let_go = |copy: &'static str| did.borrow_mut().push(copy);
        let stored = in_place_of_unfilled("committed", false, make, let_go);
        assert_eq!(stored, Some("committed"));
        assert!(did.borrow().is_empty(), "nothing let go, nothing made: {:?}", did.borrow());
    }

    #[test]
    fn an_uploaded_copy_is_placed_and_committed_only_past_the_largest_piece() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{D3D12CreateDevice, ID3D12Device};
        let mut device: Option<ID3D12Device> = None;
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.is_err() {
            eprintln!("no D3D12 device: skipped");
            return;
        }
        let device = device.expect("a device");
        for size in [1u64 << 16, 3 << 16, 32 << 20] {
            let mut committed = false;
            let buffer = uploaded_buffer(&device, size, false, || {
                committed = true;
                None
            });
            let (buffer, made_zeroed) = buffer.expect("a placed copy");
            assert!(!committed, "a copy of {size} bytes is placed, not committed");
            assert!(!made_zeroed, "a piece is not made zeroed");
            assert_eq!(unsafe { buffer.GetDesc() }.Width, size);
            let mut committed = false;
            let none = uploaded_buffer(&device, size, true, || {
                committed = true;
                None
            });
            assert!(committed && none.is_none(), "a copy of {size} bytes that must be zeroed is the committed one");
        }
        let mut committed = false;
        let none = uploaded_buffer(&device, (32 << 20) + (1 << 16), false, || {
            committed = true;
            None
        });
        assert!(committed && none.is_none(), "past the largest piece the copy is the committed one");
    }

    #[test]
    fn snapshot_pool_caps_at_kept_and_rejects_oversized_single_buffers() {
        let _drain = std::mem::take(&mut *POOL.lock().unwrap_or_else(|e| e.into_inner()));
        give_back(Vec::with_capacity(SNAPSHOT_POOL_KEPT + 4096));
        assert!(POOL.lock().unwrap_or_else(|e| e.into_inner()).is_empty());

        for _ in 0..3 {
            give_back(Vec::with_capacity(30 << 20));
        }
        {
            let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
            let total: usize = pool.iter().map(Vec::capacity).sum();
            assert!(total <= SNAPSHOT_POOL_KEPT, "total {total} exceeded {SNAPSHOT_POOL_KEPT}");
            assert_eq!(pool.len(), 2);
        }

        let reused = pooled(20 << 20);
        assert!(reused.capacity() >= (20 << 20));
        assert_eq!(POOL.lock().unwrap_or_else(|e| e.into_inner()).len(), 1);
        drop(reused);
        let _drain = std::mem::take(&mut *POOL.lock().unwrap_or_else(|e| e.into_inner()));
    }

    #[test]
    fn windows_are_counted_once_and_by_what_keeps_them() {
        const MIB: u64 = 1 << 20;
        let windows = [
            (0x1000, 4 * MIB, 1, 1),
            (0x2000, 4 * MIB, 2, 1),
            (0x3000, 8 * MIB, 1, 2),
            (0x4000, 4 * MIB, 3, 5),
            (0x1000, 4 * MIB, 1, 1),
        ];
        assert_eq!(windows_held(windows.into_iter()), [4, 20 * MIB, 2, 8 * MIB, 2, 12 * MIB]);
        assert_eq!(windows_held(std::iter::empty()), [0; 6]);
    }

    #[test]
    fn asks_in_one_window_share_its_key() {
        let first = window_of(0x4000_1000, 0x4000_1001, WINDOW);
        assert_eq!(first, (0x4000_0000, WINDOW));
        assert_eq!(window_of(0x403f_ff00, 0x4040_0000, WINDOW), first);
        assert_eq!(window_of(0x403f_ff00, 0x4040_0001, WINDOW), (0x4000_0000, 2 * WINDOW));
    }

    #[test]
    fn changed_runs_matches_scalar_across_edge_cases_and_fuzz() {
        for len in [0usize, 1, 7, 8, 15, 31, 32, 33, 63, 64, 65, 95, 96, 128, 257] {
            let a = vec![0x5Au8; len];
            let b = vec![0x5Au8; len];
            assert_eq!(changed_runs(&a, &b), changed_runs_scalar(&a, &b));

            let c = vec![0xA5u8; len];
            assert_eq!(changed_runs(&a, &c), changed_runs_scalar(&a, &c));
        }

        let base = vec![0x11u8; 104];
        for start in 0..32 {
            let a = &base[start..start + 72];
            for pos in 0..72 {
                let mut b = a.to_vec();
                b[pos] ^= 0xFF;
                assert_eq!(changed_runs(a, &b), changed_runs_scalar(a, &b));
                assert_eq!(changed_runs(a, &b), vec![(pos, 1)]);
            }
        }

        let short = vec![1u8; 40];
        let long = vec![2u8; 96];
        assert_eq!(changed_runs(&short, &long), changed_runs_scalar(&short, &long));
        assert_eq!(changed_runs(&long, &short), changed_runs_scalar(&long, &short));

        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for case in 0..64 {
            let len = 4096 - (case % 33);
            let mut a = vec![0u8; len];
            for byte in &mut a {
                *byte = (next() & 0xFF) as u8;
            }
            let mut b = a.clone();
            match case % 4 {
                0 => {
                    for _ in 0..12 {
                        let off = (next() as usize) % len;
                        let run = 1 + ((next() as usize) % 64).min(len - off - 1);
                        for j in off..off + run {
                            b[j] ^= 1;
                        }
                    }
                }
                1 => {
                    for j in (0..len).step_by(4) {
                        b[j] ^= 0x0F;
                        if j + 1 < len {
                            b[j + 1] ^= 0xF0;
                        }
                    }
                }
                2 => {
                    let off = 17 + (case % 31);
                    let end = (len - 19).max(off);
                    for j in off..end {
                        b[j] = b[j].wrapping_add(1);
                    }
                }
                _ => {
                }
            }
            assert_eq!(changed_runs(&a, &b), changed_runs_scalar(&a, &b));
        }
    }

    fn first_diff_ref(a: &[u8], b: &[u8]) -> Option<usize> {
        let n = a.len().min(b.len());
        (0..n).find(|&i| a[i] != b[i])
    }

    fn last_diff_ref(a: &[u8], b: &[u8]) -> Option<usize> {
        let n = a.len().min(b.len());
        (0..n).rev().find(|&i| a[i] != b[i])
    }

    fn check_simd_engines(a: &[u8], b: &[u8]) {
        let (f, l) = (first_diff_ref(a, b), last_diff_ref(a, b));
        assert_eq!(first_difference(a, b), f);
        assert_eq!(last_difference(a, b), l);
        assert_eq!(changed_runs(a, b), changed_runs_scalar(a, b));
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx2") {
                unsafe {
                    assert_eq!(first_difference_avx2(a, b), f);
                    assert_eq!(last_difference_avx2(a, b), l);
                    assert_eq!(changed_runs_avx2(a, b), changed_runs_scalar(a, b));
                }
            }
            if std::arch::is_x86_feature_detected!("avx512f") && std::arch::is_x86_feature_detected!("avx512bw") {
                unsafe {
                    assert_eq!(first_difference_avx512(a, b), f);
                    assert_eq!(last_difference_avx512(a, b), l);
                    assert_eq!(changed_runs_avx512(a, b), changed_runs_scalar(a, b));
                }
            }
        }
    }

    #[test]
    fn simd_compare_and_diff_match_scalar_reference() {
        for len in [0usize, 1, 7, 8, 15, 31, 32, 33, 63, 64, 65, 95, 96, 127, 128, 129, 255, 257] {
            let a: Vec<u8> = (0..len).map(|i| (i * 7 + 3) as u8).collect();
            let mut b = a.clone();
            check_simd_engines(&a, &b);
            b = vec![0x5A; len];
            check_simd_engines(&a, &b);
            if len > 0 {
                for pos in [0usize, len / 2, len - 1] {
                    let mut c = a.clone();
                    c[pos] ^= 0xFF;
                    check_simd_engines(&a, &c);
                }
            }
        }
        let base: Vec<u8> = (0..300).map(|i| (i * 13 + 5) as u8).collect();
        for start in 0..64 {
            let a = &base[start..start + 180];
            for pos in [0usize, 1, 31, 32, 63, 64, 65, 127, 179] {
                let mut b = a.to_vec();
                b[pos] ^= 0xA5;
                check_simd_engines(a, &b);
                let mut c = a.to_vec();
                c[pos] = c[pos].wrapping_add(1);
                check_simd_engines(a, &c);
            }
            check_simd_engines(a, a);
        }
        let short = vec![1u8; 40];
        let long: Vec<u8> = (0..96).map(|i| (i % 3) as u8).collect();
        check_simd_engines(&short, &long);
        check_simd_engines(&long, &short);

        let mut seed: u64 = 0xD1B5_4A32_D192_ED03;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for case in 0..64 {
            let len = 4096 - (case % 67);
            let a: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            let mut b = a.clone();
            match case % 4 {
                0 => {
                    for _ in 0..10 {
                        let off = (next() as usize) % len;
                        let run = ((next() as usize) % 80 + 1).min(len - off);
                        for byte in &mut b[off..off + run] {
                            *byte ^= 1;
                        }
                    }
                }
                1 => {
                    for j in (0..len).step_by(4) {
                        b[j] ^= 0x0F;
                    }
                }
                2 => {
                    let off = (next() as usize) % (len - 100);
                    for byte in &mut b[off..off + 90] {
                        *byte = byte.wrapping_add(1);
                    }
                }
                _ => {}
            }
            check_simd_engines(&a, &b);
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn changed_runs_sse2_matches_scalar_across_edge_cases_and_fuzz() {
        let sse2 = |a: &[u8], b: &[u8]| unsafe { changed_runs_sse2(a, b) };

        for len in [0usize, 1, 7, 8, 15, 16, 17, 31, 32, 33, 47, 48, 49, 63, 64, 65, 257] {
            let a = vec![0x5Au8; len];
            let b = vec![0x5Au8; len];
            assert_eq!(sse2(&a, &b), changed_runs_scalar(&a, &b));

            let c = vec![0xA5u8; len];
            assert_eq!(sse2(&a, &c), changed_runs_scalar(&a, &c));
        }

        let base = vec![0x11u8; 104];
        for start in 0..32 {
            for len in [15usize, 16, 17, 23, 31, 32, 33, 72] {
                let a = &base[start..start + len];
                for pos in 0..len {
                    let mut b = a.to_vec();
                    b[pos] ^= 0xFF;
                    assert_eq!(sse2(a, &b), changed_runs_scalar(a, &b));
                    assert_eq!(sse2(a, &b), vec![(pos, 1)]);
                }
            }
        }

        for tail in 1..16usize {
            let len = 64 + tail;
            let a = vec![0x33u8; len];
            let mut b = a.clone();
            for j in 64..len {
                b[j] ^= 0x55;
            }
            assert_eq!(sse2(&a, &b), changed_runs_scalar(&a, &b));
            assert_eq!(sse2(&a, &b), vec![(64, tail)]);
        }

        for (short_len, long_len) in [(0usize, 32usize), (15, 32), (16, 48), (29, 96)] {
            let short = vec![1u8; short_len];
            let long = vec![2u8; long_len];
            assert_eq!(sse2(&short, &long), changed_runs_scalar(&short, &long));
            assert_eq!(sse2(&long, &short), changed_runs_scalar(&long, &short));
        }

        let mut seed: u64 = 0x517C_C1B7_2722_0A95;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for case in 0..64 {
            let len = 4096 - (case % 33);
            let mut a = vec![0u8; len];
            for byte in &mut a {
                *byte = (next() & 0xFF) as u8;
            }
            let mut b = a.clone();
            match case % 4 {
                0 => {
                    for _ in 0..12 {
                        let off = (next() as usize) % len;
                        let run = 1 + ((next() as usize) % 64).min(len - off - 1);
                        for j in off..off + run {
                            b[j] ^= 1;
                        }
                    }
                }
                1 => {
                    let step = if case % 8 == 1 { 2 } else { 4 };
                    for j in (0..len).step_by(step) {
                        b[j] ^= 0x0F;
                        if step == 4 && j + 1 < len {
                            b[j + 1] ^= 0xF0;
                        }
                    }
                }
                2 => {
                    let off = 13 + (case % 29);
                    let end = (len - 17).max(off);
                    for j in off..end {
                        b[j] = b[j].wrapping_add(1);
                    }
                }
                _ => {
                }
            }
            assert_eq!(sse2(&a, &b), changed_runs_scalar(&a, &b));
        }
    }

    #[test]
    fn merge_scratch_reuses_buffer_without_zero_fill() {
        let mut title = vec![0xAB; 32];
        let slice = title_scratch(&mut title, 16, true);
        assert_eq!(slice.len(), 16);
        assert!(slice.iter().all(|&b| b == 0xAB), "reused bytes are left as they were");
        let slice = title_scratch(&mut title, 48, true);
        assert_eq!(slice.len(), 48);
        assert!(slice[..32].iter().all(|&b| b == 0xAB));
        assert!(slice[32..].iter().all(|&b| b == 0), "growth initializes the tail");
        let slice = title_scratch(&mut title, 8, true);
        assert_eq!(slice.len(), 8);
        let mut zeroed = vec![0xCD; 16];
        let slice = title_scratch(&mut zeroed, 8, false);
        assert!(slice.iter().all(|&b| b == 0), "without reuse the whole stretch is cleared");
    }

    #[test]
    fn card_ceilings_scale_only_up_with_the_budget() {
        const GIB: u64 = 1 << 30;
        assert_eq!(card_most_for(Some("auto"), None), CARD_MOST);
        assert_eq!(card_most_for(Some("auto"), Some(2 * GIB)), CARD_MOST);
        assert_eq!(card_most_for(Some("auto"), Some(4 * GIB)), CARD_MOST);
        assert_eq!(card_most_for(Some("auto"), Some(16 * GIB)), 4 * GIB);
        assert_eq!(window_mapped_most_for(None), WINDOW_MAPPED_MOST);
        assert_eq!(window_mapped_most_for(Some(6 * GIB)), WINDOW_MAPPED_MOST);
        assert_eq!(window_mapped_most_for(Some(8 * GIB)), WINDOW_MAPPED_MOST);
        assert_eq!(window_mapped_most_for(Some(16 * GIB)), 8 * GIB);
    }

    #[test]
    fn whole_due_admits_frame_zero_and_rejects_stale_or_duplicate_frames() {
        let whole_at = AtomicU64::new(0);
        let frames = [0u64, 0, 11, 10, 11, 12];
        let admitted: Vec<bool> = frames.iter().map(|&f| advance_whole_stamp(&whole_at, f)).collect();
        assert_eq!(admitted, vec![true, false, true, false, false, true]);
        assert_eq!(whole_at.load(Ordering::Relaxed), 13);

        assert!(advance_whole_stamp(&whole_at, u64::MAX - 2));
        assert_eq!(whole_at.load(Ordering::Relaxed), u64::MAX - 1);
        assert!(advance_whole_stamp(&whole_at, u64::MAX - 1));
        assert_eq!(whole_at.load(Ordering::Relaxed), u64::MAX);
        assert!(!advance_whole_stamp(&whole_at, u64::MAX));
        assert!(!advance_whole_stamp(&whole_at, 0));

        let whole_at = AtomicU64::new(0);
        assert!(advance_whole_stamp(&whole_at, u64::MAX));
        assert!(!advance_whole_stamp(&whole_at, u64::MAX - 1));
        assert!(!advance_whole_stamp(&whole_at, u64::MAX));
    }
}

#[cfg(test)]
mod window_reach_tests {
    use super::window_reach;
    use crate::regions::{take, touches_taken, untake};

    fn reaches_taken(address: u64, end: u64, window_end: u64, unsized_ask: bool) -> bool {
        let (at, bytes) = window_reach(address, end, window_end, unsized_ask);
        touches_taken(at as usize, bytes as usize)
    }

    #[test]
    fn a_sized_ask_reads_its_own_range() {
        assert_eq!(window_reach(0x1000, 0x1800, 0x40_0000, false), (0x1000, 0x800));
    }

    #[test]
    fn an_unsized_ask_reads_to_the_window_end() {
        assert_eq!(window_reach(0x1000, 0x1001, 0x40_0000, true), (0x1000, 0x40_0000 - 0x1000));
    }

    #[test]
    fn an_empty_ask_still_reads_a_byte() {
        assert_eq!(window_reach(0x1000, 0x1000, 0x40_0000, false), (0x1000, 1));
    }

    #[test]
    fn a_view_beside_a_taken_buffer_does_not_reach_it() {
        const BASE: u64 = 0x7e00_0000_0000;
        let (window, window_end) = (BASE + 0x15cc0_0000, BASE + 0x15cc0_0000 + 0x40_0000);
        let taken = BASE + 0x15cc2_b980;
        assert!(take(taken as usize, 0x158));
        assert!(touches_taken(window as usize, (window_end - window) as usize));
        let view = BASE + 0x15cc2_d5d0;
        assert!(!reaches_taken(view, view + 2048, window_end, false));
        assert!(reaches_taken(taken + 0x100, taken + 0x200, window_end, false));
        assert!(reaches_taken(taken - 0x40, taken - 0x3f, window_end, true));
        assert!(!reaches_taken(view, view + 1, window_end, true));
        assert!(untake(taken as usize));
    }

    #[test]
    fn a_sized_ask_into_a_buffer_taken_later_reaches_it() {
        const BASE: u64 = 0x7e00_0100_0000;
        let window_end = BASE + 0x40_0000;
        let ask = BASE + 0x1000;
        assert!(!reaches_taken(ask, ask + 0x200, window_end, false));
        let taken = ask + 0x100;
        assert!(take(taken as usize, 0x100));
        assert!(reaches_taken(ask, ask + 0x200, window_end, false));
        assert!(!reaches_taken(ask, ask + 0x100, window_end, false));
        assert!(untake(taken as usize));
    }
}

#[cfg(test)]
mod grid_start_tests {
    use super::{LEAD, grid_start};

    const LINE: u64 = 1 << 16;

    fn on_grid(offset: u64, element: u64, from: u64) -> bool {
        let at = LEAD + offset;
        from != LEAD && from % LINE == 0 && from <= at && (at - from) % element == 0
    }

    #[test]
    fn first_line_views_get_a_buffer_from_below_the_copy() {
        for offset in [30_032, 8_656] {
            let from = grid_start(offset, 12, LEAD).expect("a line below the copy");
            assert!(from < LEAD, "offset {offset}: from {from:#x}");
            assert!(on_grid(offset, 12, from), "offset {offset}");
        }
    }

    #[test]
    fn without_a_lead_first_line_views_have_none() {
        assert_eq!(grid_start(30_032, 12, 0), None);
        assert_eq!(grid_start(8_656, 12, 0), None);
    }

    #[test]
    fn later_views_keep_their_line_above() {
        let four_past = 3 * LINE + 4 * 12 + 4 - (3 * LINE) % 12;
        let from = grid_start(four_past, 12, LEAD).unwrap();
        assert!(from > LEAD && on_grid(four_past, 12, from));
        assert_eq!(grid_start(four_past, 12, 0).map(|f| f + LEAD), Some(from));
    }

    #[test]
    fn every_dword_in_the_first_lines_is_reached() {
        for offset in (0..2 * LINE).step_by(4) {
            if offset % 12 == 0 {
                continue;
            }
            let from = grid_start(offset, 12, LEAD).unwrap_or_else(|| panic!("offset {offset}"));
            assert!(on_grid(offset, 12, from), "offset {offset}");
        }
    }

    #[test]
    fn no_element_no_grid() {
        assert_eq!(grid_start(100, 0, LEAD), None);
    }
}

#[cfg(test)]
mod bufobj_diff_tests {
    use super::{
        BUFOBJ_DIFF_BLOCK, BUFOBJ_DIFF_MAX, BUFOBJ_MAX_SPANS, BUFOBJ_SCRATCH_KEEP, DiffScratch,
        ScratchGuard, bufobj_dirty_spans, bufobj_dirty_spans_blocks, bufobj_dirty_spans_scan, take_stored,
        try_reserve_mirror_in,
    };
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    #[test]
    fn shared_diff_scratch_bounds_retention_across_many_threads() {
        let shared = Arc::new(Mutex::new(DiffScratch::new()));
        let sizes = [
            4 << 10,
            256 << 10,
            2 << 20,
            BUFOBJ_DIFF_MAX as usize,
            512 << 10,
            4 << 20,
        ];
        let mut handles = Vec::new();
        for tid in 0..16usize {
            let shared = shared.clone();
            handles.push(std::thread::spawn(move || {
                for round in 0..4usize {
                    let len = sizes[(tid + round) % sizes.len()];
                    let prev = vec![(tid ^ round) as u8; len];
                    let mut scratch = shared.lock().unwrap();
                    {
                        let guard = ScratchGuard(&mut scratch);
                        let DiffScratch { cur, spans } = &mut *guard.0;
                        cur.resize(len, 0);
                        cur.copy_from_slice(&prev);
                        match round % 3 {
                            0 => {
                                bufobj_dirty_spans(&prev, cur, spans);
                                assert!(spans.is_empty());
                            }
                            1 => {
                                cur[len - 1] ^= 0xFF;
                                bufobj_dirty_spans(&prev, cur, spans);
                                assert_eq!(spans.len(), 1);
                            }
                            _ => {
                                for i in 0..BUFOBJ_MAX_SPANS + 8 {
                                    let idx = (i * 512).min(len - 1);
                                    cur[idx] ^= 0x5A;
                                }
                                bufobj_dirty_spans(&prev, cur, spans);
                            }
                        }
                    }
                    assert!(
                        scratch.cur.capacity() <= BUFOBJ_SCRATCH_KEEP,
                        "retained scratch {} exceeded cap {}",
                        scratch.cur.capacity(),
                        BUFOBJ_SCRATCH_KEEP
                    );
                    assert!(scratch.spans.capacity() <= BUFOBJ_MAX_SPANS * 2);
                }
            }));
        }
        for h in handles {
            h.join().expect("worker thread panicked");
        }
        let scratch = shared.lock().unwrap();
        assert!(scratch.cur.is_empty());
        assert!(scratch.cur.capacity() <= BUFOBJ_SCRATCH_KEEP);
        assert!(scratch.spans.is_empty());
        assert!(scratch.spans.capacity() <= BUFOBJ_MAX_SPANS * 2);
    }

    #[test]
    fn mirror_budget_is_enforced_and_released() {
        let used = AtomicU64::new(0);
        let budget = 1024;
        assert!(try_reserve_mirror_in(&used, budget, 600));
        assert_eq!(used.load(Ordering::Relaxed), 600);
        assert!(!try_reserve_mirror_in(&used, budget, 425));
        assert_eq!(used.load(Ordering::Relaxed), 600);
        assert!(try_reserve_mirror_in(&used, budget, 424));
        assert_eq!(used.load(Ordering::Relaxed), 1024);
        assert!(!try_reserve_mirror_in(&used, budget, 1));
        assert!(!try_reserve_mirror_in(&used, budget, u64::MAX));
        used.fetch_sub(600, Ordering::Relaxed);
        assert!(try_reserve_mirror_in(&used, budget, 512));
        assert_eq!(used.load(Ordering::Relaxed), 936);
    }

    fn apply_spans(dst: &mut [u8], src: &[u8], spans: &[(usize, usize)]) {
        for &(a, b) in spans {
            dst[a..b].copy_from_slice(&src[a..b]);
        }
    }

    #[test]
    fn unchanged_buffer_produces_zero_spans() {
        let buf: Vec<u8> = (0..8192u32).map(|i| (i * 31) as u8).collect();
        let mut spans = Vec::new();
        bufobj_dirty_spans(&buf, &buf, &mut spans);
        assert!(spans.is_empty());
    }

    #[test]
    fn single_tail_modification_uploads_only_that_block() {
        let prev = vec![0xAAu8; 4096];
        let mut cur = prev.clone();
        cur[3000] = 0x55;
        let mut spans = Vec::new();
        bufobj_dirty_spans(&prev, &cur, &mut spans);
        assert_eq!(spans, vec![(2816, 3072)]);
        let mut rebuilt = prev;
        apply_spans(&mut rebuilt, &cur, &spans);
        assert_eq!(rebuilt, cur);
    }

    #[test]
    fn adjacent_and_close_blocks_coalesce_while_distant_stay_separate() {
        let prev = vec![0u8; 8192];
        let mut cur = prev.clone();
        cur[10] = 1;
        cur[520] = 2;
        cur[4096] = 3;
        let mut spans = Vec::new();
        bufobj_dirty_spans(&prev, &cur, &mut spans);
        assert_eq!(spans, vec![(0, 768), (4096, 4352)]);
        let mut rebuilt = prev;
        apply_spans(&mut rebuilt, &cur, &spans);
        assert_eq!(rebuilt, cur);
    }

    #[test]
    fn many_scattered_writes_collapse_to_single_covering_span() {
        let len = (BUFOBJ_MAX_SPANS + 10) * 4 * BUFOBJ_DIFF_BLOCK;
        let prev = vec![0u8; len];
        let mut cur = prev.clone();
        for i in 0..BUFOBJ_MAX_SPANS + 5 {
            cur[512 + i * 4 * BUFOBJ_DIFF_BLOCK] = (i + 1) as u8;
        }
        let mut spans = Vec::new();
        bufobj_dirty_spans(&prev, &cur, &mut spans);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].0, 512);
        let mut rebuilt = prev;
        apply_spans(&mut rebuilt, &cur, &spans);
        assert_eq!(rebuilt, cur);
    }

    #[test]
    fn scan_skips_unchanged_ranges_with_identical_spans() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for case in 0..256 {
            let len = [0usize, 1, 255, 256, 257, 511, 512, 4096, 8192][case % 9];
            let prev: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            let mut cur = prev.clone();
            let mutations = (next() % 12) as usize;
            for _ in 0..mutations {
                if len == 0 {
                    break;
                }
                let at = (next() as usize) % len;
                let n = (1 + (next() as usize) % 300).min(len - at);
                for byte in &mut cur[at..at + n] {
                    *byte ^= (next() as u8) | 1;
                }
            }
            let mut blocks = Vec::new();
            let mut scan = Vec::new();
            bufobj_dirty_spans_blocks(&prev, &cur, &mut blocks);
            bufobj_dirty_spans_scan(&prev, &cur, &mut scan);
            assert_eq!(blocks, scan, "case {case} len {len}");
        }
    }

    #[test]
    fn randomized_diff_reconstructs_exact_bytes() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut spans = Vec::new();
        for case in 0..200 {
            let len = 256 + (next() % 16384) as usize;
            let prev: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            let mut cur = prev.clone();
            let mutations = (next() % 40) as usize;
            for _ in 0..mutations {
                let at = (next() as usize) % len;
                let n = (1 + (next() as usize) % 512).min(len - at);
                for b in &mut cur[at..at + n] {
                    *b ^= (next() as u8) | 1;
                }
            }
            bufobj_dirty_spans(&prev, &cur, &mut spans);
            assert!(spans.len() <= BUFOBJ_MAX_SPANS, "case {case}");
            for w in spans.windows(2) {
                assert!(w[0].1 < w[1].0, "spans must be strictly disjoint and sorted: {spans:?}");
            }
            let mut rebuilt = prev;
            apply_spans(&mut rebuilt, &cur, &spans);
            assert_eq!(rebuilt, cur, "reconstructed bytes mismatch on case {case}");
        }
    }

    #[test]
    fn a_reference_keeps_its_bytes_where_the_store_failed() {
        let now: Vec<u8> = (0..32).map(|i| 100 + i).collect();
        let mut held = vec![0u8; 32];
        take_stored(&mut held, &now, 0, &[(4, 4), (20, 2)]);
        for (i, &b) in held.iter().enumerate() {
            let failed = (4..8).contains(&i) || (20..22).contains(&i);
            assert_eq!(b, if failed { 0 } else { now[i] }, "byte {i}");
        }
        let mut held = vec![0u8; 10];
        take_stored(&mut held, &now[6..16], 6, &[(4, 4), (14, 8)]);
        assert_eq!(held, [0, 0, 108, 109, 110, 111, 112, 113, 0, 0]);
        let mut held = vec![0u8; 32];
        take_stored(&mut held, &now, 0, &[]);
        assert_eq!(held, now);
    }

    #[test]
    fn a_store_into_memory_not_there_is_reported() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let bytes = [7u8; 64];
        unsafe {
            let region = VirtualAlloc(std::ptr::null(), 0x2000, MEM_RESERVE, PAGE_READWRITE);
            assert!(!region.is_null());
            assert!(!VirtualAlloc(region, 0x1000, MEM_COMMIT, PAGE_READWRITE).is_null());
            let at = region.cast::<u8>();
            assert!(crate::host::write_mapped(at, bytes.as_ptr(), 64));
            assert_eq!(std::slice::from_raw_parts(at, 64), &bytes);
            assert_eq!(std::slice::from_raw_parts(at.add(0x1000 - 32), 32), &[0u8; 32]);
            assert!(!crate::host::write_mapped(at.add(0x1000 - 32), bytes.as_ptr(), 64));
            assert_eq!(std::slice::from_raw_parts(at.add(0x1000 - 32), 32), &bytes[..32]);
            assert!(!crate::host::write_mapped(at.add(0x1000), bytes.as_ptr(), 64));
            assert_ne!(VirtualFree(region, 0, MEM_RELEASE), 0);
        }
    }
}

#[cfg(test)]
mod diagnostics_counter_tests {
    use super::{
        BACK_CLASS, CARD_STATS, MAPPED_READ, MERGED, count_back_class, count_card_stat, count_merge_settle,
        count_merged, mapped_read,
    };
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    #[test]
    fn copy_and_compare_counters_are_counted_only_in_diagnostics_builds() {
        let mapped = MAPPED_READ[2].load(Relaxed);
        let back = BACK_CLASS[0].load(Relaxed);
        let merged = MERGED[0].load(Relaxed);
        let card = CARD_STATS[0].load(Relaxed);
        mapped_read(2, 123);
        count_back_class(0, 456);
        count_merged(0, 7);
        count_card_stat(0, 89);
        let settle = AtomicU64::new(0);
        count_merge_settle(&settle);
        #[cfg(feature = "diagnostics")]
        {
            assert_eq!(MAPPED_READ[2].load(Relaxed), mapped + 123);
            assert_eq!(BACK_CLASS[0].load(Relaxed), back + 456);
            assert_eq!(MERGED[0].load(Relaxed), merged + 7);
            assert_eq!(CARD_STATS[0].load(Relaxed), card + 89);
            assert_eq!(settle.load(Relaxed), 1);
        }
        #[cfg(not(feature = "diagnostics"))]
        {
            assert_eq!(MAPPED_READ[2].load(Relaxed), mapped);
            assert_eq!(BACK_CLASS[0].load(Relaxed), back);
            assert_eq!(MERGED[0].load(Relaxed), merged);
            assert_eq!(CARD_STATS[0].load(Relaxed), card);
            assert_eq!(settle.load(Relaxed), 0);
        }
    }
}

#[cfg(test)]
mod carded_tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex, RwLock, Weak};
    use std::thread;

    use super::{card_dirty_from, note_carded_in};

    #[derive(Default)]
    struct MockCard {
        dirty: Mutex<Vec<(usize, usize)>>,
    }

    fn take_mock_dirty(card: &MockCard) -> Vec<(usize, usize)> {
        std::mem::take(&mut *card.dirty.lock().unwrap())
    }

    #[test]
    fn note_carded_and_card_dirty_prune_dropped_losers_and_coalesce_ranges() {
        let carded: Mutex<Vec<Weak<MockCard>>> = Mutex::new(Vec::new());
        let loser = Arc::new(MockCard::default());
        note_carded_in(&carded, &loser);
        drop(loser);

        let winner = Arc::new(MockCard::default());
        note_carded_in(&carded, &winner);
        assert_eq!(carded.lock().unwrap().len(), 1);

        winner.dirty.lock().unwrap().extend([(64, 128), (0, 64), (256, 512)]);
        let dirty = card_dirty_from(&carded, take_mock_dirty);
        assert_eq!(dirty.len(), 1);
        assert!(Arc::ptr_eq(&dirty[0].0, &winner));
        assert_eq!(dirty[0].1, vec![(0, 128), (256, 512)]);

        drop(dirty);
        drop(winner);
        assert!(card_dirty_from(&carded, take_mock_dirty).is_empty());
        assert!(carded.lock().unwrap().is_empty());
    }

    #[test]
    fn carded_registration_is_visible_as_soon_as_shadow_is_published() {
        let carded: Arc<Mutex<Vec<Weak<MockCard>>>> = Arc::new(Mutex::new(Vec::new()));
        let table: Arc<RwLock<BTreeMap<u64, Option<Arc<MockCard>>>>> =
            Arc::new(RwLock::new((0..64u64).map(|i| (0x1000 * (i + 1), None)).collect()));

        let carded_writer = Arc::clone(&carded);
        let table_writer = Arc::clone(&table);
        let writer = thread::spawn(move || {
            for i in 0..64u64 {
                let key = 0x1000 * (i + 1);
                let copy = Arc::new(MockCard::default());
                note_carded_in(&carded_writer, &copy);
                let mut map = table_writer.write().unwrap();
                *map.get_mut(&key).unwrap() = Some(Arc::clone(&copy));
                drop(map);
                thread::yield_now();
            }
        });

        for i in 0..64u64 {
            let key = 0x1000 * (i + 1);
            let seen = loop {
                let map = table.read().unwrap();
                if let Some(shadow) = map.get(&key).and_then(Option::clone) {
                    break shadow;
                }
                drop(map);
                thread::yield_now();
            };
            seen.dirty.lock().unwrap().push((i as usize * 16, i as usize * 16 + 16));
            let flushed = card_dirty_from(&carded, take_mock_dirty);
            assert!(
                flushed.iter().any(|(s, r)| Arc::ptr_eq(s, &seen) && r == &vec![(i as usize * 16, i as usize * 16 + 16)]),
                "published carded copy #{i} was missing from card_dirty sweep"
            );
        }

        writer.join().expect("writer completed");
    }
}

#[cfg(test)]
mod retire_tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, RwLock};

    use super::{Entry, insert_entry, unregister_from};

    struct TrackDrop(Arc<AtomicBool>);

    impl Drop for TrackDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn test_entry(end: u64, shadow: Option<TrackDrop>) -> Entry<TrackDrop> {
        Entry { end, shadow, taken: false, upload: false, object: None }
    }

    #[test]
    fn unregister_retires_shadow_after_releasing_buffers_lock() {
        let dropped = Arc::new(AtomicBool::new(false));
        let table = RwLock::new(BTreeMap::from([(
            (0x1000, 0x2000),
            test_entry(0x1400, Some(TrackDrop(Arc::clone(&dropped)))),
        )]));

        let mut changed_range = None;
        let mut retired = None;
        unregister_from(
            || table.write().unwrap(),
            0x2000,
            0x1000,
            |start, end| {
                assert!(
                    table.try_read().is_err(),
                    "stage::changed must still run while BUFFERS write lock is held"
                );
                assert!(!dropped.load(Ordering::SeqCst), "shadow must not drop under BUFFERS write lock");
                changed_range = Some((start, end));
            },
            |shadow| {
                assert!(
                    table.try_write().is_ok(),
                    "BUFFERS write lock must be released before retiring shadow"
                );
                assert!(!dropped.load(Ordering::SeqCst), "shadow must reach retire alive");
                retired = Some(shadow);
            },
        );

        assert_eq!(changed_range, Some((0x1000, 0x1400)));
        assert!(retired.is_some());
        assert!(table.read().unwrap().is_empty());
        assert!(!dropped.load(Ordering::SeqCst));
        drop(retired);
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn insert_entry_collects_replaced_shadow_for_retirement() {
        let dropped = Arc::new(AtomicBool::new(false));
        let mut map = BTreeMap::from([(
            (0x4000, 0x5000),
            test_entry(0x4800, Some(TrackDrop(Arc::clone(&dropped)))),
        )]);
        let mut told = 0x4400;
        let mut stale = Vec::new();

        insert_entry(&mut map, (0x4000, 0x5000), test_entry(0x4400, None), &mut told, &mut stale);

        assert_eq!(told, 0x4800);
        assert_eq!(stale.len(), 1);
        assert!(!dropped.load(Ordering::SeqCst), "replaced shadow must not drop inline under BUFFERS.write()");
        drop(stale);
        assert!(dropped.load(Ordering::SeqCst));
    }
}
