#![cfg_attr(not(feature = "diagnostics"), allow(dead_code))]

use std::collections::BTreeMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}, fence};

#[derive(Clone, Copy)]
enum Count {
    Refreshes,
    Asked,
    RefreshUs,
    Reads,
    Read,
    AllReads,
    AllRead,
    Compares,
    Compared,
    WrittenBack,
    AskUs,
    Why,
    Kept = 16,
    KeptBytes,
    Unbacked,
    UnbackedBytes,
    OnCard,
    OnCardBytes,
    Into,
}

const COUNTS: usize = 23;

#[derive(Clone, Copy)]
pub(crate) enum Why {
    First,
    Written,
    Unwatched,
    BySize,
    Final,
}

const WHYS: usize = 5;
const WHY_WORDS: [&str; WHYS] =
    ["never copied before", "said written", "not watched", "a root view by size", "a final range's one copy"];

struct Region {
    base: usize,
    len: usize,
    kind: u32,
    flags: u64,
    protect: u32,
    counts: [AtomicU64; COUNTS],
}

static REGIONS: RwLock<Vec<Region>> = RwLock::new(Vec::new());
static OUTSIDE: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

const POOL: (u32, u64, u32) = (0x2040_2000, 0x23, 0x2404);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Owner {
    Pool,
    Taken,
}

struct OwnedTable {
    map: BTreeMap<usize, (usize, Owner)>,
    pool_count: usize,
    pool_min: usize,
    pool_max: usize,
    taken_count: usize,
    taken_min: usize,
    taken_max: usize,
}

impl OwnedTable {
    const fn new() -> Self {
        Self {
            map: BTreeMap::new(),
            pool_count: 0,
            pool_min: usize::MAX,
            pool_max: 0,
            taken_count: 0,
            taken_min: usize::MAX,
            taken_max: 0,
        }
    }

    fn insert_taken(&mut self, start: usize, end: usize) -> bool {
        if meeting(&self.map, start, end).next().is_some() {
            return false;
        }
        self.map.insert(start, (end, Owner::Taken));
        self.taken_count += 1;
        self.taken_min = self.taken_min.min(start);
        self.taken_max = self.taken_max.max(end);
        true
    }

    fn remove_taken(&mut self, start: usize) -> Option<usize> {
        let Some(&(end, Owner::Taken)) = self.map.get(&start) else {
            return None;
        };
        self.map.remove(&start);
        self.taken_count -= 1;
        if self.taken_count == 0 {
            self.taken_min = usize::MAX;
            self.taken_max = 0;
        } else {
            if start == self.taken_min {
                self.taken_min = self
                    .map
                    .iter()
                    .find(|(_, v)| v.1 == Owner::Taken)
                    .map_or(usize::MAX, |(&s, _)| s);
            }
            if end == self.taken_max {
                self.taken_max = self
                    .map
                    .iter()
                    .rev()
                    .find(|(_, v)| v.1 == Owner::Taken)
                    .map_or(0, |(_, v)| v.0);
            }
        }
        Some(end)
    }

    fn recompute_bounds(&mut self) {
        self.pool_count = 0;
        self.pool_min = usize::MAX;
        self.pool_max = 0;
        self.taken_count = 0;
        self.taken_min = usize::MAX;
        self.taken_max = 0;
        for (&start, &(end, owner)) in &self.map {
            match owner {
                Owner::Pool => {
                    self.pool_count += 1;
                    self.pool_min = self.pool_min.min(start);
                    self.pool_max = self.pool_max.max(end);
                }
                Owner::Taken => {
                    self.taken_count += 1;
                    self.taken_min = self.taken_min.min(start);
                    self.taken_max = self.taken_max.max(end);
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct OwnedSnapshot {
    pool_count: usize,
    pool_min: usize,
    pool_max: usize,
    taken_count: usize,
    taken_min: usize,
    taken_max: usize,
}

#[repr(align(64))]
struct OwnedFast {
    seq: AtomicU64,
    pool_count: AtomicUsize,
    pool_min: AtomicUsize,
    pool_max: AtomicUsize,
    taken_count: AtomicUsize,
    taken_min: AtomicUsize,
    taken_max: AtomicUsize,
}

impl OwnedFast {
    const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            pool_count: AtomicUsize::new(0),
            pool_min: AtomicUsize::new(usize::MAX),
            pool_max: AtomicUsize::new(0),
            taken_count: AtomicUsize::new(0),
            taken_min: AtomicUsize::new(usize::MAX),
            taken_max: AtomicUsize::new(0),
        }
    }

    fn publish(&self, table: &OwnedTable) {
        let s = self.seq.load(Relaxed);
        debug_assert_eq!(s & 1, 0);
        self.seq.store(s.wrapping_add(1), Relaxed);
        fence(Release);
        self.pool_count.store(table.pool_count, Relaxed);
        self.pool_min.store(table.pool_min, Relaxed);
        self.pool_max.store(table.pool_max, Relaxed);
        self.taken_count.store(table.taken_count, Relaxed);
        self.taken_min.store(table.taken_min, Relaxed);
        self.taken_max.store(table.taken_max, Relaxed);
        self.seq.store(s.wrapping_add(2), Release);
    }

    #[inline]
    fn snapshot(&self) -> Option<OwnedSnapshot> {
        let s1 = self.seq.load(Acquire);
        if s1 & 1 != 0 {
            return None;
        }
        let snap = OwnedSnapshot {
            pool_count: self.pool_count.load(Relaxed),
            pool_min: self.pool_min.load(Relaxed),
            pool_max: self.pool_max.load(Relaxed),
            taken_count: self.taken_count.load(Relaxed),
            taken_min: self.taken_min.load(Relaxed),
            taken_max: self.taken_max.load(Relaxed),
        };
        fence(Acquire);
        if self.seq.load(Acquire) != s1 {
            return None;
        }
        Some(snap)
    }
}

struct OwnedIndex {
    table: RwLock<OwnedTable>,
    fast: OwnedFast,
}

impl OwnedIndex {
    const fn new() -> Self {
        Self {
            table: RwLock::new(OwnedTable::new()),
            fast: OwnedFast::new(),
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, OwnedTable> {
        self.table.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, OwnedTable> {
        self.table.write().unwrap_or_else(|e| e.into_inner())
    }

    fn guard_not_taken(&self, at: usize, len: usize) -> Option<impl Drop + '_> {
        let end = at.checked_add(len)?;
        let owned = self.read();
        if meeting(&owned.map, at, end).any(|r| r.2 == Owner::Taken) {
            return None;
        }
        Some(owned)
    }

    #[inline]
    fn owned(&self, at: usize, len: usize) -> bool {
        let end = at.saturating_add(len.max(1));
        if let Some(snap) = self.fast.snapshot() {
            if snap.pool_count == 1 && snap.pool_min <= at && end <= snap.pool_max {
                return true;
            }
            if snap.taken_count == 1 && snap.taken_min <= at && end <= snap.taken_max {
                return true;
            }
            let maybe_pool = snap.pool_count > 1 && snap.pool_min <= at && end <= snap.pool_max;
            let maybe_taken = snap.taken_count > 1 && snap.taken_min <= at && end <= snap.taken_max;
            if !maybe_pool && !maybe_taken {
                return false;
            }
        }
        self.read().map.range(..=at).next_back().is_some_and(|(_, v)| end <= v.0)
    }

    #[inline]
    fn touches_owned(&self, at: usize, len: usize) -> bool {
        let end = at.saturating_add(len.max(1));
        if let Some(snap) = self.fast.snapshot() {
            if snap.pool_count == 1 && snap.pool_min < end && at < snap.pool_max {
                return true;
            }
            if snap.taken_count == 1 && snap.taken_min < end && at < snap.taken_max {
                return true;
            }
            let maybe_pool = snap.pool_count > 1 && snap.pool_min < end && at < snap.pool_max;
            let maybe_taken = snap.taken_count > 1 && snap.taken_min < end && at < snap.taken_max;
            if !maybe_pool && !maybe_taken {
                return false;
            }
        }
        meeting(&self.read().map, at, end).next().is_some()
    }

    #[inline]
    fn touches_taken(&self, at: usize, len: usize) -> bool {
        let end = at.saturating_add(len.max(1));
        if let Some(snap) = self.fast.snapshot() {
            if snap.taken_count == 0 || !(snap.taken_min < end && at < snap.taken_max) {
                return false;
            }
            if snap.taken_count == 1 {
                return true;
            }
        }
        meeting(&self.read().map, at, end).any(|r| r.2 == Owner::Taken)
    }

    #[inline]
    fn in_taken(&self, at: usize, len: usize) -> bool {
        let end = at.saturating_add(len.max(1));
        if let Some(snap) = self.fast.snapshot() {
            if snap.taken_count == 0 || !(snap.taken_min <= at && end <= snap.taken_max) {
                return false;
            }
            if snap.taken_count == 1 {
                return true;
            }
        }
        self.read()
            .map
            .range(..=at)
            .next_back()
            .is_some_and(|(_, v)| end <= v.0 && v.1 == Owner::Taken)
    }

    fn taken_meeting(&self, at: usize, len: usize) -> Vec<usize> {
        let end = at.saturating_add(len.max(1));
        if let Some(snap) = self.fast.snapshot() {
            if snap.taken_count == 0 || !(snap.taken_min < end && at < snap.taken_max) {
                return Vec::new();
            }
            if snap.taken_count == 1 {
                return vec![snap.taken_min];
            }
        }
        meeting(&self.read().map, at, end)
            .filter(|r| r.2 == Owner::Taken)
            .map(|r| r.0)
            .collect()
    }

    fn pool_ranges(&self) -> Vec<(usize, usize)> {
        if let Some(snap) = self.fast.snapshot() {
            if snap.pool_count == 0 {
                return Vec::new();
            }
            if snap.pool_count == 1 {
                return vec![(snap.pool_min, snap.pool_max)];
            }
        }
        self.read()
            .map
            .iter()
            .filter(|(_, v)| v.1 == Owner::Pool)
            .map(|(&s, v)| (s, v.0))
            .collect()
    }

    #[inline]
    fn pool_range_of(&self, address: usize) -> Option<(usize, usize)> {
        if let Some(snap) = self.fast.snapshot() {
            if snap.pool_count == 0 || !(snap.pool_min <= address && address < snap.pool_max) {
                return None;
            }
            if snap.pool_count == 1 {
                return Some((snap.pool_min, snap.pool_max));
            }
        }
        self.read()
            .map
            .range(..=address)
            .next_back()
            .filter(|(_, v)| v.1 == Owner::Pool && address < v.0)
            .map(|(&s, v)| (s, v.0))
    }
}

static OWNED: OwnedIndex = OwnedIndex::new();
static ANY_TAKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TAKEN_NOW: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static TAKEN_FRAME: std::sync::Mutex<BTreeMap<usize, u64>> = std::sync::Mutex::new(BTreeMap::new());

fn taken_met(at: usize, len: usize) -> String {
    let end = at.saturating_add(len.max(1));
    let owned = owned_map();
    let frames = TAKEN_FRAME.lock().unwrap_or_else(|e| e.into_inner());
    let mut met: Vec<String> = meeting(&owned.map, at, end)
        .filter(|r| r.2 == Owner::Taken)
        .map(|r| match frames.get(&r.0) {
            Some(frame) => format!("{:#x}+{:#x} taken in frame {frame}", r.0, r.1 - r.0),
            None => format!("{:#x}+{:#x}", r.0, r.1 - r.0),
        })
        .collect();
    met.reverse();
    met.join(", ")
}

const SAID_EACH: u64 = 16;

fn owned_map() -> std::sync::RwLockReadGuard<'static, OwnedTable> {
    OWNED.read()
}

fn meeting(map: &BTreeMap<usize, (usize, Owner)>, at: usize, end: usize) -> impl Iterator<Item = (usize, usize, Owner)> + '_ {
    map.range(..end).rev().take_while(move |(_, v)| v.0 > at).map(|(&s, &(e, o))| (s, e, o))
}

const WC_HEAP: (u32, u64, u32) = (0x2000_3000, 0x283, 0x2404);

struct RangeSet<const INLINE: usize> {
    count: AtomicUsize,
    slots: [(AtomicUsize, AtomicUsize); INLINE],
    overflow: RwLock<Vec<(usize, usize)>>,
}

impl<const INLINE: usize> RangeSet<INLINE> {
    const fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            slots: [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; INLINE],
            overflow: RwLock::new(Vec::new()),
        }
    }

    fn add(&self, base: usize, len: usize) -> bool {
        let end = base.saturating_add(len);
        let mut overflow = self.overflow.write().unwrap_or_else(|e| e.into_inner());
        let count = self.count.load(Relaxed);
        let inline = count.min(INLINE);
        for i in 0..inline {
            let b = self.slots[i].0.load(Relaxed);
            let e = self.slots[i].1.load(Relaxed);
            if b <= base && end <= e {
                return false;
            }
        }
        if overflow.iter().any(|&(b, e)| b <= base && end <= e) {
            return false;
        }
        if count < INLINE {
            self.slots[count].0.store(base, Relaxed);
            self.slots[count].1.store(end, Relaxed);
            self.count.store(count + 1, Release);
        } else {
            overflow.push((base, end));
            self.count.store(count + 1, Release);
        }
        true
    }

    #[inline]
    fn contains(&self, at: usize, len: usize) -> bool {
        let count = self.count.load(Acquire);
        if count == 0 {
            return false;
        }
        let end = at.saturating_add(len.max(1));
        let inline = count.min(INLINE);
        for i in 0..inline {
            let b = self.slots[i].0.load(Relaxed);
            let e = self.slots[i].1.load(Relaxed);
            if b <= at && end <= e {
                return true;
            }
        }
        if count <= INLINE {
            return false;
        }
        self.overflow
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|&(b, e)| b <= at && end <= e)
    }

    #[inline]
    fn meets(&self, at: usize, len: usize) -> bool {
        let count = self.count.load(Acquire);
        if count == 0 {
            return false;
        }
        let end = at.saturating_add(len.max(1));
        let inline = count.min(INLINE);
        for i in 0..inline {
            let b = self.slots[i].0.load(Relaxed);
            let e = self.slots[i].1.load(Relaxed);
            if b < end && at < e {
                return true;
            }
        }
        if count <= INLINE {
            return false;
        }
        self.overflow
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|&(b, e)| b < end && at < e)
    }

    #[cfg(feature = "diagnostics")]
    fn parts(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        let count = self.count.load(Acquire);
        if count == 0 || from >= to {
            return Vec::new();
        }
        let mut parts = Vec::new();
        let inline = count.min(INLINE);
        for i in 0..inline {
            let b = self.slots[i].0.load(Relaxed);
            let e = self.slots[i].1.load(Relaxed);
            if b < to && from < e {
                parts.push((from.max(b), to.min(e)));
            }
        }
        if count > INLINE {
            for &(b, e) in self.overflow.read().unwrap_or_else(|e| e.into_inner()).iter() {
                if b < to && from < e {
                    parts.push((from.max(b), to.min(e)));
                }
            }
        }
        parts.sort_unstable();
        parts
    }
}

const HEAP_INLINE: usize = 8;

#[repr(align(64))]
struct RangeSnapshot<const INLINE: usize> {
    seq: AtomicU64,
    count: AtomicUsize,
    slots: [(AtomicUsize, AtomicUsize); INLINE],
}

impl<const INLINE: usize> RangeSnapshot<INLINE> {
    const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            count: AtomicUsize::new(0),
            slots: [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; INLINE],
        }
    }

    fn publish(&self, ranges: Option<&[(usize, usize)]>) {
        let s = self.seq.load(Relaxed);
        debug_assert_eq!(s & 1, 0);
        self.seq.store(s.wrapping_add(1), Relaxed);
        fence(Release);
        match ranges {
            Some(slice) if slice.len() <= INLINE => {
                for (i, &(start, end)) in slice.iter().enumerate() {
                    self.slots[i].0.store(start, Relaxed);
                    self.slots[i].1.store(end, Relaxed);
                }
                self.count.store(slice.len(), Relaxed);
            }
            _ => {
                self.count.store(usize::MAX, Relaxed);
            }
        }
        self.seq.store(s.wrapping_add(2), Release);
    }

    #[inline]
    fn contains_range(&self, at: usize, end: usize, require_at_lt_end: bool) -> Option<bool> {
        let s1 = self.seq.load(Acquire);
        if s1 & 1 != 0 {
            return None;
        }
        let count = self.count.load(Relaxed);
        if count > INLINE {
            return None;
        }
        let mut hit = false;
        for i in 0..count {
            let b = self.slots[i].0.load(Relaxed);
            let e = self.slots[i].1.load(Relaxed);
            if b <= at && end <= e && (!require_at_lt_end || at < e) {
                hit = true;
                break;
            }
        }
        fence(Acquire);
        if self.seq.load(Acquire) != s1 {
            return None;
        }
        Some(hit)
    }

    fn copy_u64(&self) -> Option<Vec<(u64, u64)>> {
        let s1 = self.seq.load(Acquire);
        if s1 & 1 != 0 {
            return None;
        }
        let count = self.count.load(Relaxed);
        if count > INLINE {
            return None;
        }
        let mut out = [(0u64, 0u64); INLINE];
        for (i, dst) in out.iter_mut().take(count).enumerate() {
            *dst = (self.slots[i].0.load(Relaxed) as u64, self.slots[i].1.load(Relaxed) as u64);
        }
        fence(Acquire);
        if self.seq.load(Acquire) != s1 {
            return None;
        }
        Some(out[..count].to_vec())
    }
}

static EXEC_READ_FAST: RangeSnapshot<HEAP_INLINE> = RangeSnapshot::new();

static GRAPHICS_HEAP_FAST: RangeSnapshot<HEAP_INLINE> = RangeSnapshot::new();

static WC_HEAPS: RangeSet<HEAP_INLINE> = RangeSet::new();

#[inline]
pub(crate) fn in_wc_heap(at: usize, len: usize) -> bool {
    WC_HEAPS.contains(at, len)
}

#[inline]
pub(crate) fn meets_wc_heap(at: usize, len: usize) -> bool {
    WC_HEAPS.meets(at, len)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn wc_heap_parts(from: usize, to: usize) -> Vec<(usize, usize)> {
    WC_HEAPS.parts(from, to)
}

pub(crate) fn is_wc_heap(kind: u32, flags: u64, protect: u32) -> bool {
    (kind, flags, protect) == WC_HEAP
}

fn wc_heap(base: usize, len: usize, kind: u32, flags: u64, protect: u32) {
    if (kind, flags, protect) != WC_HEAP {
        return;
    }
    if !WC_HEAPS.add(base, len) {
        return;
    }
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{len:#x}"),
        "write-combined heap: its reservation (its buffers' final ranges)"
    );
}

const GPU_COHERENT: u32 = 0x2_0000;

static COHERENT: RangeSet<HEAP_INLINE> = RangeSet::new();

#[inline]
pub(crate) fn in_coherent(at: usize, len: usize) -> bool {
    COHERENT.contains(at, len)
}

fn coherent(base: usize, len: usize, protect: u32) {
    if protect & GPU_COHERENT == 0 {
        return;
    }
    COHERENT.add(base, len);
}

static COMMITTED: RangeSet<HEAP_INLINE> = RangeSet::new();

#[inline]
pub(crate) fn in_committed_heap(at: usize, len: usize) -> bool {
    COMMITTED.contains(at, len)
}

fn committed_heap(base: usize, len: usize, kind: u32, flags: u64, protect: u32) {
    const MEM_COMMIT: u32 = 0x1000;
    const PAGE_READWRITE: u32 = 4;
    let heap = (kind, flags, protect) == WC_HEAP || protect & GPU_COHERENT != 0;
    if !heap || kind & MEM_COMMIT == 0 || protect & 0xff != PAGE_READWRITE {
        return;
    }
    COMMITTED.add(base, len);
}

#[inline]
pub(crate) fn owned(at: usize, len: usize) -> bool {
    OWNED.owned(at, len)
}

#[inline]
pub(crate) fn touches_owned(at: usize, len: usize) -> bool {
    OWNED.touches_owned(at, len)
}

#[inline]
pub(crate) fn touches_taken(at: usize, len: usize) -> bool {
    OWNED.touches_taken(at, len)
}

#[inline]
pub(crate) fn in_taken(at: usize, len: usize) -> bool {
    OWNED.in_taken(at, len)
}

pub(crate) fn taken_meeting(at: usize, len: usize) -> Vec<usize> {
    OWNED.taken_meeting(at, len)
}

pub(crate) fn guard_not_taken(at: usize, len: usize) -> Option<impl Drop> {
    OWNED.guard_not_taken(at, len)
}

pub(crate) fn taken_in(from: usize, to: usize) -> Vec<(usize, usize)> {
    if !ANY_TAKEN.load(Relaxed) || from >= to {
        return Vec::new();
    }
    let owned = owned_map();
    meeting(&owned.map, from, to)
        .filter(|r| r.2 == Owner::Taken)
        .map(|(s, e, _)| (s.max(from), e.min(to)))
        .collect()
}

fn clamp_in_map(
    owned: &BTreeMap<usize, (usize, Owner)>,
    address: usize,
    end: usize,
    start: usize,
    len: usize,
) -> Option<(usize, usize)> {
    if address >= end {
        return None;
    }
    let win_end = start.saturating_add(len);
    if meeting(owned, address, end).any(|r| r.2 == Owner::Taken) {
        return None;
    }
    let mut gap_lo = start;
    for (_, &(e, o)) in owned.range(..address) {
        if o == Owner::Taken && e > gap_lo && e <= address {
            gap_lo = e;
        }
    }
    let mut gap_hi = win_end;
    for (&s, &(_, o)) in owned.range(end..win_end) {
        if o == Owner::Taken {
            gap_hi = s;
            break;
        }
    }
    if gap_lo > address || gap_hi < end {
        return None;
    }
    for align in [64usize << 10, 4usize << 10] {
        let Some(a_lo) = gap_lo.checked_add(align - 1).map(|a| a & !(align - 1)) else {
            continue;
        };
        let a_hi = gap_hi & !(align - 1);
        if a_lo <= address && a_hi >= end && a_hi > a_lo {
            return Some((a_lo, a_hi - a_lo));
        }
    }
    let fallback_start = gap_lo & !((4usize << 10) - 1);
    let fallback_len = gap_hi.saturating_sub(fallback_start);
    let max_len = usize::MAX - fallback_start;
    let fallback_len = fallback_len
        .checked_add((64usize << 10) - 1)
        .map(|len| len & !((64usize << 10) - 1))
        .filter(|len| *len <= max_len)
        .unwrap_or(fallback_len);
    (fallback_len > 0).then_some((fallback_start, fallback_len))
}

fn clamp_window_in_map(
    owned: &BTreeMap<usize, (usize, Owner)>,
    address: usize,
    end: usize,
    start: usize,
    len: usize,
) -> (Option<(usize, usize)>, bool) {
    let win_end = start.saturating_add(len);
    if !meeting(owned, start, win_end).any(|r| r.2 == Owner::Taken) {
        return (None, false);
    }
    match clamp_in_map(owned, address, end, start, len) {
        Some(clamped) => (Some(clamped), false),
        None => (None, true),
    }
}

pub(crate) fn clamp_outside_taken(
    address: usize,
    end: usize,
    start: usize,
    len: usize,
) -> (Option<(usize, usize)>, bool) {
    if !ANY_TAKEN.load(Relaxed) || address >= end {
        return (None, false);
    }
    let owned = owned_map();
    clamp_window_in_map(&owned.map, address, end, start, len)
}

pub(crate) fn take(start: usize, len: usize) -> bool {
    let Some(end) = start.checked_add(len).filter(|_| len > 0) else { return false };
    let mut owned = OWNED.write();
    if !owned.insert_taken(start, end) {
        return false;
    }
    TAKEN_FRAME.lock().unwrap_or_else(|e| e.into_inner()).insert(start, crate::frame::current());
    TAKEN_NOW[0].fetch_add(1, Relaxed);
    TAKEN_NOW[1].fetch_add(len as u64, Relaxed);
    OWNED.fast.publish(&owned);
    ANY_TAKEN.store(true, Release);
    true
}

pub(crate) fn untake(start: usize) -> bool {
    let mut owned = OWNED.write();
    let Some(end) = owned.remove_taken(start) else { return false };
    TAKEN_FRAME.lock().unwrap_or_else(|e| e.into_inner()).remove(&start);
    let left = TAKEN_NOW[0].fetch_sub(1, Relaxed) - 1;
    TAKEN_NOW[1].fetch_sub((end - start) as u64, Relaxed);
    OWNED.fast.publish(&owned);
    if left == 0 {
        ANY_TAKEN.store(false, Release);
    }
    true
}

pub(crate) fn taken_now() -> [u64; 2] {
    std::array::from_fn(|i| TAKEN_NOW[i].load(Relaxed))
}

pub(crate) fn pool_ranges() -> Vec<(usize, usize)> {
    OWNED.pool_ranges()
}

static POOL_PLACEMENTS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn pool_placements() -> u64 {
    POOL_PLACEMENTS.load(Relaxed)
}

#[inline]
pub(crate) fn pool_range_of(address: usize) -> Option<(usize, usize)> {
    OWNED.pool_range_of(address)
}

pub(crate) fn pool_pages(from: usize, to: usize) -> Option<Vec<(usize, [usize; 2])>> {
    let mut pages = Vec::new();
    MAPPED_PAGES.get()?(from, to, &mut pages).then_some(pages)
}

pub type MappedPages = fn(from: usize, to: usize, out: &mut Vec<(usize, [usize; 2])>) -> bool;

static MAPPED_PAGES: std::sync::OnceLock<MappedPages> = std::sync::OnceLock::new();

pub fn mapped_pages_from(pages: MappedPages) {
    let _ = MAPPED_PAGES.set(pages);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn log_pool(textures: &[(usize, usize, u64)], all: &[(usize, usize, u64, usize)]) {
    const PAGE: usize = 64 << 10;
    let mib = |v: u64| v as f64 / (1 << 20) as f64;
    let pool = pool_ranges();
    if pool.is_empty() {
        tracing::debug!("memory of the alias pool: no reservation of it alive");
        return;
    }
    let reserved: usize = pool.iter().map(|&(s, e)| e - s).sum();
    fn under(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
        ranges.sort_unstable();
        let mut high = 0;
        for range in &mut ranges {
            high = high.max(range.1);
            range.1 = high;
        }
        ranges
    }
    fn lies(ranges: &[(usize, usize)], at: usize) -> bool {
        let i = ranges.partition_point(|&(s, _)| s < at + PAGE);
        i > 0 && ranges[i - 1].1 > at
    }
    let mut buffers = [0u64; 4];
    let mut buffer_ranges = Vec::new();
    static DUMP: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("LEILA_ALIAS_POOL_DUMP").is_some_and(|v| v == "1"));
    let mut window_ranges = Vec::new();
    for &(from, to) in &pool {
        for (start, len, window) in crate::shadow::owned_in(from as u64, to as u64) {
            let i = if window { 2 } else { 0 };
            buffers[i] += 1;
            buffers[i + 1] += len.next_multiple_of(PAGE as u64);
            let range = (start as usize, (start + len) as usize);
            if window { window_ranges.push(range) } else { buffer_ranges.push(range) }
        }
    }
    let buffer_raw = buffer_ranges.clone();
    let buffer_ranges = under(buffer_ranges);
    let window_ranges = under(window_ranges);
    let texture_ranges = under(textures.iter().map(|&(s, e, _)| (s, e)).collect());
    let texture_host: u64 = textures.iter().map(|t| t.2).sum();
    let texture_title: u64 = textures.iter().map(|t| (t.1 - t.0) as u64).sum();
    let pages = match MAPPED_PAGES.get() {
        None => "physical pages not known: leila_hle gave no way to ask".to_owned(),
        Some(ask) => {
            let mut mapped = Vec::new();
            let known = pool.iter().all(|&(from, to)| ask(from, to, &mut mapped));
            if known && *DUMP {
                let mut names: Vec<[usize; 2]> = mapped.iter().map(|m| m.1).collect();
                names.sort_unstable();
                names.dedup();
                let number: std::collections::HashMap<[usize; 2], usize> = names.iter().enumerate().map(|(i, &n)| (n, i)).collect();
                let by_address: std::collections::BTreeMap<usize, usize> = mapped.iter().map(|&(at, page)| (at, number[&page])).collect();
                let line = |kind: &str, start: usize, end: usize, host: u64| {
                    let mut runs = String::new();
                    let mut run: Option<(usize, usize)> = None;
                    let close = |run: (usize, usize), runs: &mut String| {
                        if !runs.is_empty() {
                            runs.push(',');
                        }
                        if run.0 == run.1 { runs.push_str(&run.0.to_string()) } else { runs.push_str(&format!("{}-{}", run.0, run.1)) }
                    };
                    for (_, &page) in by_address.range(start & !(PAGE - 1)..end) {
                        run = match run {
                            Some((a, b)) if page == b + 1 => Some((a, page)),
                            Some(r) => {
                                close(r, &mut runs);
                                Some((page, page))
                            }
                            None => Some((page, page)),
                        };
                    }
                    if let Some(r) = run {
                        close(r, &mut runs);
                    }
                    tracing::debug!("alias pool dump: {kind} at {start:#x} title bytes {} host bytes {host} pages {runs}", end - start);
                };
                tracing::debug!("alias pool dump: begins, {} physical pages, {} textures, {} buffers", names.len(), all.len(), buffer_raw.len());
                for &(start, end, host, kind) in all {
                    line(crate::resource::KINDS[kind], start, end, host);
                }
                for &(start, end) in &buffer_raw {
                    line("buffer", start, end, ((end - start) as u64).next_multiple_of(PAGE as u64));
                }
                tracing::debug!("alias pool dump: ends");
            }
            let mut by_address = [0u64; 4];
            let mut physical: std::collections::HashMap<[usize; 2], (u64, u8)> =
                std::collections::HashMap::with_capacity(mapped.len());
            for &(at, page) in &mapped {
                let kinds = u8::from(lies(&buffer_ranges, at))
                    | u8::from(lies(&texture_ranges, at)) << 1
                    | u8::from(lies(&window_ranges, at)) << 2;
                for (bit, n) in by_address.iter_mut().take(3).enumerate() {
                    *n += u64::from(kinds >> bit & 1);
                }
                by_address[3] += u64::from(kinds == 0);
                let entry = physical.entry(page).or_default();
                entry.0 += 1;
                entry.1 |= kinds;
            }
            let shared: u64 = physical.values().filter(|p| p.0 > 1).map(|p| p.0).sum();
            let most = physical.values().map(|p| p.0).max().unwrap_or(0);
            let mut distinct = [0u64; 5];
            for &(_, kinds) in physical.values() {
                distinct[0] += u64::from(kinds & 1 != 0);
                distinct[1] += u64::from(kinds & 2 != 0);
                distinct[2] += u64::from(kinds & 3 != 0);
                distinct[3] += u64::from(kinds & 4 != 0);
                distinct[4] += u64::from(kinds == 0);
            }
            let page_mib = |n: u64| mib(n * PAGE as u64);
            let [b, t, e, w, none] = distinct;
            if !known {
                "physical pages not known this time: a mapping call held their table".to_owned()
            } else {
                format!(
                    "address pages mapped {} ({:.1} MiB) of {}; distinct physical pages under them {} ({:.1} MiB); \
                     address pages whose physical page another address page of the pool shows too {}, the most address \
                     pages one physical page shows at {most}; distinct physical pages any of whose address pages lies \
                     under a buffer's host copy {b} ({:.1} MiB), a texture's {t} ({:.1} MiB), either {e} ({:.1} MiB), a \
                     window's {w} ({:.1} MiB), none of these at any address {none} ({:.1} MiB); address pages under a \
                     buffer's host copy {}, a texture's {}, a window's {}, none {}",
                    mapped.len(),
                    page_mib(mapped.len() as u64),
                    reserved / PAGE,
                    physical.len(),
                    page_mib(physical.len() as u64),
                    shared,
                    page_mib(b),
                    page_mib(t),
                    page_mib(e),
                    page_mib(w),
                    page_mib(none),
                    by_address[0],
                    by_address[1],
                    by_address[2],
                    by_address[3],
                )
            }
        }
    };
    tracing::debug!(
        "memory of the alias pool: reserved {} ({:.1} MiB); host copies of buffers in it {} {:.1} MiB, of windows \
         outside buffers {} {:.1} MiB, of textures {} {:.1} MiB ({:.1} MiB of title memory); {pages}",
        pool.iter().map(|&(s, e)| format!("{s:#x}+{:#x}", e - s)).collect::<Vec<_>>().join(", "),
        mib(reserved as u64),
        buffers[0],
        mib(buffers[1]),
        buffers[2],
        mib(buffers[3]),
        textures.len(),
        mib(texture_host),
        mib(texture_title),
    );
}

fn own(base: usize, len: usize, kind: u32, flags: u64, protect: u32, title_placed: bool) {
    if title_placed && (kind, flags, protect) != POOL {
        return;
    }
    let mut owned = OWNED.write();
    let end = base.saturating_add(len);
    let mut changed = false;
    if (kind, flags, protect) == POOL {
        crate::afterreset::placed(POOL_PLACEMENTS.fetch_add(1, Relaxed) + 1);
        let held = owned.map.range(..=base).next_back().is_some_and(|(_, v)| end <= v.0);
        if !held {
            let gone: Vec<(usize, usize)> =
                owned.map.iter().filter(|(_, v)| v.1 == Owner::Pool).map(|(&b, v)| (b, v.0)).collect();
            for (b, e) in gone {
                owned.map.remove(&b);
                tracing::debug!(
                    base = format_args!("{b:#x}"),
                    len = format_args!("{:#x}", e - b),
                    "alias pool: a reservation of it was given back: the title reserved its next pool"
                );
            }
            owned.map.insert(base, (end, Owner::Pool));
            changed = true;
            tracing::debug!(
                base = format_args!("{base:#x}"),
                len = format_args!("{len:#x}"),
                "alias pool: its reservation (its memory is the GPU's)"
            );
        }
    } else if owned.pool_count > 0 {
        let cut: Vec<(usize, usize)> =
            meeting(&owned.map, base, end).filter(|r| r.2 == Owner::Pool).map(|r| (r.0, r.1)).collect();
        for (b, e) in cut {
            tracing::debug!(
                base = format_args!("{b:#x}"),
                len = format_args!("{:#x}", e - b),
                by = format_args!("{base:#x}+{len:#x}"),
                "alias pool: a reservation of it was given back: another reservation lies over it"
            );
            owned.map.remove(&b);
            if b < base {
                owned.map.insert(b, (base, Owner::Pool));
            }
            if end < e {
                owned.map.insert(end, (e, Owner::Pool));
            }
            changed = true;
        }
    }
    if changed {
        owned.recompute_bounds();
        OWNED.fast.publish(&owned);
    }
}

fn publish_exec_read<const INLINE: usize>(snapshot: &RangeSnapshot<INLINE>, regions: &[Region]) {
    let mut out = [(0usize, 0usize); INLINE];
    let mut n = 0usize;
    for (idx, h) in regions.iter().enumerate() {
        if h.protect & GPU_EXECUTE_READ == 0 {
            continue;
        }
        let h_end = h.base.saturating_add(h.len);
        let shadowed = regions.iter().enumerate().any(|(j, r)| {
            j != idx
                && r.len <= h.len
                && r.base < h_end
                && h.base < r.base.saturating_add(r.len)
        });
        if shadowed || n == INLINE {
            snapshot.publish(None);
            return;
        }
        out[n] = (h.base, h_end);
        n += 1;
    }
    snapshot.publish(Some(&out[..n]));
}

fn publish_graphics_heap<const INLINE: usize>(snapshot: &RangeSnapshot<INLINE>, regions: &[Region]) {
    let mut raw: Vec<(usize, usize)> = regions
        .iter()
        .filter(|r| r.flags == GRAPHICS_HEAP)
        .map(|r| (r.base, r.base.saturating_add(r.len)))
        .collect();
    raw.sort_unstable();
    let mut runs = [(0usize, 0usize); INLINE];
    let mut n = 0usize;
    for (start, end) in raw {
        if n > 0 && start <= runs[n - 1].1 {
            runs[n - 1].1 = runs[n - 1].1.max(end);
        } else if n < INLINE {
            runs[n] = (start, end);
            n += 1;
        } else {
            snapshot.publish(None);
            return;
        }
    }
    snapshot.publish(Some(&runs[..n]));
}

pub fn reserved(base: usize, len: usize, kind: u32, flags: u64, protect: u32, title_placed: bool) {
    if len == 0 {
        return;
    }
    RESERVED.fetch_add(1, Relaxed);
    own(base, len, kind, flags, protect, title_placed);
    wc_heap(base, len, kind, flags, protect);
    coherent(base, len, protect);
    committed_heap(base, len, kind, flags, protect);
    let mut regions = REGIONS.write().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = regions.iter_mut().find(|r| r.base == base && r.len == len) {
        (r.kind, r.flags, r.protect) = (kind, flags, protect);
    } else {
        regions.push(Region {
            base,
            len,
            kind,
            flags,
            protect,
            counts: [const { AtomicU64::new(0) }; COUNTS],
        });
    }
    publish_exec_read(&EXEC_READ_FAST, &regions);
    publish_graphics_heap(&GRAPHICS_HEAP_FAST, &regions);
}

fn smallest(regions: &[Region], at: usize) -> Option<&Region> {
    regions.iter().filter(|r| r.base <= at && at - r.base < r.len).min_by_key(|r| r.len)
}

fn counters(regions: &[Region], at: usize) -> (&[AtomicU64; COUNTS], usize) {
    let border = regions
        .iter()
        .flat_map(|r| [r.base, r.base + r.len])
        .filter(|&b| b > at)
        .min()
        .unwrap_or(usize::MAX);
    (smallest(regions, at).map_or(&OUTSIDE, |r| &r.counts), border)
}

fn count(from: usize, to: usize, event: Count, bytes: Count) {
    #[cfg(not(feature = "diagnostics"))]
    let _ = (from, to, event, bytes);
    #[cfg(feature = "diagnostics")]
    {
        let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
        let mut at = from;
        while at < to {
            let (c, border) = counters(&regions, at);
            if at == from {
                c[event as usize].fetch_add(1, Relaxed);
            }
            let upto = border.min(to);
            c[bytes as usize].fetch_add((upto - at) as u64, Relaxed);
            at = upto;
        }
    }
}

const GPU_EXECUTE_READ: u32 = 0x8000;

#[inline]
pub(crate) fn in_execute_read(at: usize, len: usize) -> bool {
    let end = at.saturating_add(len.max(1));
    if let Some(hit) = EXEC_READ_FAST.contains_range(at, end, true) {
        return hit;
    }
    in_execute_read_slow(&REGIONS.read().unwrap_or_else(|e| e.into_inner()), at, end)
}

fn in_execute_read_slow(regions: &[Region], at: usize, end: usize) -> bool {
    let Some(holder) = smallest(regions, at) else {
        return false;
    };
    holder.protect & GPU_EXECUTE_READ != 0
        && end <= holder.base.saturating_add(holder.len)
        && !regions.iter().any(|r| r.base > at && r.base < end && r.len < holder.len)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn base_of(address: usize) -> usize {
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    regions
        .iter()
        .filter(|r| r.base <= address && address - r.base < r.len)
        .min_by_key(|r| r.len)
        .map_or(0, |r| r.base)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn describe(base: usize) -> String {
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    let Some(r) = regions.iter().filter(|r| r.base == base).min_by_key(|r| r.len) else {
        return "memory in no reservation".to_owned();
    };
    let class = if in_wc_heap(r.base, r.len) {
        "the write-combined heap".to_owned()
    } else if owned(r.base, r.len) {
        "the alias pool".to_owned()
    } else {
        format!("flags {:#x}, protection {:#x}: {}", r.flags, r.protect, words(r.flags, r.protect))
    };
    format!("reservation {:#x}+{:#x} ({class})", r.base, r.len)
}

pub(crate) fn refreshed(from: usize, len: usize, us: u64) {
    #[cfg(not(feature = "diagnostics"))]
    let _ = (from, len, us);
    #[cfg(feature = "diagnostics")]
    {
        count(from, from + len, Count::Refreshes, Count::Asked);
        let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
        counters(&regions, from).0[Count::RefreshUs as usize].fetch_add(us, Relaxed);
    }
}

pub(crate) fn read(from: usize, to: usize) {
    #[cfg(not(feature = "diagnostics"))]
    let _ = (from, to);
    #[cfg(feature = "diagnostics")]
    count(from, to, Count::Reads, Count::Read);
}

pub(crate) fn why(from: usize, to: usize, why: Why) {
    #[cfg(not(feature = "diagnostics"))]
    let _ = (from, to, why);
    #[cfg(feature = "diagnostics")]
    {
        crate::finals::reading(match why {
            Why::First | Why::Written | Why::Unwatched => crate::finals::Reader::Refresh,
            Why::BySize => crate::finals::Reader::BySize,
            Why::Final => crate::finals::Reader::Once,
        });
        let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
        let mut at = from;
        while at < to {
            let (c, border) = counters(&regions, at);
            let upto = border.min(to);
            c[Count::Why as usize + why as usize].fetch_add((upto - at) as u64, Relaxed);
            at = upto;
        }
    }
}

pub(crate) fn asked(from: usize, us: u64) {
    #[cfg(not(feature = "diagnostics"))]
    let _ = (from, us);
    #[cfg(feature = "diagnostics")]
    {
        let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
        counters(&regions, from).0[Count::AskUs as usize].fetch_add(us, Relaxed);
    }
}

static RESERVED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn told() -> u64 {
    RESERVED.load(Relaxed)
}

pub(crate) fn with_flags(flags: u64) -> Vec<(usize, usize)> {
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    regions.iter().filter(|r| r.flags == flags).map(|r| (r.base, r.len)).collect()
}

const GRAPHICS_HEAP: u64 = 0x27;

#[inline]
pub(crate) fn in_graphics_heap(at: usize, end: usize) -> bool {
    if at >= end {
        return true;
    }
    if let Some(hit) = GRAPHICS_HEAP_FAST.contains_range(at, end, false) {
        return hit;
    }
    let mut regions = with_flags(GRAPHICS_HEAP);
    regions.sort_unstable();
    let mut reached = at;
    for (base, len) in regions {
        let region_end = base.saturating_add(len);
        if base <= reached && region_end > reached {
            reached = region_end;
        }
    }
    reached >= end
}

pub(crate) fn graphics_heap() -> Vec<(u64, u64)> {
    if let Some(runs) = GRAPHICS_HEAP_FAST.copy_u64() {
        return runs;
    }
    let mut regions = with_flags(GRAPHICS_HEAP);
    regions.sort_unstable();
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for (base, len) in regions {
        let (start, end) = (base as u64, base.saturating_add(len) as u64);
        match runs.last_mut() {
            Some(run) if start <= run.1 => run.1 = run.1.max(end),
            _ => runs.push((start, end)),
        }
    }
    runs
}

pub(crate) fn read_any(from: usize, len: usize) {
    #[cfg(not(feature = "diagnostics"))]
    let _ = (from, len);
    #[cfg(feature = "diagnostics")]
    {
        count(from, from + len, Count::AllReads, Count::AllRead);
        crate::finals::read(from, len);
    }
}

pub(crate) fn compared(from: usize, len: usize, written: usize) {
    #[cfg(not(feature = "diagnostics"))]
    let _ = (from, len, written);
    #[cfg(feature = "diagnostics")]
    {
        count(from, from + len, Count::Compares, Count::Compared);
        let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
        counters(&regions, from).0[Count::WrittenBack as usize].fetch_add(written as u64, Relaxed);
    }
}

pub(crate) fn kept(from: usize, len: usize) {
    #[cfg(not(feature = "diagnostics"))]
    let _ = (from, len);
    #[cfg(feature = "diagnostics")]
    count(from, from + len, Count::Kept, Count::KeptBytes);
}

pub(crate) fn unbacked(from: usize, len: usize) {
    #[cfg(not(feature = "diagnostics"))]
    let _ = (from, len);
    #[cfg(feature = "diagnostics")]
    count(from, from + len, Count::Unbacked, Count::UnbackedBytes);
}

pub(crate) fn on_card(dst: usize, src: usize, len: usize) {
    #[cfg(not(feature = "diagnostics"))]
    let _ = (dst, src, len);
    #[cfg(feature = "diagnostics")]
    {
        let at = if owned(dst, len) { dst } else { src };
        count(at, at + len, Count::OnCard, Count::OnCardBytes);
    }
}

pub(crate) fn into(to: usize, len: usize) {
    #[cfg(not(feature = "diagnostics"))]
    let _ = (to, len);
    #[cfg(feature = "diagnostics")]
    {
        if !touches_owned(to, len) {
            return;
        }
        let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
        let mut at = to;
        while at < to + len {
            let (c, border) = counters(&regions, at);
            let upto = border.min(to + len);
            if owned(at, 1) {
                c[Count::Into as usize].fetch_add((upto - at) as u64, Relaxed);
            }
            at = upto;
        }
    }
}

pub(crate) static REFUSED: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

const REFUSED_WORDS: [&str; 9] = [
    "rectangle lists whose vertices lie in it not drawn",
    "read backs into it not made (a pitch or offset the host cannot copy to)",
    "bottom-of-pipe writes into it made in title memory only",
    "constants in it read from title memory (no room on the card for the list)",
    "title copies over it not made (no host copy)",
    "windows of title memory outside buffers made in it",
    "windows of title memory made partly over a taken buffer (mirrored: their bytes there are title memory's)",
    "windows of title memory already over a buffer when it was taken (mirrored as before)",
    "title copies partly over it made in title memory (a side neither wholly the GPU's nor wholly not)",
];

#[derive(Clone, Copy)]
pub(crate) enum Refused {
    Rects,
    ReadBack,
    Write,
    Constants,
    Copy,
    Window,
    WindowPart,
    WindowBefore,
    CopyPart,
}

pub(crate) fn refused(kind: Refused, at: usize, len: usize) {
    if REFUSED[kind as usize].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            len,
            "memory the GPU owns: {} (said once; diagnostics builds count them with the reservations)",
            REFUSED_WORDS[kind as usize]
        );
    }
}

#[cold]
pub(crate) fn window_over_taken(at: usize, len: usize, start: usize, bytes: usize, asker: &'static std::panic::Location<'static>) {
    let nth = REFUSED[Refused::WindowPart as usize].fetch_add(1, Relaxed) + 1;
    tracing::debug!(
        at = format_args!("{at:#x}"),
        len,
        window = format_args!("{start:#x}+{bytes:#x}"),
        asker = %asker,
        nth,
        "memory the GPU owns: a window of title memory outside buffers is made partly over a buffer the GPU \
         owns (harmless unless an ask through it reads there)"
    );
}

pub(crate) static WINDOW_READS_TAKEN: AtomicU64 = AtomicU64::new(0);

#[cold]
pub(crate) fn ask_reaches_taken(at: usize, len: usize, start: usize, bytes: usize, asker: &'static std::panic::Location<'static>) {
    let nth = WINDOW_READS_TAKEN.fetch_add(1, Relaxed) + 1;
    if nth <= SAID_EACH || nth.is_power_of_two() {
        tracing::error!(
            at = format_args!("{at:#x}"),
            len,
            window = format_args!("{start:#x}+{bytes:#x}"),
            asker = %asker,
            nth,
            frame = crate::frame::current(),
            buffers = %taken_met(at, len),
            "memory the GPU owns: an ask through a window of title memory outside buffers reads part of a \
             buffer the GPU owns: it gets title memory's bytes there, not what the GPU holds (the first 16 \
             said, then each that doubles the count)"
        );
    }
}

pub(crate) static STALE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

static STALE_AT: std::sync::Mutex<Vec<(&'static std::panic::Location<'static>, u64, u64)>> =
    std::sync::Mutex::new(Vec::new());

#[cold]
pub(crate) fn stale_read(at: usize, len: usize, from: &'static std::panic::Location<'static>) {
    STALE[0].fetch_add(1, Relaxed);
    STALE[1].fetch_add(len as u64, Relaxed);
    STALE[2].fetch_add(1, Relaxed);
    STALE[3].fetch_add(len as u64, Relaxed);
    let nth = {
        let mut by = STALE_AT.lock().unwrap_or_else(|e| e.into_inner());
        match by.iter_mut().find(|e| std::ptr::eq(e.0, from)) {
            Some(e) => {
                e.1 += 1;
                e.2 += len as u64;
                e.1
            }
            None => {
                by.push((from, 1, len as u64));
                1
            }
        }
    };
    if nth <= SAID_EACH || nth.is_power_of_two() {
        tracing::error!(
            at = format_args!("{at:#x}"),
            len,
            reader = %from,
            nth,
            frame = crate::frame::current(),
            buffers = %taken_met(at, len),
            "title memory read inside a buffer the GPU owns: the bytes there are not what the GPU holds \
             (a reader's first 16 said, then each that doubles its count)"
        );
    }
}

pub(crate) fn stale_readers() -> Vec<(String, u64, u64)> {
    let by = STALE_AT.lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<(String, u64, u64)> = by.iter().map(|e| (e.0.to_string(), e.1, e.2)).collect();
    out.sort_by(|a, b| b.2.cmp(&a.2));
    out
}

fn words(flags: u64, protect: u32) -> String {
    let mut w = Vec::new();
    w.push(match flags & 3 {
        1 => "reached by the CPU only",
        2 => "reached by the GPU only",
        3 => "reached by both",
        _ => "reached by neither",
    });
    w.push(match protect & 0xff {
        1 => "CPU no access",
        2 => "CPU read-only",
        4 => "CPU read-write",
        _ => "CPU other",
    });
    for (bit, word) in [
        (0x400, "write-combined"),
        (0x800, "GPU no access"),
        (0x1000, "GPU read-only"),
        (0x2000, "GPU read-write"),
        (0x4000, "GPU execute"),
        (0x8000, "GPU execute-read"),
        (0x1_0000, "GPU execute-read-write"),
        (0x2_0000, "GPU coherent"),
        (0x4_0000, "GPU uncached"),
    ] {
        if protect & bit != 0 {
            w.push(word);
        }
    }
    w.join(", ")
}

pub(crate) fn log(frames: f64) {
    let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
    static TABLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if TABLE.swap(regions.len(), Relaxed) != regions.len() {
        tracing::debug!("  the title's reservations: {} (an address belongs to the smallest that holds it)", regions.len());
        let mut all: Vec<&Region> = regions.iter().collect();
        all.sort_by_key(|r| (r.base, std::cmp::Reverse(r.len)));
        for r in all {
            tracing::debug!(
                "  reservation {:#x}+{:#x} ({:.1} MB): allocation type {:#x}, XMem flags {:#x}, protection {:#x} ({})",
                r.base,
                r.len,
                r.len as f64 / 1e6,
                r.kind,
                r.flags,
                r.protect,
                words(r.flags, r.protect),
            );
        }
    }
    let take = |c: &[AtomicU64; COUNTS]| -> [f64; COUNTS] { std::array::from_fn(|i| c[i].swap(0, Relaxed) as f64 / frames) };
    let mut rows: Vec<(String, [f64; COUNTS])> = regions
        .iter()
        .map(|r| {
            (
                format!("{:#x}+{:#x} (flags {:#x}, protection {:#x}: {})", r.base, r.len, r.flags, r.protect, words(r.flags, r.protect)),
                take(&r.counts),
            )
        })
        .collect();
    rows.push(("none (memory in no reservation)".to_string(), take(&OUTSIDE)));
    rows.retain(|(_, c)| c.iter().any(|&v| v > 0.0));
    rows.sort_by(|a, b| b.1[Count::AllRead as usize].total_cmp(&a.1[Count::AllRead as usize]));
    let sum = |i: Count| rows.iter().map(|(_, c)| c[i as usize]).sum::<f64>();
    tracing::debug!(
        "  title memory by the title's reservations, per frame: {:.0} refreshes of buffers' host copies asked about {:.1} MB \
         in {:.1} ms; {:.1} MB read into those copies in {:.0} reads; {:.1} MB read for any purpose in {:.0} reads; {:.1} MB \
         compared after submissions in {:.0} ranges, {:.2} MB of it written back (bytes are split at the reservations' \
         borders; a refresh's time and a range's written-back bytes go where it starts)",
        sum(Count::Refreshes),
        sum(Count::Asked) / 1e6,
        sum(Count::RefreshUs) / 1e3,
        sum(Count::Read) / 1e6,
        sum(Count::Reads),
        sum(Count::AllRead) / 1e6,
        sum(Count::AllReads),
        sum(Count::Compared) / 1e6,
        sum(Count::Compares),
        sum(Count::WrittenBack) / 1e6,
    );
    for (name, c) in rows {
        let v = |i: Count| c[i as usize];
        tracing::debug!(
            "  by reservation {name}: {:.0} refreshes asked about {:.1} MB in {:.1} ms; {:.2} MB read into copies in {:.0} \
             reads; {:.2} MB read for any purpose in {:.0} reads; {:.2} MB compared in {:.0} ranges, {:.3} MB written back",
            v(Count::Refreshes),
            v(Count::Asked) / 1e6,
            v(Count::RefreshUs) / 1e3,
            v(Count::Read) / 1e6,
            v(Count::Reads),
            v(Count::AllRead) / 1e6,
            v(Count::AllReads),
            v(Count::Compared) / 1e6,
            v(Count::Compares),
            v(Count::WrittenBack) / 1e6,
        );
        let given: f64 = (0..WHYS).map(|i| c[Count::Why as usize + i]).sum();
        if v(Count::Read) > 0.0 || v(Count::AskUs) > 0.0 {
            let whys: Vec<String> = (0..WHYS)
                .filter(|&i| c[Count::Why as usize + i] > 0.0)
                .map(|i| format!("{} {:.2} MB", WHY_WORDS[i], c[Count::Why as usize + i] / 1e6))
                .collect();
            tracing::debug!(
                "    its refreshes asked what was written for {:.1} ms; read into copies because: {}; no reason given {:.2} MB",
                v(Count::AskUs) / 1e3,
                if whys.is_empty() { "nothing".to_owned() } else { whys.join(", ") },
                (v(Count::Read) - given).max(0.0) / 1e6,
            );
        }
        if (Count::Kept as usize..=Count::Into as usize).any(|i| c[i] > 0.0) {
            tracing::debug!(
                "    owned by the GPU: {:.0} refreshes of its host copies not made ({:.1} MB asked); {:.0} ranges shaders \
                 may write not compared ({:.1} MB); {:.1} of the title's copies done on the card between host copies \
                 ({:.2} MB); {:.3} MB written into its title memory by copies done there",
                v(Count::Kept),
                v(Count::KeptBytes) / 1e6,
                v(Count::Unbacked),
                v(Count::UnbackedBytes) / 1e6,
                v(Count::OnCard),
                v(Count::OnCardBytes) / 1e6,
                v(Count::Into) / 1e6,
            );
        }
    }
    {
        let owned: Vec<(usize, usize)> =
            owned_map().map.iter().filter(|(_, v)| v.1 == Owner::Pool).map(|(&s, v)| (s, v.0 - s)).collect();
        let [copies, bytes, windows] = crate::shadow::owned_copies();
        let refused: Vec<String> = REFUSED
            .iter()
            .zip(REFUSED_WORDS)
            .filter(|(n, _)| n.load(Relaxed) > 0)
            .map(|(n, w)| format!("{} {w}", n.load(Relaxed)))
            .collect();
        let [taken, taken_bytes] = taken_now();
        let [packed, packed_heaps, packed_refused] = crate::copyheaps::counts();
        tracing::debug!(
            "  memory the GPU owns: {} alias pool ranges ({}) and {taken} taken buffers of the write-combined heap \
             ({:.1} MB); {copies} host copies alive in the card's memory ({:.1} MB), {windows} of them windows \
             outside buffers; small copies (theirs and buffer objects') packed in heaps they share since the start: \
             {packed} in {packed_heaps} heaps, {packed_refused} refused; since the start: {}",
            owned.len(),
            owned.iter().map(|(b, n)| format!("{b:#x}+{n:#x}")).collect::<Vec<_>>().join(", "),
            taken_bytes as f64 / 1e6,
            bytes as f64 / 1e6,
            if refused.is_empty() { "nothing went through title memory".to_owned() } else { refused.join("; ") },
        );
        if ANY_TAKEN.load(Relaxed) || STALE[0].load(Relaxed) > 0 {
            let frame = [STALE[2].swap(0, Relaxed), STALE[3].swap(0, Relaxed)];
            let readers = stale_readers();
            tracing::debug!(
                "  memory the GPU owns, title memory read inside taken buffers by readers with no path to the card \
                 (stale bytes): per frame {:.1} reads, {:.3} MB; since the start {} reads, {:.2} MB; by reader: {}",
                frame[0] as f64 / frames,
                frame[1] as f64 / 1e6 / frames,
                STALE[0].load(Relaxed),
                STALE[1].load(Relaxed) as f64 / 1e6,
                if readers.is_empty() {
                    "none".to_owned()
                } else {
                    readers.iter().take(12).map(|(at, n, b)| format!("{at} {n} reads {:.2} MB", *b as f64 / 1e6)).collect::<Vec<_>>().join(", ")
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "diagnostics"))]
    #[test]
    fn diagnostics_counting_is_compiled_out_without_the_feature() {
        let before: [u64; COUNTS] = std::array::from_fn(|i| OUTSIDE[i].load(Relaxed));
        let base = 0usize;
        let len = 0x100usize;
        why(base, base + len, Why::BySize);
        refreshed(base, len, 7);
        read(base, base + len);
        asked(base, 7);
        read_any(base, len);
        compared(base, len, 16);
        kept(base, len);
        unbacked(base, len);
        on_card(base, base + len, len);
        into(base, len);
        let after: [u64; COUNTS] = std::array::from_fn(|i| OUTSIDE[i].load(Relaxed));
        assert_eq!(before, after, "diagnostics counting must be compiled out");
    }

    #[test]
    fn range_set_inline_and_overflow_contains_and_meets() {
        let set: RangeSet<2> = RangeSet::new();
        assert!(!set.contains(0x1000, 0x100));
        assert!(!set.meets(0x1000, 0x100));

        assert!(set.add(0x1000, 0x1000));
        assert!(!set.add(0x1200, 0x400));
        assert_eq!(set.count.load(Relaxed), 1);

        assert!(set.contains(0x1000, 0x1000));
        assert!(set.contains(0x1FFF, 0));
        assert!(!set.contains(0x2000, 0));
        assert!(!set.contains(0x1800, 0x1000));
        assert!(set.meets(0x1800, 0x1000));
        assert!(set.meets(0x0800, 0x0801));
        assert!(!set.meets(0x0800, 0x0800));

        assert!(set.add(0x4000, 0x1000));
        assert!(set.add(0x8000, 0x2000));
        assert_eq!(set.count.load(Relaxed), 3);
        assert!(!set.add(0x8100, 0x100));

        assert!(set.contains(0x4000, 0x100));
        assert!(set.contains(0x8000, 0x2000));
        assert!(set.meets(0x9FFF, 0x100));
        assert!(!set.meets(0xA000, 0x100));

        assert!(set.add(usize::MAX - 0xFF, 0x100));
        assert!(set.contains(usize::MAX - 0xFF, 0xFF));
        assert!(!set.contains(usize::MAX - 0x100, 0x100));
    }

    #[test]
    fn range_set_concurrent_publish_and_overflow_stress() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicBool;

        const ROUNDS: usize = 32;
        const WRITERS: usize = 2;
        const READERS: usize = 4;
        const TOTAL: usize = HEAP_INLINE * 3;
        const STRIDE: usize = 0x10_0000;
        const LEN: usize = 0x1000;

        for _ in 0..ROUNDS {
            let set: RangeSet<HEAP_INLINE> = RangeSet::new();
            let published: [AtomicBool; TOTAL] = [const { AtomicBool::new(false) }; TOTAL];
            let done = AtomicBool::new(false);
            let writers_done = AtomicUsize::new(0);
            let start = Barrier::new(WRITERS + READERS);

            let (set_ref, published_ref, done_ref, writers_done_ref, start_ref) =
                (&set, &published, &done, &writers_done, &start);

            std::thread::scope(|s| {
                for r in 0..READERS {
                    s.spawn(move || {
                        let mut seen = [false; TOTAL];
                        start_ref.wait();
                        let mut iter = 0usize;
                        loop {
                            let finished = done_ref.load(Acquire);
                            assert!(!set_ref.contains(0x1000, 0x100));
                            assert!(!set_ref.meets(0x1000, 0x100));

                            for k in 0..TOTAL {
                                let base = (k + 1) * STRIDE;
                                let gap = base + LEN + 0x1000;
                                assert!(!set_ref.contains(gap, 0x100));
                                assert!(!set_ref.meets(gap, 0x100));

                                let was_published = published_ref[k].load(Acquire);
                                let has = set_ref.contains(base, LEN);
                                let touches = set_ref.meets(base + LEN / 2, LEN);
                                if was_published {
                                    assert!(has, "published range {k} missing from contains");
                                    assert!(touches, "published range {k} missing from meets");
                                }
                                if seen[k] {
                                    assert!(has, "previously visible range {k} disappeared");
                                }
                                if has {
                                    seen[k] = true;
                                    assert!(set_ref.contains(base, 0));
                                    assert!(set_ref.contains(base + LEN - 1, 0));
                                    assert!(!set_ref.contains(base + LEN, 0));
                                    assert!(!set_ref.meets(base - 0x100, 0x100));
                                }
                            }

                            iter += 1;
                            if finished && iter > 2 {
                                break;
                            }
                            if (iter + r).is_multiple_of(8) {
                                std::thread::yield_now();
                            }
                        }
                        assert!(seen.iter().all(|&ok| ok));
                    });
                }

                for w in 0..WRITERS {
                    s.spawn(move || {
                        start_ref.wait();
                        for k in (w..TOTAL).step_by(WRITERS) {
                            let base = (k + 1) * STRIDE;
                            assert!(set_ref.add(base, LEN));
                            assert!(!set_ref.add(base + 0x100, 0x200));
                            published_ref[k].store(true, Release);
                        }
                        if writers_done_ref.fetch_add(1, Release) + 1 == WRITERS {
                            done_ref.store(true, Release);
                        }
                    });
                }
            });

            assert_eq!(set.count.load(Acquire), TOTAL);
            for k in 0..TOTAL {
                let base = (k + 1) * STRIDE;
                assert!(set.contains(base, LEN));
                assert!(set.meets(base + LEN - 1, 0x100));
                assert!(!set.contains(base + LEN, 1));
            }
        }
    }

    #[test]
    fn untake_clears_any_taken_when_last_buffer_released() {
        let base = 0x5555_0000_0000usize;
        assert!(take(base, 0x1000));
        assert!(ANY_TAKEN.load(Acquire));
        assert!(in_taken(base, 0x1000));
        assert!(touches_taken(base + 0x800, 0x1000));
        assert!(untake(base));
        assert!(!in_taken(base, 0x1000));
        assert!(!touches_taken(base, 0x1000));
    }

    #[test]
    fn owned_index_pool_taken_and_bounds_exactness() {
        let idx = OwnedIndex::new();
        let mut reference: BTreeMap<usize, (usize, Owner)> = BTreeMap::new();

        let check_all = |idx: &OwnedIndex, reference: &BTreeMap<usize, (usize, Owner)>| {
            let probes = [
                (0x0000usize, 0x100usize),
                (0x0FFF, 1),
                (0x1000, 0),
                (0x1000, 0x1000),
                (0x1800, 0x1000),
                (0x2000, 0),
                (0x2000, 0x1000),
                (0x2800, 0x1000),
                (0x3000, 0x1000),
                (0x4000, 0x1000),
                (0x4FFF, 1),
                (0x5000, 0x1000),
                (0x5800, 0x0800),
                (0x5800, 0x0801),
                (0x6000, 0x1000),
                (0x7000, 0x1000),
                (0x8000, 0x1000),
                (usize::MAX - 0x10, 0x10),
                (usize::MAX - 1, 1),
                (usize::MAX, 0),
                (usize::MAX, 1),
            ];
            for &(at, len) in &probes {
                let end = at.saturating_add(len.max(1));
                let ref_owned = reference.range(..=at).next_back().is_some_and(|(_, v)| end <= v.0);
                let ref_touches_owned = meeting(reference, at, end).next().is_some();
                let ref_touches_taken = meeting(reference, at, end).any(|r| r.2 == Owner::Taken);
                let ref_in_taken = reference
                    .range(..=at)
                    .next_back()
                    .is_some_and(|(_, v)| end <= v.0 && v.1 == Owner::Taken);
                let ref_taken_meeting: Vec<usize> = meeting(reference, at, end)
                    .filter(|r| r.2 == Owner::Taken)
                    .map(|r| r.0)
                    .collect();
                let ref_pool_of = reference
                    .range(..=at)
                    .next_back()
                    .filter(|(_, v)| v.1 == Owner::Pool && at < v.0)
                    .map(|(&s, v)| (s, v.0));

                assert_eq!(idx.owned(at, len), ref_owned, "owned({at:#x}, {len:#x})");
                assert_eq!(idx.touches_owned(at, len), ref_touches_owned, "touches_owned({at:#x}, {len:#x})");
                assert_eq!(idx.touches_taken(at, len), ref_touches_taken, "touches_taken({at:#x}, {len:#x})");
                assert_eq!(idx.in_taken(at, len), ref_in_taken, "in_taken({at:#x}, {len:#x})");
                assert_eq!(idx.taken_meeting(at, len), ref_taken_meeting, "taken_meeting({at:#x}, {len:#x})");
                assert_eq!(idx.pool_range_of(at), ref_pool_of, "pool_range_of({at:#x})");
            }
            let ref_pools: Vec<(usize, usize)> = reference
                .iter()
                .filter(|(_, v)| v.1 == Owner::Pool)
                .map(|(&s, v)| (s, v.0))
                .collect();
            assert_eq!(idx.pool_ranges(), ref_pools);
        };

        check_all(&idx, &reference);

        {
            let mut t = idx.write();
            t.map.insert(0x5000, (0x8000, Owner::Pool));
            t.recompute_bounds();
            idx.fast.publish(&t);
            reference.insert(0x5000, (0x8000, Owner::Pool));
        }
        check_all(&idx, &reference);

        {
            let mut t = idx.write();
            assert!(t.insert_taken(0x2000, 0x3000));
            assert!(!t.insert_taken(0x2800, 0x3800));
            idx.fast.publish(&t);
            reference.insert(0x2000, (0x3000, Owner::Taken));
        }
        check_all(&idx, &reference);

        for &(s, e) in &[(0x1000, 0x2000), (0x4000, 0x5000), (usize::MAX - 0x10, usize::MAX)] {
            {
                let mut t = idx.write();
                assert!(t.insert_taken(s, e));
                idx.fast.publish(&t);
            }
            reference.insert(s, (e, Owner::Taken));
            check_all(&idx, &reference);
        }

        {
            let mut t = idx.write();
            t.map.remove(&0x5000);
            t.map.insert(0x5000, (0x6000, Owner::Pool));
            t.map.insert(0x7000, (0x8000, Owner::Pool));
            t.recompute_bounds();
            idx.fast.publish(&t);
            reference.remove(&0x5000);
            reference.insert(0x5000, (0x6000, Owner::Pool));
            reference.insert(0x7000, (0x8000, Owner::Pool));
        }
        check_all(&idx, &reference);

        for start in [0x1000, usize::MAX - 0x10, 0x2000, 0x4000] {
            {
                let mut t = idx.write();
                assert!(t.remove_taken(start).is_some());
                idx.fast.publish(&t);
            }
            reference.remove(&start);
            check_all(&idx, &reference);
        }
        {
            let mut t = idx.write();
            assert!(t.remove_taken(0x5000).is_none());
            assert_eq!(t.taken_count, 0);
            assert_eq!(t.taken_min, usize::MAX);
            assert_eq!(t.taken_max, 0);
        }
        check_all(&idx, &reference);
    }

    #[test]
    fn owned_index_concurrent_seqlock_stress() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicBool;

        const READERS: usize = 4;
        const ITERS: usize = 2_000;
        const POOL_BASE: usize = 0x5000_0000;
        const POOL_END: usize = 0x6000_0000;
        const GAP_ADDR: usize = 0x3000_0000;

        let idx = OwnedIndex::new();
        {
            let mut t = idx.write();
            t.map.insert(POOL_BASE, (POOL_END, Owner::Pool));
            t.recompute_bounds();
            idx.fast.publish(&t);
        }

        let done = AtomicBool::new(false);
        let start = Barrier::new(READERS + 1);
        let (idx_ref, done_ref, start_ref) = (&idx, &done, &start);

        std::thread::scope(|s| {
            for r in 0..READERS {
                s.spawn(move || {
                    start_ref.wait();
                    let mut n = 0usize;
                    while !done_ref.load(Acquire) || n < 64 {
                        assert!(idx_ref.owned(POOL_BASE + 0x1000, 0x1000));
                        assert!(idx_ref.touches_owned(POOL_END - 0x10, 0x100));
                        assert_eq!(idx_ref.pool_range_of(POOL_BASE + 0x2000), Some((POOL_BASE, POOL_END)));
                        assert!(!idx_ref.touches_taken(POOL_BASE, 0x1000));
                        assert!(!idx_ref.in_taken(POOL_BASE, 0x1000));

                        assert!(!idx_ref.owned(GAP_ADDR, 0x1000));
                        assert!(!idx_ref.touches_owned(GAP_ADDR, 0x1000));
                        assert!(!idx_ref.touches_taken(GAP_ADDR, 0x1000));
                        assert!(idx_ref.pool_range_of(GAP_ADDR).is_none());

                        let addr = 0x1000_0000 + ((n + r) & 31) * 0x1_0000;
                        let in_t = idx_ref.in_taken(addr, 0x1000);
                        if in_t {
                            assert!(idx_ref.pool_range_of(addr).is_none());
                        }
                        n += 1;
                    }
                });
            }

            s.spawn(move || {
                start_ref.wait();
                for step in 0..ITERS {
                    let slot = step & 31;
                    let base = 0x1000_0000 + slot * 0x1_0000;
                    {
                        let mut t = idx_ref.write();
                        if t.map.contains_key(&base) {
                            assert!(t.remove_taken(base).is_some());
                        } else {
                            assert!(t.insert_taken(base, base + 0x4000));
                        }
                        idx_ref.fast.publish(&t);
                    }
                }
                done_ref.store(true, Release);
            });
        });
    }

    #[test]
    fn exec_read_and_graphics_heap_snapshots_match_slow_path() {
        let make_region = |base: usize, len: usize, flags: u64, protect: u32| Region {
            base,
            len,
            kind: 0,
            flags,
            protect,
            counts: [const { AtomicU64::new(0) }; COUNTS],
        };

        let regions = vec![
            make_region(0x1000_0000, 0x1000_0000, GRAPHICS_HEAP, 0x2004),
            make_region(0x1200_0000, 0x0100_0000, GRAPHICS_HEAP, GPU_EXECUTE_READ | 0x404),
            make_region(0x2000_0000, 0x0400_0000, GRAPHICS_HEAP, 0x2004),
            make_region(0x3000_0000, 0x0200_0000, GRAPHICS_HEAP, 0x2004),
            make_region(0x4000_0000, 0x0200_0000, 0x183, 0x22004),
        ];
        let exec_snap: RangeSnapshot<HEAP_INLINE> = RangeSnapshot::new();
        let gfx_snap: RangeSnapshot<HEAP_INLINE> = RangeSnapshot::new();
        publish_exec_read(&exec_snap, &regions);
        publish_graphics_heap(&gfx_snap, &regions);

        assert_eq!(exec_snap.count.load(Acquire), 1);
        assert_eq!(gfx_snap.copy_u64(), Some(vec![(0x1000_0000, 0x2400_0000), (0x3000_0000, 0x3200_0000)]));

        for &(at, len) in &[
            (0x0FFF_FFFFusize, 1usize),
            (0x1000_0000, 0x100),
            (0x11FF_FFFF, 2),
            (0x1200_0000, 0),
            (0x1200_0000, 0x0100_0000),
            (0x1200_0000, 0x0100_0001),
            (0x12FF_FFFF, 0),
            (0x1300_0000, 0),
            (0x1FFF_F000, 0x2000),
            (0x23FF_F000, 0x2000),
            (0x3000_0000, 0x0200_0000),
            (0x4000_0000, 0x1000),
            (usize::MAX, 1),
        ] {
            let end = at.saturating_add(len.max(1));
            assert_eq!(
                exec_snap.contains_range(at, end, true),
                Some(in_execute_read_slow(&regions, at, end)),
                "exec_read({at:#x}, {len:#x})"
            );
            let mut gh: Vec<(usize, usize)> = regions
                .iter()
                .filter(|r| r.flags == GRAPHICS_HEAP)
                .map(|r| (r.base, r.len))
                .collect();
            gh.sort_unstable();
            let mut reached = at;
            for (b, n) in gh {
                if b <= reached && b.saturating_add(n) > reached {
                    reached = b.saturating_add(n);
                }
            }
            let slow_gfx = reached >= end;
            let fast_gfx = if at >= end {
                true
            } else {
                gfx_snap.contains_range(at, end, false).unwrap()
            };
            assert_eq!(fast_gfx, slow_gfx, "graphics_heap({at:#x}..{end:#x})");
        }

        let mut shadowed = regions;
        shadowed.push(make_region(0x1210_0000, 0x0010_0000, GRAPHICS_HEAP, 0x2004));
        publish_exec_read(&exec_snap, &shadowed);
        assert_eq!(exec_snap.count.load(Acquire), usize::MAX);
        assert_eq!(exec_snap.contains_range(0x1200_0000, 0x1200_0100, true), None);

        let mut equal_overlap = vec![
            make_region(0x5000_0000, 0x1000, GRAPHICS_HEAP, GPU_EXECUTE_READ),
            make_region(0x5000_0800, 0x1000, GRAPHICS_HEAP, 0x2004),
        ];
        publish_exec_read(&exec_snap, &equal_overlap);
        assert_eq!(exec_snap.count.load(Acquire), usize::MAX);
        equal_overlap.pop();
        publish_exec_read(&exec_snap, &equal_overlap);
        assert_eq!(exec_snap.count.load(Acquire), 1);
        assert_eq!(exec_snap.contains_range(0x5000_0000, 0x5000_1000, true), Some(true));

        let many_gfx: Vec<Region> = (0..=HEAP_INLINE)
            .map(|i| make_region((i + 1) * 0x1000_0000, 0x1000, GRAPHICS_HEAP, 0x2004))
            .collect();
        publish_graphics_heap(&gfx_snap, &many_gfx);
        assert_eq!(gfx_snap.count.load(Acquire), usize::MAX);
        assert_eq!(gfx_snap.contains_range(0x1000_0000, 0x1000_0100, false), None);
        assert_eq!(gfx_snap.copy_u64(), None);
    }

    #[test]
    fn range_snapshot_concurrent_publish_never_tears() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicBool;

        const READERS: usize = 4;
        let snap: RangeSnapshot<4> = RangeSnapshot::new();
        let set_a = [(0x1000usize, 0x2000usize), (0x3000, 0x4000)];
        let set_b = [(0x5000usize, 0x6000usize), (0x7000, 0x8000), (0x9000, 0xA000)];
        snap.publish(Some(&set_a));

        let done = AtomicBool::new(false);
        let start = Barrier::new(READERS + 1);
        let (snap_ref, done_ref, start_ref) = (&snap, &done, &start);

        std::thread::scope(|s| {
            for _ in 0..READERS {
                s.spawn(move || {
                    start_ref.wait();
                    while !done_ref.load(Acquire) {
                        if let Some(runs) = snap_ref.copy_u64() {
                            let is_a = runs == [(0x1000, 0x2000), (0x3000, 0x4000)];
                            let is_b = runs == [(0x5000, 0x6000), (0x7000, 0x8000), (0x9000, 0xA000)];
                            assert!(is_a || is_b, "torn RangeSnapshot observed: {runs:?}");
                        }
                        if let Some(hit_gap) = snap_ref.contains_range(0x2400, 0x2500, true) {
                            assert!(!hit_gap);
                        }
                    }
                });
            }
            s.spawn(move || {
                start_ref.wait();
                for i in 0..5_000usize {
                    match i % 3 {
                        0 => snap_ref.publish(Some(&set_a)),
                        1 => snap_ref.publish(Some(&set_b)),
                        _ => snap_ref.publish(None),
                    }
                }
                snap_ref.publish(Some(&set_a));
                done_ref.store(true, Release);
            });
        });
        assert_eq!(snap.copy_u64(), Some(vec![(0x1000, 0x2000), (0x3000, 0x4000)]));
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_owned_and_exec_read_vs_rwlock() {
        use std::time::Instant;

        let idx = OwnedIndex::new();
        let old_owned: RwLock<BTreeMap<usize, (usize, Owner)>> = RwLock::new(BTreeMap::new());
        {
            let mut t = idx.write();
            let mut old = old_owned.write().unwrap();
            t.map.insert(0x5_0000_0000, (0x5_4000_0000, Owner::Pool));
            old.insert(0x5_0000_0000, (0x5_4000_0000, Owner::Pool));
            for i in 0..256usize {
                let b = 0x2_0000_0000 + i * 0x20_0000;
                assert!(t.insert_taken(b, b + 0x10_0000));
                old.insert(b, (b + 0x10_0000, Owner::Taken));
            }
            t.recompute_bounds();
            idx.fast.publish(&t);
        }

        let fast_probes = [
            (0x1_2340_0000usize, 0x1000usize),
            (0x3_4560_0000usize, 0x1000usize),
            (0x5_1234_0000usize, 0x4000usize),
            (0x4_0000_1000usize, 0x2000usize),
        ];
        let in_span_probes = [
            (0x2_0000_0000usize, 0x1000usize),
            (0x2_0010_4000usize, 0x1000usize),
            (0x2_0020_8000usize, 0x2000usize),
            (0x2_1000_0000usize, 0x4000usize),
        ];
        let threads = 8usize;
        let iters = 1_000_000usize;

        for (label, probes) in [
            ("early-out (1 pool + outside taken span)", fast_probes),
            ("in-span fallback (inside 256-taken span)", in_span_probes),
        ] {
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| {
                        let mut hits = 0usize;
                        for i in 0..iters {
                            let (at, len) = probes[i & 3];
                            let end = at.saturating_add(len.max(1));
                            let ok = old_owned
                                .read()
                                .unwrap()
                                .range(..=at)
                                .next_back()
                                .is_some_and(|(_, v)| end <= v.0);
                            hits += usize::from(ok);
                        }
                        std::hint::black_box(hits);
                    });
                }
            });
            let old_dt = t0.elapsed();

            let t1 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..threads {
                    s.spawn(|| {
                        let mut hits = 0usize;
                        for i in 0..iters {
                            let (at, len) = probes[i & 3];
                            hits += usize::from(idx.owned(at, len));
                        }
                        std::hint::black_box(hits);
                    });
                }
            });
            let new_dt = t1.elapsed();

            eprintln!(
                "8T x {iters} owned() [{label}]: old(RwLock+BTreeMap)={:.2} ms -> new(OwnedIndex seqlock)={:.2} ms, speedup={:.2}x",
                old_dt.as_secs_f64() * 1e3,
                new_dt.as_secs_f64() * 1e3,
                old_dt.as_secs_f64() / new_dt.as_secs_f64(),
            );
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_range_set_vs_rwlock() {
        use std::time::Instant;

        let ranges = [
            (0x1_0000_0000usize, 0x4000_0000usize),
            (0x2_0000_0000usize, 0x4000_0000usize),
            (0x3_0000_0000usize, 0x4000_0000usize),
            (0x4_0000_0000usize, 0x4000_0000usize),
        ];
        let old: RwLock<Vec<(usize, usize)>> = RwLock::new(ranges.to_vec());
        let new: RangeSet<HEAP_INLINE> = RangeSet::new();
        for &(b, n) in &ranges {
            new.add(b, n);
        }

        let probes = [
            (0x1_1234_0000usize, 0x1000usize),
            (0x4_2000_0000usize, 0x4000usize),
            (0x9_0000_0000usize, 0x1000usize),
            (0x3_3FFF_F000usize, 0x1000usize),
        ];
        let threads = 8usize;
        let iters = 1_000_000usize;

        let t0 = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let mut hits = 0usize;
                    for i in 0..iters {
                        let (at, len) = probes[i & 3];
                        let end = at.saturating_add(len.max(1));
                        let ok = old
                            .read()
                            .unwrap()
                            .iter()
                            .any(|&(b, n)| b <= at && end <= b + n);
                        hits += usize::from(ok);
                    }
                    std::hint::black_box(hits);
                });
            }
        });
        let old_dt = t0.elapsed();

        let t1 = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let mut hits = 0usize;
                    for i in 0..iters {
                        let (at, len) = probes[i & 3];
                        hits += usize::from(new.contains(at, len));
                    }
                    std::hint::black_box(hits);
                });
            }
        });
        let new_dt = t1.elapsed();

        eprintln!(
            "8T x {iters} queries (4 committed heaps): old(RwLock)={:.2} ms -> new(RangeSet)={:.2} ms, speedup={:.2}x",
            old_dt.as_secs_f64() * 1e3,
            new_dt.as_secs_f64() * 1e3,
            old_dt.as_secs_f64() / new_dt.as_secs_f64(),
        );
    }
}

#[cfg(test)]
mod clamp_tests {
    use super::*;

    #[test]
    fn clamp_excludes_neighboring_taken_and_prefers_64k_then_4k() {
        let mut map = BTreeMap::new();
        map.insert(0x1000_1000, (0x1002_0000, Owner::Taken));
        map.insert(0x1010_0000, (0x1010_4000, Owner::Taken));
        assert_eq!(
            clamp_in_map(&map, 0x1005_0100, 0x1005_0200, 0x1000_0000, 0x40_0000),
            Some((0x1002_0000, 0x000e_0000))
        );

        let mut tight = BTreeMap::new();
        tight.insert(0x2000_0000, (0x2000_2000, Owner::Taken));
        tight.insert(0x2000_5000, (0x2000_6000, Owner::Taken));
        assert_eq!(
            clamp_in_map(&tight, 0x2000_2200, 0x2000_2400, 0x2000_0000, 0x40_0000),
            Some((0x2000_2000, 0x3000))
        );
    }

    #[test]
    fn clamp_returns_none_when_ask_itself_intersects_taken() {
        let mut map = BTreeMap::new();
        map.insert(0x3000_4000, (0x3000_8000, Owner::Taken));
        assert_eq!(
            clamp_in_map(&map, 0x3000_3000, 0x3000_5000, 0x3000_0000, 0x40_0000),
            None
        );
        assert_eq!(
            clamp_in_map(&map, 0x3000_5000, 0x3000_6000, 0x3000_0000, 0x40_0000),
            None
        );
    }

    #[test]
    fn guard_not_taken_keeps_take_out_until_the_copy_finishes() {
        let index = OwnedIndex::new();
        {
            let mut owned = index.write();
            assert!(owned.insert_taken(0x1000, 0x2000));
            index.fast.publish(&owned);
        }

        let guard = index.guard_not_taken(0x3000, 0x1000).unwrap();
        assert!(index.table.try_write().is_err());
        drop(guard);
        assert!(index.table.try_write().is_ok());
        assert!(index.guard_not_taken(0x1800, 0x1000).is_none());
    }

    #[test]
    fn clamp_fallback_preserves_view_alignment_and_buffer_size() {
        let mut map = BTreeMap::new();
        map.insert(0x3000_0548, (0x3000_0590, Owner::Taken));
        map.insert(0x3000_1050, (0x3000_1080, Owner::Taken));

        let (start, len) =
            clamp_in_map(&map, 0x3000_0800, 0x3000_0900, 0x3000_0000, 0x4000).unwrap();
        assert_eq!(start, 0x3000_0000);
        assert_eq!(len, 0x1_0000);
        assert_eq!(start & 0xFFF, 0);
        assert_eq!(len & 0xFFFF, 0);
    }

    #[test]
    fn clamp_and_overlap_classification_use_the_same_map_snapshot() {
        let mut map = BTreeMap::new();
        map.insert(0x3000_4000, (0x3000_8000, Owner::Taken));

        let (clamped, over_taken) =
            clamp_window_in_map(&map, 0x3000_2000, 0x3000_3000, 0x3000_0000, 0x40_0000);
        assert_eq!(clamped, Some((0x3000_0000, 0x4000)));
        assert!(!over_taken);

        let (clamped, over_taken) =
            clamp_window_in_map(&map, 0x3000_5000, 0x3000_6000, 0x3000_0000, 0x40_0000);
        assert_eq!(clamped, None);
        assert!(over_taken);

        let (clamped, over_taken) = clamp_window_in_map(
            &BTreeMap::new(),
            0x3000_2000,
            0x3000_3000,
            0x3000_0000,
            0x40_0000,
        );
        assert_eq!(clamped, None);
        assert!(!over_taken);
    }

    #[test]
    fn clamp_near_the_top_of_the_address_space_does_not_overflow() {
        let mut map = BTreeMap::new();
        map.insert(0x1000, (0x2000, Owner::Taken));
        let start = usize::MAX - 0xFFF;
        assert_eq!(
            clamp_in_map(
                &map,
                usize::MAX - 0x100,
                usize::MAX - 0x80,
                start,
                0x40_0000
            ),
            Some((start, usize::MAX - start))
        );
        map.insert(start - 0x1000, (start + 0x10, Owner::Taken));
        assert_eq!(
            clamp_in_map(
                &map,
                usize::MAX - 0x100,
                usize::MAX - 0x80,
                start,
                0x40_0000
            ),
            Some((start, usize::MAX - start))
        );
    }
}
