use std::collections::{BTreeSet, HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed};
use std::sync::atomic::{Ordering::Release, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use super::{KIND_SHIFT, MIP, PLACED, Record, View, view_at};
use crate::object::This;

const BLOCK: u32 = 256;
const IDLE_FRAMES: u64 = 4;
const SWEEP_FRAMES: u64 = 4;
const FRAMED_MOST: usize = 1 << 15;
const LOG: usize = 1 << 18;
const MET_LOOK: u64 = 4096;
const BUFFER: u32 = 1;

#[repr(align(64))]
struct Apart<T>(T);

impl<T> std::ops::Deref for Apart<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

struct Heap {
    _heap: ID3D12DescriptorHeap,
    copies: Option<Arc<super::host::CopySource>>,
    cpu: usize,
    step: usize,
    base: u32,
    slots: u32,
    next: Apart<AtomicU32>,
    shifts: Option<Arc<super::host::Shifts>>,
    free: Apart<Mutex<Vec<u32>>>,
    owner: Box<[AtomicU64]>,
    framed: Box<[AtomicPtr<Framed>]>,
}
unsafe impl Send for Heap {}
unsafe impl Sync for Heap {}

static REGION: Apart<OnceLock<Heap>> = Apart(OnceLock::new());

pub(crate) fn use_region(
    heap: &ID3D12DescriptorHeap,
    cpu: usize,
    step: u32,
    base: u32,
    slots: u32,
    shifts: Option<Arc<super::host::Shifts>>,
    copies: Option<Arc<super::host::CopySource>>,
) {
    let made = REGION.set(Heap {
        _heap: heap.clone(),
        copies,
        cpu: cpu + base as usize * step as usize,
        step: step as usize,
        next: Apart(AtomicU32::new(0)),
        shifts,
        free: Apart(Mutex::new(Vec::new())),
        base,
        slots,
        owner: (0..slots).map(|_| AtomicU64::new(0)).collect(),
        framed: (0..slots).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect(),
    });
    if made.is_err() {
        tracing::warn!("staged views: a second shader-visible view heap, the lists of its tables name single slots, not staged views");
    }
}

pub(crate) fn region_in(heap: &ID3D12DescriptorHeap) -> bool {
    REGION.get().is_some_and(|r| windows::core::Interface::as_raw(&r._heap) == windows::core::Interface::as_raw(heap))
}

fn heap() -> Option<&'static Heap> {
    REGION.get()
}

pub(crate) fn numbered(index: u32) -> Option<usize> {
    let heap = heap()?;
    index.checked_sub(heap.base).filter(|&n| n < heap.slots).map(|n| n as usize)
}

fn writing(heap: &Heap, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
    heap.copies.as_ref().and_then(|c| c.at(heap.base + slot)).unwrap_or_else(|| cpu(heap, slot))
}

fn publish(heap: &Heap, slot: u32, content: Option<super::host::Source>) {
    if let Some(c) = &heap.copies {
        c.publish(heap.base + slot, cpu(heap, slot), content);
    }
}

fn cpu(heap: &Heap, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.cpu + slot as usize * heap.step }
}

pub(crate) struct Staged {
    slot: u32,
    index: u32,
    resource: Option<ID3D12Resource>,
    #[cfg(feature = "diagnostics")]
    why: u8,
}
unsafe impl Send for Staged {}
unsafe impl Sync for Staged {}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(heap) = heap() {
            heap.free.lock().unwrap_or_else(|e| e.into_inner()).push(self.slot);
        }
        if let Some(resource) = self.resource.take() {
            crate::host::retire_release(0, resource);
        }
    }
}

struct RangeFilter {
    min: AtomicU64,
    max: AtomicU64,
    bloom: [AtomicU64; 4],
    wide: AtomicBool,
}

impl RangeFilter {
    const BLOCK_SHIFT: u32 = 16;
    const BLOOM_MAX_BLOCKS: u64 = 8;
    const QUERY_MAX_BLOCKS: u64 = 64;

    const fn new() -> Self {
        Self {
            min: AtomicU64::new(u64::MAX),
            max: AtomicU64::new(0),
            bloom: [const { AtomicU64::new(0) }; 4],
            wide: AtomicBool::new(false),
        }
    }

    #[inline]
    fn block_bit(block: u64) -> (usize, u64) {
        let h = block.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56;
        ((h >> 6) as usize, 1u64 << (h & 63))
    }

    fn record(&self, start: u64, end: u64) {
        if end <= start {
            return;
        }
        if start < self.min.load(SeqCst) {
            self.min.fetch_min(start, SeqCst);
        }
        if end > self.max.load(SeqCst) {
            self.max.fetch_max(end, SeqCst);
        }
        let first = start >> Self::BLOCK_SHIFT;
        let last = (end - 1) >> Self::BLOCK_SHIFT;
        if last - first >= Self::BLOOM_MAX_BLOCKS {
            if !self.wide.load(SeqCst) {
                self.wide.store(true, SeqCst);
            }
            return;
        }
        if self.wide.load(Relaxed) {
            return;
        }
        for b in first..=last {
            let (word, bit) = Self::block_bit(b);
            if self.bloom[word].load(SeqCst) & bit == 0 {
                self.bloom[word].fetch_or(bit, SeqCst);
            }
        }
    }

    fn may_meet(&self, start: u64, end: u64) -> bool {
        if self.min.load(SeqCst) >= end || self.max.load(SeqCst) <= start {
            return false;
        }
        if self.wide.load(SeqCst) {
            return true;
        }
        let first = start >> Self::BLOCK_SHIFT;
        let last = (end - 1) >> Self::BLOCK_SHIFT;
        if last - first >= Self::QUERY_MAX_BLOCKS {
            return true;
        }
        for b in first..=last {
            let (word, bit) = Self::block_bit(b);
            if self.bloom[word].load(SeqCst) & bit != 0 {
                return true;
            }
        }
        false
    }
}

pub(crate) struct FrameSet {
    serial: u64,
    filter: RangeFilter,
    inner: Mutex<SetInner>,
}
unsafe impl Send for FrameSet {}
unsafe impl Sync for FrameSet {}

fn ranged_framed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_STAGE_RANGED_FRAMED");
        tracing::info!(
            on,
            "staged views: a range index for views of per-frame memory (LEILA_STAGE_RANGED_FRAMED)"
        );
        on
    })
}

#[derive(Default)]
struct SetInner {
    slots: Vec<u32>,
    resources: Vec<ID3D12Resource>,
    ranges: Vec<(u64, u64, u32)>,
    framed: Vec<Arc<Framed>>,
    ranged: Ranged<u32, u64>,
}

impl SetInner {
    fn range_add(&mut self, slot: u32, serial: u64, range: (u64, u64)) {
        self.ranged.insert(slot, serial, range.0, range.1);
    }

    fn clear_meeting_ranged(&self, owners: &[AtomicU64], start: u64, end: u64) -> (u64, u64) {
        self.ranged.meeting(start, end, |slot, &serial| {
            if owners
                .get(slot as usize)
                .is_some_and(|owner| owner.compare_exchange(serial, 0, AcqRel, Relaxed).is_ok())
            {
                moved_now();
                count(N::Cleared);
            }
        })
    }
}

static SETS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static SERIALS: AtomicU64 = AtomicU64::new(1);
static OPEN_SETS: Mutex<Vec<Weak<FrameSet>>> = Mutex::new(Vec::new());
static FRAMED_FROM: AtomicU64 = AtomicU64::new(u64::MAX);
static FRAMED_TO: AtomicU64 = AtomicU64::new(0);

impl FrameSet {
    fn new() -> Arc<Self> {
        SETS[0].fetch_add(1, Relaxed);
        let set = Arc::new(FrameSet {
            serial: SERIALS.fetch_add(1, Relaxed),
            filter: RangeFilter::new(),
            inner: Mutex::default(),
        });
        let mut open = OPEN_SETS.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|s| s.strong_count() > 0);
        open.push(Arc::downgrade(&set));
        set
    }

    fn add(&self, heap: &Heap, framed: Framed, resource: Option<ID3D12Resource>) -> (Arc<Framed>, u32) {
        use windows::core::Interface;
        let slot = framed.slot;
        let range = framed.range;
        if range.0 < FRAMED_FROM.load(SeqCst) {
            FRAMED_FROM.fetch_min(range.0, SeqCst);
        }
        if range.1 > FRAMED_TO.load(SeqCst) {
            FRAMED_TO.fetch_max(range.1, SeqCst);
        }
        self.filter.record(range.0, range.1);
        let framed = Arc::new(framed);
        heap.framed[slot as usize].store(Arc::as_ptr(&framed).cast_mut(), Release);
        heap.owner[slot as usize].store(self.serial, Release);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.slots.push(slot);
        if let Some(resource) = resource
            && !inner.resources.iter().any(|r| r.as_raw() == resource.as_raw())
        {
            inner.resources.push(resource);
        }
        if ranged_framed() {
            inner.range_add(slot, self.serial, range);
        } else {
            inner.ranges.push((range.0, range.1, slot));
        }
        inner.framed.push(framed.clone());
        (framed, inner.framed.len() as u32 - 1)
    }

    fn may_meet(&self, start: u64, end: u64) -> bool {
        self.filter.may_meet(start, end)
    }

    #[cfg(feature = "diagnostics")]
    fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).slots.len()
    }
}

impl Drop for FrameSet {
    fn drop(&mut self) {
        let inner = std::mem::take(self.inner.get_mut().unwrap_or_else(|e| e.into_inner()));
        SETS[0].fetch_sub(1, Relaxed);
        if let Some(heap) = heap() {
            for &slot in &inner.slots {
                heap.owner[slot as usize].store(0, Release);
            }
        }
        retire(Ended::Set(inner));
    }
}

pub(crate) struct Framed {
    view: View,
    is_texture: bool,
    slot: u32,
    index: u32,
    range: (u64, u64),
    stamp: u64,
    resolved: Option<Resolved>,
    #[cfg(feature = "diagnostics")]
    why: u8,
}

struct Order {
    serial: u64,
    live: BTreeSet<u64>,
    ended: VecDeque<(u64, Ended)>,
}

static ORDER: Mutex<Order> = Mutex::new(Order { serial: 0, live: BTreeSet::new(), ended: VecDeque::new() });

impl Order {
    fn retire_batch(&mut self, ended: impl IntoIterator<Item = Ended>) -> Vec<Ended> {
        let stamp = self.serial;
        for ended in ended {
            count(match ended {
                Ended::Kept(_) => N::EndedViews,
                Ended::Set(_) => N::EndedSets,
            });
            self.ended.push_back((stamp, ended));
        }
        self.ready()
    }

    fn ready(&mut self) -> Vec<Ended> {
        let oldest = self.live.first().copied().unwrap_or(u64::MAX);
        let mut ready = Vec::new();
        while self.ended.front().is_some_and(|(stamp, _)| *stamp < oldest) {
            if let Some((_, ended)) = self.ended.pop_front() {
                ready.push(ended);
            }
        }
        ready
    }
}

enum Ended {
    Kept(#[allow(dead_code)] Arc<Kept>),
    Set(SetInner),
}
unsafe impl Send for Ended {}

impl Drop for Ended {
    fn drop(&mut self) {
        let Ended::Set(inner) = self else { return };
        let SetInner { slots, resources, framed, .. } = std::mem::take(inner);
        SETS[2].fetch_add(1, Relaxed);
        SETS[3].fetch_add(slots.len() as u64, Relaxed);
        if let Some(heap) = heap()
            && !slots.is_empty()
        {
            for f in &framed {
                super::host::null_for(&f.view, cpu(heap, f.slot));
                super::host::write_shift(heap.shifts.as_deref(), f.index, 0);
            }
            for &slot in &slots {
                heap.framed[slot as usize].store(std::ptr::null_mut(), Relaxed);
            }
            heap.free.lock().unwrap_or_else(|e| e.into_inner()).extend(slots);
        }
        drop(framed);
        for resource in resources {
            crate::host::retire_release(0, resource);
        }
    }
}

fn retire(ended: Ended) {
    retire_all(std::iter::once(ended));
}

fn retire_all(ended: impl IntoIterator<Item = Ended>) {
    let ready = {
        let mut order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
        let ready = order.retire_batch(ended);
        if order.ended.len() > WAITING_MOST {
            static ONCE: std::sync::Once = std::sync::Once::new();
            let age = order.serial - order.live.first().copied().unwrap_or(order.serial);
            ONCE.call_once(|| {
                tracing::warn!(
                    waiting = order.ended.len(),
                    lists = age,
                    "staged views: ended views and sets wait for a list made live that many lists ago, their slots \
                     are not given back while it is live"
                )
            });
        }
        ready
    };
    let_go(ready);
}

fn let_go(ready: Vec<Ended>) {
    if ready.len() >= REAPED_FROM {
        crate::host::reap_now(0, ready);
    } else {
        drop(ready);
    }
}

const REAPED_FROM: usize = 32;

const WAITING_MOST: usize = 1 << 16;

#[derive(Default)]
pub(crate) struct Live(u64);

impl Live {
    pub(crate) fn begin(&mut self) -> u64 {
        if self.0 == 0 {
            let mut order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
            order.serial += 1;
            self.0 = order.serial;
            let serial = self.0;
            order.live.insert(serial);
        }
        self.0
    }

    pub(crate) fn serial(&self) -> u64 {
        self.0
    }

    pub(crate) fn end(&mut self) {
        if self.0 == 0 {
            return;
        }
        let ready = {
            let mut order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
            order.live.remove(&self.0);
            order.ready()
        };
        self.0 = 0;
        let_go(ready);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.end();
    }
}

static SEQ: AtomicU64 = AtomicU64::new(0);
static CHANGES: Mutex<VecDeque<(u64, u64, u64)>> = Mutex::new(VecDeque::new());

pub(crate) fn changed(start: u64, end: u64) {
    if end <= start {
        return;
    }
    {
        let mut log = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
        let seq = SEQ.fetch_add(1, SeqCst) + 1;
        log_change(&mut log, (seq, start, end));
    }
    if let Some(ranged) = RANGED.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let (looked, searched) = ranged.meeting(start, end, |i, &generation| {
            if let Some(e) = entry_made(i) {
                let key = e.key.load(Acquire);
                if answers(key, generation) && e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_ok() {
                    moved_now();
                    count(N::Cleared);
                }
            }
        });
        count_n(N::Looked, looked);
        count_n(N::Searched, searched);
    }
    if let Some(ranged) = RANGED_ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let (looked, searched) = ranged.meeting(start, end, |i, &generation| {
            if let Some(e) = PLACED_TABLE.made(i) {
                let key = e.key.load(Acquire);
                if answers(key, generation) && e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_ok() {
                    moved_now();
                    count(N::Cleared);
                }
            }
        });
        count_n(N::LookedPlaced, looked);
        count_n(N::Searched, searched);
    }
    if let Some(ranged) = RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let (looked, searched) = ranged.meeting(start, end, |_, kept| {
            if !kept.met.swap(true, AcqRel) {
                moved_now();
                count(N::MetPlaced);
            }
        });
        count_n(N::LookedPlaced, looked);
        count_n(N::Searched, searched);
    }
    if FRAMED_FROM.load(SeqCst) >= end || FRAMED_TO.load(SeqCst) <= start {
        count(N::PastFrames);
        return;
    }
    let Some(heap) = heap() else { return };
    if ranged_framed() {
        let mut stack_sets: [Option<Arc<FrameSet>>; 16] = [const { None }; 16];
        let mut stack_len = 0usize;
        let mut spill: Vec<Arc<FrameSet>> = Vec::new();
        {
            let open = OPEN_SETS.lock().unwrap_or_else(|e| e.into_inner());
            for weak in open.iter() {
                if let Some(set) = weak.upgrade() {
                    if stack_len < stack_sets.len() {
                        stack_sets[stack_len] = Some(set);
                        stack_len += 1;
                    } else {
                        spill.push(set);
                    }
                }
            }
        }
        for set in stack_sets[..stack_len].iter().flatten().chain(&spill) {
            if !set.may_meet(start, end) {
                continue;
            }
            let inner = set.inner.lock().unwrap_or_else(|e| e.into_inner());
            let (looked, searched) = inner.clear_meeting_ranged(&heap.owner, start, end);
            count_n(N::LookedFramed, looked);
            count_n(N::Searched, searched);
        }
        return;
    }
    let mut stack_sets: [Option<Arc<FrameSet>>; 16] = [const { None }; 16];
    let mut stack_len = 0usize;
    let mut spill: Vec<Arc<FrameSet>> = Vec::new();
    {
        let open = OPEN_SETS.lock().unwrap_or_else(|e| e.into_inner());
        for weak in open.iter() {
            if let Some(set) = weak.upgrade() {
                if stack_len < stack_sets.len() {
                    stack_sets[stack_len] = Some(set);
                    stack_len += 1;
                } else {
                    spill.push(set);
                }
            }
        }
    }
    for set in stack_sets[..stack_len].iter().flatten().chain(&spill) {
        if !set.may_meet(start, end) {
            continue;
        }
        let inner = set.inner.lock().unwrap_or_else(|e| e.into_inner());
        count_n(N::LookedFramed, inner.ranges.len() as u64);
        for &(from, to, slot) in &inner.ranges {
            if from < end
                && start < to
                && heap.owner[slot as usize].compare_exchange(set.serial, 0, AcqRel, Relaxed).is_ok()
            {
                moved_now();
                count(N::Cleared);
            }
        }
    }
}

static MOVED: AtomicU64 = AtomicU64::new(0);

fn moved_now() {
    MOVED.fetch_add(1, Release);
}

pub(crate) fn moved() -> u64 {
    MOVED.load(Acquire)
}

pub(crate) fn seq() -> u64 {
    SEQ.load(SeqCst)
}

pub(crate) fn changes_in(after: u64, upto: u64) -> Option<Vec<(u64, u64)>> {
    if upto <= after {
        return Some(Vec::new());
    }
    changes_from(&CHANGES.lock().unwrap_or_else(|e| e.into_inner()), after, upto)
}

fn log_change(log: &mut VecDeque<(u64, u64, u64)>, change: (u64, u64, u64)) {
    if log.len() == LOG {
        log.pop_front();
    }
    log.push_back(change);
}

fn changes_from(log: &VecDeque<(u64, u64, u64)>, after: u64, upto: u64) -> Option<Vec<(u64, u64)>> {
    if upto <= after {
        return Some(Vec::new());
    }
    let first = log.front()?.0;
    if first > after + 1 {
        return None;
    }
    let start = usize::try_from(after + 1 - first).unwrap_or(log.len()).min(log.len());
    let end = usize::try_from(upto.saturating_sub(first).saturating_add(1))
        .unwrap_or(log.len())
        .min(log.len());
    debug_assert!(start == end || (log[start].0 == after + 1 && log[end - 1].0 <= upto));
    Some(log.range(start..end).rev().map(|c| (c.1, c.2)).collect())
}

pub(crate) type Resolved = (Arc<crate::shadow::Shadow>, u64, u64);

pub(crate) type Answer<'a> = ((&'a Arc<crate::shadow::Shadow>, u64, u64), u64, (u64, u64));

pub(crate) fn met_since(stamp: u64, range: (u64, u64)) -> bool {
    met_in(&CHANGES.lock().unwrap_or_else(|e| e.into_inner()), stamp, range)
}

fn met_in(log: &VecDeque<(u64, u64, u64)>, stamp: u64, (start, end): (u64, u64)) -> bool {
    log.back().is_some_and(|c| c.0.saturating_sub(stamp) > MET_LOOK)
        || log.front().is_some_and(|c| c.0 > stamp + 1)
        || log.iter().rev().take_while(|c| c.0 > stamp).any(|c| c.1 < end && start < c.2)
}

#[derive(Default)]
pub(crate) struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        let (words, mut tail) = bytes.as_chunks::<8>();
        if !words.is_empty() {
            self.write_usize(bytes.len());
            for &word in words {
                self.write_u64(u64::from_ne_bytes(word));
            }
            if let Some((slot, rest)) = tail.split_first_chunk::<4>() {
                self.write_u32(u32::from_ne_bytes(*slot));
                tail = rest;
            }
        }
        for &b in tail {
            self.write_u64(u64::from(b));
        }
    }
    fn write_u64(&mut self, x: u64) {
        let h = (self.0 ^ x ^ (x >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = h ^ (h >> 29);
    }
    fn write_usize(&mut self, x: usize) {
        self.write_u64(x as u64);
    }
    fn write_u32(&mut self, x: u32) {
        self.write_u64(u64::from(x));
    }
    fn write_u8(&mut self, x: u8) {
        self.write_u64(u64::from(x));
    }
}

pub(crate) struct Kept {
    staged: Staged,
    view: View,
    is_texture: bool,
    key: u64,
    range: Option<(u64, u64)>,
    stamp: u64,
    met: AtomicBool,
    resolved: Option<Resolved>,
    texture: Option<super::host::TextureUse>,
    used: AtomicU64,
}

impl Drop for Kept {
    fn drop(&mut self) {
        if let Some(heap) = heap() {
            let at = cpu(heap, self.staged.slot);
            super::host::null_for_gone(&self.view, at, self.staged.resource.as_ref());
            super::host::write_shift(heap.shifts.as_deref(), self.staged.index, 0);
        }
    }
}

#[derive(Default)]
struct Entry {
    key: AtomicU64,
    used: AtomicU64,
    kept: Mutex<Option<Arc<Kept>>>,
    view: AtomicPtr<Kept>,
    generation: AtomicU32,
}
const PAGE: usize = 1 << 12;
const PAGES: usize = 1 << 10;

struct Table([OnceLock<Box<[Entry]>>; PAGES]);

impl Table {
    fn entry(&self, i: u32) -> Option<&Entry> {
        let page = self.0.get(i as usize / PAGE)?.get_or_init(|| (0..PAGE).map(|_| Entry::default()).collect());
        page.get(i as usize % PAGE)
    }

    fn made(&self, i: u32) -> Option<&Entry> {
        self.0.get(i as usize / PAGE)?.get()?.get(i as usize % PAGE)
    }
}

static TABLE: Table = Table([const { OnceLock::new() }; PAGES]);
static PLACED_TABLE: Table = Table([const { OnceLock::new() }; PAGES]);
const TEXTURE: u32 = 1 << 31;

fn entry(i: u32) -> Option<&'static Entry> {
    TABLE.entry(i)
}

fn entry_made(i: u32) -> Option<&'static Entry> {
    TABLE.made(i)
}

#[inline]
pub(crate) fn near(i: u32) {
    if let Some(entry) = entry_made(i) {
        crate::listahead::fetch(entry, size_of::<Entry>());
    }
}

fn answers(key: u64, generation: u32) -> bool {
    key != 0 && (key >> 32) as u32 & !TEXTURE == generation
}

struct Ranged<K, T> {
    by_id: HashMap<K, (T, u64, u64), BuildHasherDefault<KeyHasher>>,
    by_start: Vec<BTreeSet<(u64, K)>>,
    near: HashMap<(usize, u64), u32, BuildHasherDefault<KeyHasher>>,
}

impl<K, T> Default for Ranged<K, T> {
    fn default() -> Self {
        Ranged { by_id: HashMap::default(), by_start: Vec::new(), near: HashMap::default() }
    }
}

impl<K: Copy + Ord + std::hash::Hash + Default, T> Ranged<K, T> {
    fn class(from: u64, to: u64) -> usize {
        (u64::BITS - to.saturating_sub(from).max(1).leading_zeros()) as usize
    }

    fn blocks(class: usize, from: u64, to: u64) -> (u64, u64) {
        let block = |at: u64| at.checked_shr(class as u32).unwrap_or(0);
        (block(from), block(to.saturating_sub(1).max(from)))
    }

    fn insert(&mut self, id: K, with: T, from: u64, to: u64) -> Option<T> {
        let was = self.remove(id);
        let class = Self::class(from, to);
        if self.by_start.len() <= class {
            self.by_start.resize_with(class + 1, BTreeSet::new);
        }
        self.by_start[class].insert((from, id));
        let (first, last) = Self::blocks(class, from, to);
        for block in first..=last {
            *self.near.entry((class, block)).or_default() += 1;
        }
        self.by_id.insert(id, (with, from, to));
        was
    }

    fn remove(&mut self, id: K) -> Option<T> {
        let (with, from, to) = self.by_id.remove(&id)?;
        let class = Self::class(from, to);
        self.by_start[class].remove(&(from, id));
        let (first, last) = Self::blocks(class, from, to);
        for block in first..=last {
            if let Some(n) = self.near.get_mut(&(class, block)) {
                *n -= 1;
                if *n == 0 {
                    self.near.remove(&(class, block));
                }
            }
        }
        Some(with)
    }

    fn meeting(&self, start: u64, end: u64, mut f: impl FnMut(K, &T)) -> (u64, u64) {
        const FEW: u64 = 4;
        let (mut looked, mut searched) = (0, 0);
        for (class, starts) in self.by_start.iter().enumerate() {
            if starts.is_empty() {
                continue;
            }
            let (first, last) = Self::blocks(class, start, end);
            if last - first < FEW && (first..=last).all(|block| !self.near.contains_key(&(class, block))) {
                continue;
            }
            searched += 1;
            let reach = 1u64.checked_shl(class as u32).map_or(u64::MAX, |b| b - 1);
            for &(_, id) in starts.range((start.saturating_sub(reach), K::default())..(end, K::default())) {
                looked += 1;
                if let Some((with, _, to)) = self.by_id.get(&id)
                    && start < *to
                {
                    f(id, with);
                }
            }
        }
        (looked, searched)
    }

    #[cfg(feature = "diagnostics")]
    fn len(&self) -> usize {
        self.by_id.len()
    }
}
static RANGED: Mutex<Option<Ranged<u32, u32>>> = Mutex::new(None);
static RANGED_ENTRIES: Mutex<Option<Ranged<u32, u32>>> = Mutex::new(None);

#[derive(Default)]
struct Named {
    by_record: Map<(u32, u32)>,
    by_place: std::collections::BTreeMap<u64, Vec<(u32, u64)>>,
    free: Vec<u32>,
    next: u32,
}
static NAMED: Mutex<Option<Named>> = Mutex::new(None);

fn named(key: u64, place: u64) -> Option<(u32, u32)> {
    let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
    let named = named.get_or_insert_with(Named::default);
    if let Some(&found) = named.by_record.get(&key) {
        count(N::NamedAgain);
        return Some(found);
    }
    let i = match named.free.pop() {
        Some(i) => i,
        None => {
            let i = named.next;
            PLACED_TABLE.entry(i)?;
            named.next += 1;
            i
        }
    };
    let e = PLACED_TABLE.entry(i)?;
    let generation = e.generation.load(Acquire).max(1);
    e.generation.store(generation, Release);
    named.by_record.insert(key, (i, generation));
    named.by_place.entry(place).or_default().push((i, key));
    count(N::Named);
    Some((i, generation))
}

pub(crate) fn left(start: u64, end: u64) {
    let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(named) = named.as_mut() else { return };
    let places: Vec<u64> = named.by_place.range(start..end).map(|(place, _)| *place).collect();
    for place in places {
        for (i, key) in named.by_place.remove(&place).unwrap_or_default() {
            named.by_record.remove(&key);
            if let Some(e) = PLACED_TABLE.made(i) {
                let generation = e.generation.load(Acquire);
                e.generation.store(if generation >= super::GENERATIONS { 1 } else { generation + 1 }, Release);
                if e.key.swap(0, AcqRel) != 0 {
                    moved_now();
                }
            }
            named.free.push(i);
            count(N::NamedEnded);
        }
    }
}

const SHARDS: usize = 64;
type Map<T> = HashMap<u64, T, BuildHasherDefault<KeyHasher>>;
static SHARED: [std::sync::RwLock<Option<Map<Arc<Kept>>>>; SHARDS] = [const { std::sync::RwLock::new(None) }; SHARDS];
static RANGED_PLACED: Mutex<Option<Ranged<u64, Arc<Kept>>>> = Mutex::new(None);

fn unranged(key: u64) -> Option<Arc<Kept>> {
    RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner()).as_mut()?.remove(key)
}

fn shard(key: u64) -> &'static std::sync::RwLock<Option<Map<Arc<Kept>>>> {
    let mut h = KeyHasher::default();
    h.write_u64(key);
    &SHARED[(h.finish() >> 40) as usize % SHARDS]
}

#[cfg(feature = "diagnostics")]
fn memory_class(heap: &[(u64, u64)], (start, end): (u64, u64)) -> usize {
    if crate::regions::in_execute_read(start as usize, (end - start) as usize) {
        0
    } else if within(heap, start, end) {
        1
    } else {
        2
    }
}

fn within(runs: &[(u64, u64)], start: u64, end: u64) -> bool {
    runs.iter().any(|&(from, to)| start >= from && end <= to)
}

#[derive(Clone, Copy)]
pub(crate) struct Quick {
    pub(crate) index: u32,
    pub(crate) texture: bool,
    pub(crate) carried: bool,
}

pub(crate) fn quick(r: &Record) -> Option<Quick> {
    match r.generation >> KIND_SHIFT {
        0 => {
            let key = entry_made(r.i)?.key.load(Acquire);
            let flags = (key >> 32) as u32;
            answers(key, r.generation).then_some(Quick {
                index: key as u32,
                texture: flags & TEXTURE != 0,
                carried: false,
            })
        }
        PLACED | MIP => {
            if r.generation >> KIND_SHIFT == PLACED
                && let Some(c) = carried(r)
            {
                return Some(Quick { index: c.index, texture: false, carried: true });
            }
            let (i, generation) = carried_entry(r)?;
            let key = PLACED_TABLE.made(i)?.key.load(Acquire);
            let flags = (key >> 32) as u32;
            answers(key, generation).then_some(Quick {
                index: key as u32,
                texture: flags & TEXTURE != 0,
                carried: false,
            })
        }
        _ => None,
    }
}

struct Carried {
    index: u32,
    slot: u32,
    serial: u64,
    position: u32,
}

fn carried_words(r: &Record, c: &Carried) -> [u32; 5] {
    let words = [c.slot, c.serial as u32, (c.serial >> 32) as u32, c.position];
    let mut h = KeyHasher::default();
    h.write_u64(u64::from(r.generation) << 32 | u64::from(r.i));
    h.write_u64(u64::from(words[0]) | u64::from(words[1]) << 32);
    h.write_u64(u64::from(words[2]) | u64::from(words[3]) << 32);
    [words[0], words[1], words[2], words[3], (h.finish() >> 32) as u32 | 1]
}

const ENTRY: u32 = 0xFFFF_FE00;

fn entry_words(r: &Record, i: u32, generation: u32) -> [u32; 5] {
    carried_words(r, &Carried { index: 0, slot: i, serial: u64::from(generation), position: ENTRY })
}

fn carried_entry(r: &Record) -> Option<(u32, u32)> {
    let [i, generation, hi, position, check] = r.carried;
    if check == 0 || position != ENTRY || hi != 0 {
        return None;
    }
    (entry_words(r, i, generation)[4] == check).then_some((i, generation))
}

const BYTES: u32 = 0xFFFF_FD00;

fn bytes_words(r: &Record, at: u64, len: u32) -> [u32; 5] {
    carried_words(r, &Carried { index: 0, slot: len, serial: at, position: BYTES })
}

pub(crate) fn carried_bytes(r: &Record) -> Option<(u64, u32)> {
    let [len, lo, hi, position, check] = r.carried;
    if check == 0 || position != BYTES {
        return None;
    }
    let at = u64::from(lo) | u64::from(hi) << 32;
    (bytes_words(r, at, len)[4] == check).then_some((at, len))
}

fn carried(r: &Record) -> Option<Carried> {
    let [slot, lo, hi, position, check] = r.carried;
    if check == 0 || position == ENTRY || position == BYTES {
        return None;
    }
    let heap = heap()?;
    let c = Carried {
        index: heap.base.checked_add(slot)?,
        slot,
        serial: u64::from(lo) | u64::from(hi) << 32,
        position,
    };
    if carried_words(r, &c)[4] != check || c.serial == 0 {
        return None;
    }
    (heap.owner.get(slot as usize)?.load(Acquire) == c.serial).then_some(c)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn of_ended_set(index: u32) -> bool {
    let Some(heap) = heap() else { return false };
    let Some(slot) = index.checked_sub(heap.base).map(|s| s as usize).filter(|&s| s < heap.owner.len()) else {
        return false;
    };
    heap.owner[slot].load(Acquire) == 0 && !heap.framed[slot].load(Acquire).is_null()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Found {
    Table,
    Carried,
    Fallback,
}

pub(crate) struct Taken {
    shows: Shows,
    pub(crate) found: Found,
    pub(crate) made: bool,
}

enum Shows {
    Kept(*const Kept),
    Framed(*const Framed),
}

fn live_ref<'a, T>(p: *const T) -> &'a T {
    unsafe { &*p }
}

impl Taken {
    fn kept(kept: &Arc<Kept>, found: Found, made: bool) -> Self {
        Taken { shows: Shows::Kept(Arc::as_ptr(kept)), found, made }
    }

    fn framed(framed: *const Framed, found: Found, made: bool) -> Self {
        Taken { shows: Shows::Framed(framed), found, made }
    }

    pub(crate) fn index(&self) -> u32 {
        match &self.shows {
            Shows::Kept(k) => live_ref(*k).staged.index,
            Shows::Framed(f) => live_ref(*f).index,
        }
    }

    pub(crate) fn view(&self) -> &View {
        match &self.shows {
            Shows::Kept(k) => &live_ref(*k).view,
            Shows::Framed(f) => &live_ref(*f).view,
        }
    }

    pub(crate) fn answer(&self) -> Option<Answer<'_>> {
        fn r((copy, at, len): &Resolved) -> (&Arc<crate::shadow::Shadow>, u64, u64) {
            (copy, *at, *len)
        }
        match &self.shows {
            Shows::Kept(k) => {
                let k: &Kept = live_ref(*k);
                k.resolved.as_ref().zip(k.range).map(|(c, range)| (r(c), k.stamp, range))
            }
            Shows::Framed(f) => {
                let f: &Framed = live_ref(*f);
                f.resolved.as_ref().map(|c| (r(c), f.stamp, f.range))
            }
        }
    }

    pub(crate) fn is_texture(&self) -> bool {
        match &self.shows {
            Shows::Kept(k) => live_ref(*k).is_texture,
            Shows::Framed(f) => live_ref(*f).is_texture,
        }
    }

    pub(crate) fn texture(&self) -> Option<&super::host::TextureUse> {
        match &self.shows {
            Shows::Kept(k) => live_ref(*k).texture.as_ref(),
            Shows::Framed(_) => None,
        }
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn why(&self) -> u8 {
        match &self.shows {
            Shows::Kept(k) => live_ref(*k).staged.why,
            Shows::Framed(f) => live_ref(*f).why,
        }
    }
}

pub(crate) enum Got {
    Staged(Taken),
    Direct(View),
    Refused(View),
    Gone,
    Other(View),
}

pub(crate) fn take(r: &Record, live: &Live) -> Got {
    debug_assert!(live.serial() != 0, "a staged view taken for a list not live");
    match r.generation >> KIND_SHIFT {
        0 => take_kept(r.i, r.generation),
        PLACED => {
            if let Some(c) = carried(r)
                && let Some(taken) = take_carried(&c)
            {
                return Got::Staged(taken);
            }
            take_entry(r, true)
        }
        MIP => take_entry(r, true),
        _ => Got::Gone,
    }
}

pub(crate) fn find(r: &Record, live: &Live) -> Option<Taken> {
    debug_assert!(live.serial() != 0, "a staged view found for a list not live");
    match r.generation >> KIND_SHIFT {
        0 => {
            let e = entry_made(r.i)?;
            let kept = kept_answering(e, e.key.load(Acquire), r.generation, None)?;
            Some(Taken { shows: Shows::Kept(kept), found: Found::Table, made: false })
        }
        PLACED => match carried(r).and_then(|c| take_carried(&c)) {
            Some(taken) => Some(taken),
            None => match take_entry(r, false) {
                Got::Staged(taken) => Some(taken),
                _ => None,
            },
        },
        MIP => match take_entry(r, false) {
            Got::Staged(taken) => Some(taken),
            _ => None,
        },
        _ => None,
    }
}

fn take_carried(c: &Carried) -> Option<Taken> {
    let heap = heap()?;
    let framed = heap.framed.get(c.slot as usize)?.load(Acquire).cast_const();
    (!framed.is_null() && live_ref(framed).slot == c.slot).then(|| Taken::framed(framed, Found::Carried, false))
}

fn now() -> u64 {
    crate::frame::current() + 1
}

fn touch(used: &AtomicU64, now: u64) {
    if used.load(Relaxed) != now {
        used.store(now, Relaxed);
    }
}

fn kept_answers(k: &Kept, key: u64, generation: u32, words: Option<u64>) -> bool {
    answers(key, generation)
        && k.staged.index == key as u32
        && match words {
            Some(words) => k.key == words,
            None => (k.key >> 32) as u32 == generation,
        }
}

fn kept_answering(e: &Entry, key: u64, generation: u32, words: Option<u64>) -> Option<*const Kept> {
    if !answers(key, generation) {
        return None;
    }
    let kept = e.view.load(Acquire).cast_const();
    (!kept.is_null() && kept_answers(live_ref(kept), key, generation, words)).then_some(kept)
}

fn put_kept(e: &Entry, held: &mut Option<Arc<Kept>>, kept: &Arc<Kept>, new: u64, now: u64) -> Option<Arc<Kept>> {
    let old = held.replace(kept.clone());
    e.view.store(Arc::as_ptr(kept).cast_mut(), Release);
    e.used.store(now, Relaxed);
    let was = e.key.swap(new, AcqRel);
    if was != 0 && was != new {
        moved_now();
    }
    old
}

fn take_kept(i: u32, generation: u32) -> Got {
    let now = now();
    let Some(e) = entry(i) else {
        return match view_at(i, generation) {
            Some(view) if is_other(&view) => Got::Other(view),
            Some(view) => {
                count(N::Direct);
                Got::Direct(view)
            }
            None => Got::Gone,
        };
    };
    if let Some(kept) = kept_answering(e, e.key.load(Acquire), generation, None) {
        touch(&e.used, now);
        return Got::Staged(Taken { shows: Shows::Kept(kept), found: Found::Table, made: false });
    }
    let mut held = e.kept.lock().unwrap_or_else(|e| e.into_inner());
    let key = e.key.load(Acquire);
    if let Some(kept) = held.as_ref().filter(|k| kept_answers(k, key, generation, None)) {
        touch(&e.used, now);
        return Got::Staged(Taken::kept(kept, Found::Table, false));
    }
    let Some(view) = view_at(i, generation) else {
        count(N::Gone);
        return Got::Gone;
    };
    if is_other(&view) {
        return Got::Other(view);
    }
    let kept = match make_kept(view, u64::from(generation) << 32 | u64::from(i)) {
        Ok(kept) => kept,
        Err(got) => return got,
    };
    let mut flags = 0;
    if kept.is_texture {
        flags |= TEXTURE;
    }
    let new = u64::from(generation | flags) << 32 | u64::from(kept.staged.index);
    let old = {
        let mut ranged = RANGED.lock().unwrap_or_else(|e| e.into_inner());
        let ranged = ranged.get_or_insert_with(Ranged::default);
        if kept.range.is_some_and(|range| SEQ.load(SeqCst) != kept.stamp && met_since(kept.stamp, range)) {
            moved_now();
            count(N::MetWhileMade);
            retire(Ended::Kept(kept.clone()));
            return Got::Staged(Taken::kept(&kept, Found::Table, true));
        }
        match kept.range {
            Some((start, end)) => ranged.insert(i, generation, start, end),
            None => ranged.remove(i),
        };
        put_kept(e, &mut held, &kept, new, now)
    };
    drop(held);
    if let Some(old) = old {
        retire(Ended::Kept(old));
    }
    if view_at(i, generation).is_none() && e.key.compare_exchange(new, 0, AcqRel, Relaxed).is_ok() {
        moved_now();
    }
    Got::Staged(Taken::kept(&kept, Found::Table, true))
}

fn take_entry(r: &Record, make: bool) -> Got {
    let Some((i, generation)) = carried_entry(r) else {
        return take_placed(r.i, r.generation, make);
    };
    let Some(e) = PLACED_TABLE.made(i) else {
        return take_placed(r.i, r.generation, make);
    };
    let words = u64::from(r.generation) << 32 | u64::from(r.i);
    let now = now();
    if let Some(kept) = kept_answering(e, e.key.load(Acquire), generation, Some(words)) {
        touch(&e.used, now);
        return Got::Staged(Taken { shows: Shows::Kept(kept), found: Found::Table, made: false });
    }
    let mut held = e.kept.lock().unwrap_or_else(|e| e.into_inner());
    let key = e.key.load(Acquire);
    if let Some(kept) = held.as_ref().filter(|k| kept_answers(k, key, generation, Some(words))) {
        touch(&e.used, now);
        return Got::Staged(Taken::kept(kept, Found::Table, false));
    }
    if e.generation.load(Acquire) != generation {
        drop(held);
        count(N::NamedGone);
        return take_placed(r.i, r.generation, make);
    }
    if !make {
        return Got::Gone;
    }
    let Some(view) = view_at(r.i, r.generation) else {
        count(N::Gone);
        return Got::Gone;
    };
    let kept = match make_kept(view, words) {
        Ok(kept) => kept,
        Err(got) => return got,
    };
    let mut flags = 0;
    if kept.is_texture {
        flags |= TEXTURE;
    }
    let new = u64::from(generation | flags) << 32 | u64::from(kept.staged.index);
    let old = {
        let mut ranged = RANGED_ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
        let ranged = ranged.get_or_insert_with(Ranged::default);
        if kept.range.is_some_and(|range| SEQ.load(SeqCst) != kept.stamp && met_since(kept.stamp, range)) {
            moved_now();
            count(N::MetWhileMade);
            retire(Ended::Kept(kept.clone()));
            return Got::Staged(Taken::kept(&kept, Found::Table, true));
        }
        match kept.range {
            Some((start, end)) => ranged.insert(i, generation, start, end),
            None => ranged.remove(i),
        };
        put_kept(e, &mut held, &kept, new, now)
    };
    drop(held);
    if let Some(old) = old {
        retire(Ended::Kept(old));
    }
    if e.generation.load(Acquire) != generation && e.key.compare_exchange(new, 0, AcqRel, Relaxed).is_ok() {
        moved_now();
    }
    Got::Staged(Taken::kept(&kept, Found::Table, true))
}

fn is_other(view: &View) -> bool {
    matches!(view, View::Constant(..) | View::Sampler(_) | View::ConsoleSampler(_))
}

fn take_placed(i: u32, generation: u32, make: bool) -> Got {
    let key = u64::from(generation) << 32 | u64::from(i);
    let framed = with_mine(|m| {
        m.begin();
        let address = super::placed_address(i, generation)?;
        if !within(&m.heap, address, address + 1) {
            return None;
        }
        let heap = heap()?;
        if let Some(f) = m.fallback.get(&key)
            && heap.owner[f.slot as usize].load(Acquire) == m.set.serial
        {
            count(N::FallbackFound);
            return Some(Got::Staged(Taken::framed(Arc::as_ptr(f), Found::Fallback, false)));
        }
        if !make {
            return Some(Got::Gone);
        }
        let view = view_at(i, generation)?;
        let range = range(&view).filter(|r| within(&m.heap, r.0, r.1))?;
        if !matches!(&view, View::Placed(_, resource, _) if resource[0] == BUFFER) {
            return None;
        }
        Some(match m.frame(heap, view, range) {
            Ok((framed, _)) => {
                count(N::FallbackMade);
                let taken = Taken::framed(Arc::as_ptr(&framed), Found::Fallback, true);
                m.fallback.insert(key, framed);
                Got::Staged(taken)
            }
            Err(got) => got,
        })
    });
    if let Some(got) = framed {
        return got;
    }
    let now = now();
    if crate::descriptor::host::view_ready() {
        let shared = shard(key).read().unwrap_or_else(|e| e.into_inner());
        if let Some(found) = shared.as_ref().and_then(|m| m.get(&key))
            && !found.met.load(Acquire)
        {
            touch(&found.used, now);
            return Got::Staged(Taken::kept(found, Found::Fallback, false));
        }
    }
    let mut shared = shard(key).write().unwrap_or_else(|e| e.into_inner());
    let shared = shared.get_or_insert_with(Map::default);
    if let Some(found) = shared.get(&key) {
        if !found.met.load(Acquire) {
            touch(&found.used, now);
            return Got::Staged(Taken::kept(found, Found::Fallback, false));
        }
        let stale = shared.remove(&key);
        let ranged = unranged(key);
        if let Some(stale) = stale {
            retire(Ended::Kept(stale));
        }
        drop(ranged);
        count(N::Stale);
    }
    if !make {
        return Got::Gone;
    }
    let Some(view) = view_at(i, generation) else {
        count(N::Gone);
        return Got::Gone;
    };
    match make_kept(view, key) {
        Ok(kept) => {
            if let Some((start, end)) = kept.range {
                let mut ranged = RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner());
                if SEQ.load(SeqCst) != kept.stamp && met_since(kept.stamp, (start, end)) {
                    moved_now();
                    count(N::MetWhileMade);
                    retire(Ended::Kept(kept.clone()));
                    return Got::Staged(Taken::kept(&kept, Found::Fallback, true));
                }
                let was = ranged.get_or_insert_with(Ranged::default).insert(key, kept.clone(), start, end);
                drop(ranged);
                if let Some(was) = was {
                    retire(Ended::Kept(was));
                }
            }
            kept.used.store(now, Relaxed);
            if let Some(was) = shared.insert(key, kept.clone()) {
                retire(Ended::Kept(was));
            }
            Got::Staged(Taken::kept(&kept, Found::Fallback, true))
        }
        Err(got) => got,
    }
}

fn make_kept(view: View, key: u64) -> Result<Arc<Kept>, Got> {
    let Some(heap) = heap() else {
        count(N::Direct);
        return Err(Got::Direct(view));
    };
    let Some(slot) = with_mine(|m| m.slot(heap)) else {
        count(N::Direct);
        return Err(Got::Direct(view));
    };
    let at = writing(heap, slot);
    let stamp = SEQ.load(SeqCst);
    let null = of_nothing(&view);
    #[cfg(feature = "diagnostics")]
    {
        crate::nullviews::clear();
        crate::nullviews::path(crate::nullviews::PATH_LIST);
    }
    let mut content = None;
    let resource = match super::host::make(&view, at, &mut content) {
        Some((resource, shift)) => {
            super::host::write_shift(heap.shifts.as_deref(), heap.base + slot, shift);
            #[cfg(feature = "diagnostics")]
            if let Some(resource) = &resource {
                crate::host::shown_after_let_go(resource, heap.base + slot, "a staged view");
            }
            resource
        }
        None if null => {
            super::host::null_for(&view, at);
            super::host::write_shift(heap.shifts.as_deref(), heap.base + slot, 0);
            None
        }
        None => {
            with_mine(|m| m.slots.push(slot));
            count(N::Refused + refused_kind(&view));
            return Err(Got::Refused(view));
        }
    };
    publish(heap, slot, content);
    let range = range(&view);
    let placed = matches!(view, View::Placed(..));
    let buffer = range.is_some() && !matches!(&view, View::Placed(false, resource, _) if resource[0] != BUFFER);
    if null {
        count(N::Nulls);
    } else {
        count(N::Made + usize::from(placed) * 2 + usize::from(!buffer));
    }
    #[cfg(feature = "diagnostics")]
    if let Some(range) = range
        && placed
        && buffer
        && !null
    {
        let class = with_mine(|m| memory_class(&m.heap, range));
        count(N::PlacedClass + class);
    }
    #[cfg(feature = "diagnostics")]
    if buffer {
        use super::host::drawstat;
        drawstat::add(drawstat::FINDS + drawstat::FIND_KINDS - 1, 1);
    }
    let resolved = match range {
        Some((start, end)) if buffer => super::host::buffer_copy_by(&view)
            .filter(|(_, (at, len))| *at >= start && at.saturating_add((*len).max(1)) <= end)
            .map(|((copy, at, len), _)| (copy.shared(), at, len)),
        _ => None,
    };
    let shows = resource.as_ref().map(windows::core::Interface::as_raw);
    let texture = if buffer || null { None } else { super::host::texture_use(&view) };
    let texture = texture.filter(|t| {
        t.side.twin.is_none()
            && t.side.copy.as_ref().is_none_or(|c| Some(windows::core::Interface::as_raw(&c.texture)) == shows)
    });
    let staged = Staged {
        slot,
        index: heap.base + slot,
        resource,
        #[cfg(feature = "diagnostics")]
        why: crate::nullviews::last(),
    };
    let is_texture = super::host::is_texture_view(&view);
    Ok(Arc::new(Kept {
        staged,
        view,
        is_texture,
        key,
        range,
        stamp,
        met: AtomicBool::new(false),
        resolved,
        texture,
        used: AtomicU64::new(0),
    }))
}

pub(crate) fn carry(view: &View, i: u32, generation: u32) -> [u32; 5] {
    let View::Placed(unordered, resource, desc) = view else { return [0; 5] };
    let entry = |place: u64| {
        let r = Record { i, generation, carried: [0; 5] };
        match named(u64::from(generation) << 32 | u64::from(i), place) {
            Some((entry, at)) => entry_words(&r, entry, at),
            None => [0; 5],
        }
    };
    if resource[0] != BUFFER {
        let kind = generation >> KIND_SHIFT;
        return match range(view).filter(|_| !*unordered && (kind == PLACED || kind == MIP)) {
            Some((place, _)) => entry(place),
            None => [0; 5],
        };
    }
    if generation >> KIND_SHIFT != PLACED {
        return [0; 5];
    }
    let Some(range) = range(view) else { return [0; 5] };
    if crate::pieces::holds(range.0, 1) {
        count(N::NamedPieces);
        return entry(range.0);
    }
    let way = if *unordered {
        Way::Unordered
    } else {
        match super::host::fed_bytes(resource, desc) {
            Ok((at, len)) => {
                ways::add(Way::Bytes);
                return bytes_words(&Record { i, generation, carried: [0; 5] }, at, len);
            }
            Err(super::host::NotFed::Typed) => Way::Typed,
            Err(super::host::NotFed::Outside) => Way::Outside,
        }
    };
    ways::add(way);
    let Some(heap) = heap() else { return [0; 5] };
    with_mine(|m| {
        m.begin();
        if !within(&m.heap, range.0, range.1) {
            return [0; 5];
        }
        let Ok((framed, position)) = m.frame(heap, view.clone(), range) else {
            return [0; 5];
        };
        count(N::Carried);
        #[cfg(feature = "diagnostics")]
        count(N::CarriedClass + memory_class(&m.heap, range));
        let r = Record { i, generation, carried: [0; 5] };
        carried_words(
            &r,
            &Carried { index: framed.index, slot: framed.slot, serial: m.set.serial, position },
        )
    })
}

struct Mine {
    slots: Vec<u32>,
    set: Arc<FrameSet>,
    framed_in: u64,
    fallback: Map<Arc<Framed>>,
    made: usize,
    heap: Vec<(u64, u64)>,
    heap_told: u64,
}

static MINES: Mutex<Vec<Arc<Mutex<Mine>>>> = Mutex::new(Vec::new());

thread_local! {
    static MINE: Arc<Mutex<Mine>> = {
        let mine = Arc::new(Mutex::new(Mine {
            slots: Vec::new(),
            set: FrameSet::new(),
            framed_in: 0,
            fallback: Map::default(),
            made: 0,
            heap: Vec::new(),
            heap_told: u64::MAX,
        }));
        MINES.lock().unwrap_or_else(|e| e.into_inner()).push(mine.clone());
        mine
    };
}

fn with_mine<R>(f: impl FnOnce(&mut Mine) -> R) -> R {
    MINE.with(|m| f(&mut m.lock().unwrap_or_else(|e| e.into_inner())))
}

impl Mine {
    fn begin(&mut self) {
        let frame = crate::frame::current();
        if frame != self.framed_in || self.made >= FRAMED_MOST {
            self.next_set(frame);
        }
        let told = crate::regions::told();
        if told != self.heap_told {
            self.heap_told = told;
            self.heap = crate::regions::graphics_heap();
        }
    }

    fn next_set(&mut self, frame: u64) {
        self.framed_in = frame;
        if self.made == 0 {
            return;
        }
        self.made = 0;
        self.fallback.clear();
        self.set = FrameSet::new();
        count(N::Sets);
    }

    fn frame(&mut self, heap: &Heap, view: View, range: (u64, u64)) -> Result<(Arc<Framed>, u32), Got> {
        let Some(slot) = self.slot(heap) else {
            count(N::Direct);
            return Err(Got::Direct(view));
        };
        let stamp = SEQ.load(SeqCst);
        #[cfg(feature = "diagnostics")]
        {
            crate::nullviews::clear();
            crate::nullviews::path(crate::nullviews::PATH_LIST);
        }
        let mut content = None;
        let Some((resource, shift)) = super::host::make(&view, writing(heap, slot), &mut content) else {
            self.slots.push(slot);
            count(N::Refused + refused_kind(&view));
            return Err(Got::Refused(view));
        };
        publish(heap, slot, content);
        super::host::write_shift(heap.shifts.as_deref(), heap.base + slot, shift);
        #[cfg(feature = "diagnostics")]
        if let Some(resource) = &resource {
            crate::host::shown_after_let_go(resource, heap.base + slot, "a staged view");
        }
        #[cfg(feature = "diagnostics")]
        {
            use super::host::drawstat;
            drawstat::add(drawstat::FINDS + drawstat::FIND_KINDS - 1, 1);
        }
        let resolved = super::host::buffer_copy_by(&view)
            .filter(|(_, (at, len))| *at >= range.0 && at.saturating_add((*len).max(1)) <= range.1)
            .map(|((copy, at, len), _)| (copy.shared(), at, len));
        let is_texture = super::host::is_texture_view(&view);
        let framed = Framed {
            view,
            is_texture,
            slot,
            index: heap.base + slot,
            range,
            stamp,
            resolved,
            #[cfg(feature = "diagnostics")]
            why: crate::nullviews::last(),
        };
        let (framed, position) = self.set.add(heap, framed, resource);
        self.made += 1;
        if SEQ.load(SeqCst) != stamp && met_since(stamp, range) {
            if heap.owner[slot as usize].compare_exchange(self.set.serial, 0, AcqRel, Relaxed).is_ok() {
                moved_now();
            }
            count(N::MetWhileMade);
        }
        Ok((framed, position))
    }

    fn slot(&mut self, heap: &Heap) -> Option<u32> {
        if let Some(slot) = self.slots.pop() {
            return Some(slot);
        }
        {
            let mut free = heap.free.lock().unwrap_or_else(|e| e.into_inner());
            let n = free.len().min(BLOCK as usize);
            let at = free.len() - n;
            self.slots.extend(free.drain(at..));
        }
        if self.slots.is_empty() {
            let first = heap.next.fetch_add(BLOCK, Relaxed);
            if first.checked_add(BLOCK).is_none_or(|end| end > heap.slots) {
                heap.next.fetch_sub(BLOCK, Relaxed);
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::warn!(
                        slots = heap.slots,
                        "staged views: the staged region is full; views are made at single slots of their lists"
                    )
                });
                return None;
            }
            self.slots.extend(first..first + BLOCK);
        }
        self.slots.pop()
    }
}

fn clear_released_key(e: &Entry, generation: u32) {
    let key = e.key.load(Acquire);
    if answers(key, generation) && e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_ok() {
        moved_now();
        count(N::Cleared);
    }
}

pub(crate) fn forgot(i: u32, generation: u32) -> bool {
    count(N::Releases);
    let Some(e) = entry_made(i) else {
        return false;
    };
    clear_released_key(e, generation);
    true
}

fn forgot_in(
    table: &Table,
    ranged: &Mutex<Option<Ranged<u32, u32>>>,
    i: u32,
    generation: u32,
) -> Option<Ended> {
    let e = table.made(i)?;
    let mut held = e.kept.lock().unwrap_or_else(|e| e.into_inner());
    if !answers(held.as_ref()?.key, generation) {
        return None;
    }
    clear_released_key(e, generation);
    e.used.store(0, Relaxed);
    e.view.store(std::ptr::null_mut(), Release);
    let kept = held.take()?;
    if kept.range.is_some()
        && let Some(ranged) = ranged.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
    {
        ranged.remove(i);
    }
    Some(Ended::Kept(kept))
}

pub(crate) fn retire_released(entries: &[(u32, u32)]) {
    if entries.is_empty() {
        return;
    }
    let retired: Vec<Ended> =
        entries.iter().filter_map(|&(i, generation)| forgot_in(&TABLE, &RANGED, i, generation)).collect();
    if !retired.is_empty() {
        retire_all(retired);
    }
}

pub(crate) fn of_nothing(view: &View) -> bool {
    matches!(view, View::Shader(0, _) | View::Unordered(0, ..))
}

fn refused_kind(view: &View) -> usize {
    let buffer = |r: &usize| usize::from(crate::resource::buffer_bytes(*r as This).is_some());
    match view {
        View::Shader(r, _) => buffer(r),
        View::Unordered(r, ..) => 2 + buffer(r),
        View::Placed(_, resource, _) if resource[0] == BUFFER => 4,
        _ => 5,
    }
}

fn range(view: &View) -> Option<(u64, u64)> {
    match view {
        View::Placed(false, resource, desc) if resource[0] != BUFFER => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            Some((address, address.saturating_add(1)))
        }
        View::Placed(_, resource, desc) if resource[0] == BUFFER => {
            let len = u64::from(resource[4]) | u64::from(resource[5]) << 32;
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            Some((address, address.saturating_add(len.max(1))))
        }
        View::Shader(r, _) | View::Unordered(r, _, _) => {
            let (data, len) = crate::resource::buffer_bytes(*r as This)?;
            Some((data as u64, (data as u64).saturating_add(len.max(1))))
        }
        _ => None,
    }
}

fn sweep_table_incremental(
    table: &Table,
    ranged: &Mutex<Option<Ranged<u32, u32>>>,
    let_go: N,
    cursor: &AtomicUsize,
    now: u64,
    retired: &mut Vec<Ended>,
) -> usize {
    let alloc_count = table.0.iter().filter(|p| p.get().is_some()).count();
    if alloc_count == 0 {
        return 0;
    }
    let budget = if crate::afterreset::hurry() { alloc_count } else { alloc_count.div_ceil(4) };
    let start = cursor.load(Relaxed) % PAGES;
    let mut swept = 0usize;
    let mut next_cursor = start;
    for offset in 0..PAGES {
        let p = (start + offset) % PAGES;
        next_cursor = (p + 1) % PAGES;
        let Some(page) = table.0[p].get() else { continue };
        for (n, e) in page.iter().enumerate() {
            let used = e.used.load(Relaxed);
            if used == 0 {
                continue;
            }
            let key = e.key.load(Acquire);
            if key != 0 && (used + IDLE_FRAMES >= now || e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_err()) {
                continue;
            }
            if key != 0 {
                moved_now();
            }
            let Ok(mut held) = e.kept.try_lock() else { continue };
            if e.key.load(Acquire) != 0 {
                continue;
            }
            e.used.store(0, Relaxed);
            e.view.store(std::ptr::null_mut(), Release);
            if let Some(kept) = held.take() {
                count(let_go);
                if kept.range.is_some()
                    && let Some(ranged) = ranged.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                {
                    ranged.remove((p * PAGE + n) as u32);
                }
                retired.push(Ended::Kept(kept));
            }
        }
        swept += 1;
        if swept >= budget {
            break;
        }
    }
    cursor.store(next_cursor, Relaxed);
    swept
}

fn sweep_nonblock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_STAGE_SWEEP_NONBLOCK");
        tracing::info!(
            on,
            "staged views: the sweep skips a busy kept-by-address shard (LEILA_STAGE_SWEEP_NONBLOCK)"
        );
        on
    })
}

fn sweep_shared_shard(
    shared: &std::sync::RwLock<Option<Map<Arc<Kept>>>>,
    ranged: &Mutex<Option<Ranged<u64, Arc<Kept>>>>,
    now: u64,
    nonblock: bool,
) -> Vec<Arc<Kept>> {
    let mut guard = if nonblock {
        match shared.try_write() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Vec::new(),
        }
    } else {
        shared.write().unwrap_or_else(|e| e.into_inner())
    };
    let mut gone: Vec<Arc<Kept>> = Vec::new();
    let mut unindexed: Vec<Arc<Kept>> = Vec::new();
    if let Some(shared) = guard.as_mut() {
        let idle: Vec<u64> = shared
            .iter()
            .filter(|(_, view)| view.used.load(Relaxed) + IDLE_FRAMES < now)
            .map(|(key, _)| *key)
            .collect();
        gone.extend(idle.iter().filter_map(|key| shared.remove(key)));
        if gone.iter().any(|view| view.range.is_some())
            && let Some(ranged) = ranged.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        {
            unindexed.extend(gone.iter().filter(|view| view.range.is_some()).filter_map(|view| ranged.remove(view.key)));
        }
        count_n(N::LetGoPlaced, gone.len() as u64);
    }
    drop(guard);
    drop(unindexed);
    gone
}

pub(crate) fn sweep() {
    static SWEPT: AtomicU64 = AtomicU64::new(0);
    static TABLE_CURSOR: AtomicUsize = AtomicUsize::new(0);
    static PLACED_CURSOR: AtomicUsize = AtomicUsize::new(0);
    let frame = crate::frame::current();
    let last = SWEPT.load(Relaxed);
    if frame < last + SWEEP_FRAMES || SWEPT.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    let now = frame + 1;
    let nonblock = sweep_nonblock();
    let mut retired: Vec<Ended> = Vec::new();
    for (table, ranged, let_go, cursor) in [
        (&TABLE, &RANGED, N::LetGo, &TABLE_CURSOR),
        (&PLACED_TABLE, &RANGED_ENTRIES, N::LetGoPlaced, &PLACED_CURSOR),
    ] {
        sweep_table_incremental(table, ranged, let_go, cursor, now, &mut retired);
    }
    for shared in &SHARED {
        let gone = sweep_shared_shard(shared, &RANGED_PLACED, now, nonblock);
        retired.extend(gone.into_iter().map(Ended::Kept));
    }
    if !retired.is_empty() {
        retire_all(retired);
    }
    let mines: Vec<Arc<Mutex<Mine>>> = MINES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for mine in mines {
        let Ok(mut mine) = mine.try_lock() else { continue };
        if frame >= mine.framed_in + 4 * SWEEP_FRAMES {
            mine.next_set(frame);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Way {
    Bytes,
    Typed,
    Unordered,
    Outside,
}

pub(crate) mod ways {
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::Way;

    const N: usize = Way::Outside as usize + 1;
    static TOTAL: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

    struct Local {
        counts: [Cell<u64>; N],
        adds: Cell<u32>,
    }

    thread_local! {
        static LOCAL: Local = const { Local { counts: [const { Cell::new(0) }; N], adds: Cell::new(0) } };
    }

    pub(crate) const TOGETHER: u32 = 256;

    pub(crate) fn add(way: Way) {
        if !(cfg!(feature = "diagnostics") || crate::cardzones::times()) {
            return;
        }
        LOCAL.with(|l| {
            let c = &l.counts[way as usize];
            c.set(c.get() + 1);
            l.adds.set(l.adds.get() + 1);
            if l.adds.get() == TOGETHER {
                l.adds.set(0);
                for (total, mine) in TOTAL.iter().zip(&l.counts) {
                    match mine.replace(0) {
                        0 => {}
                        v => {
                            total.fetch_add(v, Relaxed);
                        }
                    }
                }
            }
        });
    }

    fn text(seen: &Mutex<[u64; N]>, frames: f64) -> String {
        let v: [f64; N] = {
            let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
            std::array::from_fn(|i| {
                let now = TOTAL[i].load(Relaxed);
                let n = now.wrapping_sub(seen[i]);
                seen[i] = now;
                n as f64 / frames.max(1.0)
            })
        };
        let at = |w: Way| v[w as usize];
        format!(
            "{:.0} of bytes of the fed heap, no view made (their records carry the bytes' place); made as views: {:.0} \
             typed, {:.0} unordered, {:.0} outside the fed heap",
            at(Way::Bytes),
            at(Way::Typed),
            at(Way::Unordered),
            at(Way::Outside),
        )
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn line(frames: f64) {
        static SEEN: Mutex<[u64; N]> = Mutex::new([0; N]);
        tracing::debug!("  placed buffer views at the title's making per frame: {}", text(&SEEN, frames));
    }

    pub(crate) fn report(frames: f64) {
        static SEEN: Mutex<[u64; N]> = Mutex::new([0; N]);
        tracing::info!(
            "placed buffer views at the title's making (LEILA_CARD_TIMES), per frame over {frames:.0} frames: {}",
            text(&SEEN, frames)
        );
    }
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
enum N {
    Made = 0,
    Nulls = 4,
    Direct = 5,
    Refused = 6,
    Gone = 12,
    Stale = 13,
    Releases = 14,
    Cleared = 15,
    MetWhileMade = 16,
    LetGo = 17,
    LetGoPlaced = 18,
    Carried = 19,
    FallbackFound = 20,
    FallbackMade = 21,
    Sets = 22,
    PlacedClass = 23,
    CarriedClass = 26,
    Looked = 29,
    LookedFramed = 30,
    PastFrames = 31,
    LookedPlaced = 32,
    Searched = 33,
    Named = 34,
    NamedAgain = 35,
    NamedEnded = 36,
    NamedGone = 37,
    NamedPieces = 38,
    EndedViews = 39,
    EndedSets = 40,
    MetPlaced = 41,
    End = 42,
}

#[cfg(feature = "diagnostics")]
static COUNTS: [AtomicU64; N::End as usize] = [const { AtomicU64::new(0) }; N::End as usize];

fn count(n: impl Into<usize>) {
    count_n(n, 1);
}

#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
fn count_n(n: impl Into<usize>, by: u64) {
    #[cfg(feature = "diagnostics")]
    COUNTS[n.into()].fetch_add(by, Relaxed);
}

impl From<N> for usize {
    fn from(n: N) -> usize {
        n as usize
    }
}

impl std::ops::Add<usize> for N {
    type Output = usize;
    fn add(self, k: usize) -> usize {
        self as usize + k
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    super::host::shifts_line(frames);
    super::shapes_line(frames);
    super::records_line(frames);
    let c: Vec<u64> = COUNTS.iter().map(|c| c.swap(0, Relaxed)).collect();
    let per = |n: usize| c[n] as f64 / frames;
    static SEEN: AtomicU64 = AtomicU64::new(0);
    let changes = SEQ.load(Relaxed);
    let changes = changes - SEEN.swap(changes, Relaxed);
    let mut kept = 0;
    for page in TABLE.0.iter().filter_map(OnceLock::get) {
        kept += page.iter().filter(|e| e.key.load(Relaxed) != 0).count();
    }
    let mut kept_named = 0;
    for page in PLACED_TABLE.0.iter().filter_map(OnceLock::get) {
        kept_named += page.iter().filter(|e| e.key.load(Relaxed) != 0).count();
    }
    let named = NAMED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |n| n.by_record.len());
    tracing::debug!(
        "  entries of views of placed memory whose end is told (placed textures, mip handles, pieces of streamed \
         buffers) per frame: {:.1} given at a view's write and {:.1} writes of a record that had one ({:.1} of both \
         views of pieces), {:.1} ended at the leaving of what they view, {:.1} binds of a record whose entry had \
         ended (named by its words); now {named} entries, {kept_named} with a kept view",
        per(N::Named.into()),
        per(N::NamedAgain.into()),
        per(N::NamedPieces.into()),
        per(N::NamedEnded.into()),
        per(N::NamedGone.into()),
    );
    {
        let mut views: Vec<(bool, bool, Option<u64>, [bool; 3])> = Vec::new();
        let mut in_pieces = 0u32;
        for shared in &SHARED {
            if let Some(shared) = shared.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
                views.extend(shared.values().map(|k| {
                    let texture = super::host::is_texture_view(&k.view);
                    let unordered = matches!(k.view, View::Placed(true, ..));
                    let copy = k.resolved.as_ref().map(|(copy, ..)| [copy.window(), copy.owned(), copy.fed()]);
                    (texture, unordered, k.range.map(|r| r.0), copy.unwrap_or([false; 3]))
                }));
            }
        }
        let [mut textures, mut unordered, mut in_buffer, mut window, mut owned, mut fed, mut unresolved] = [0u32; 7];
        for (texture, is_unordered, at, [is_window, is_owned, is_fed]) in &views {
            textures += u32::from(*texture);
            unordered += u32::from(*is_unordered);
            in_buffer += u32::from(at.is_some_and(|at| crate::shadow::extent(at).is_some()));
            in_pieces += u32::from(at.is_some_and(|at| crate::pieces::holds(at, 1)));
            window += u32::from(*is_window);
            owned += u32::from(*is_owned);
            fed += u32::from(*is_fed);
            unresolved += u32::from(!(*is_window || *is_owned || *is_fed) && !*texture);
        }
        tracing::debug!(
            "  views kept by address now (a bind searches for each): {} in all, {textures} of textures, {unordered} \
             unordered; {in_buffer} begin inside a title buffer registered at its address, {in_pieces} in the range of \
             the streamed buffers' pieces; by their host copy: \
             {window} a window of memory outside buffers, {owned} a buffer the GPU owns, {fed} the fed heap's, \
             {unresolved} of buffers with another copy or none resolved",
            views.len()
        );
    }
    let ranged = RANGED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, Ranged::len);
    let ranged_placed = RANGED_PLACED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, Ranged::len);
    let placed: usize =
        SHARED.iter().map(|m| m.read().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, HashMap::len)).sum();
    let (taken, back, slots) = heap().map_or((0, 0, 0), |h| {
        (h.next.load(Relaxed), h.free.lock().unwrap_or_else(|e| e.into_inner()).len(), h.slots)
    });
    let refused: u64 = c[N::Refused as usize..N::Refused as usize + 6].iter().sum();
    tracing::debug!(
        "  staged views per frame: {:.0} kept views made (table entries' buffer views {:.0} and texture views {:.0}, \
         placed buffer views {:.0} and placed texture views {:.0} kept by address, the title's null views {:.0}), {:.0} \
         made at a single slot (no staging slot), {:.0} refused by their making (shader views of textures {:.0} and of \
         buffers {:.0}, unordered views of textures {:.0} and of buffers {:.0}, placed buffer views {:.0}, placed \
         texture views {:.0}), {:.0} records naming no view; {:.1} changes and {:.1} releases of resources with views \
         told ({:.1} of the changes outside the memory of all views of per-frame memory; the changes searched {:.1} size \
         classes of the kept views' ranges and looked at {:.1} \
         kept views of table entries, {:.1} kept by address and {:.1} views of per-frame memory), {:.1} staged views \
         they cleared at the event and {:.1} kept by address they met at the event, {:.1} met by one while made, {:.1} \
         kept by address found met at a use; let go {:.1} \
         kept views of table entries and {:.1} kept by address (idle {IDLE_FRAMES} frames, or cleared); now {kept} kept \
         views of table entries ({ranged} with a range), {placed} kept by address ({ranged_placed} with a range), {taken} of \
         {slots} staging slots handed out ({back} given back)",
        per(N::Made + 0) + per(N::Made + 1) + per(N::Made + 2) + per(N::Made + 3) + per(N::Nulls.into()),
        per(N::Made + 0),
        per(N::Made + 1),
        per(N::Made + 2),
        per(N::Made + 3),
        per(N::Nulls.into()),
        per(N::Direct.into()),
        refused as f64 / frames,
        per(N::Refused + 0),
        per(N::Refused + 1),
        per(N::Refused + 2),
        per(N::Refused + 3),
        per(N::Refused + 4),
        per(N::Refused + 5),
        per(N::Gone.into()),
        changes as f64 / frames,
        per(N::Releases.into()),
        per(N::PastFrames.into()),
        per(N::Searched.into()),
        per(N::Looked.into()),
        per(N::LookedPlaced.into()),
        per(N::LookedFramed.into()),
        per(N::Cleared.into()),
        per(N::MetPlaced.into()),
        per(N::MetWhileMade.into()),
        per(N::Stale.into()),
        per(N::LetGo.into()),
        per(N::LetGoPlaced.into()),
    );
    let [alive, _, given_back, given] = SETS.each_ref().map(|n| n.load(Relaxed));
    let held: usize = {
        let open: Vec<Arc<FrameSet>> =
            OPEN_SETS.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
        open.iter().map(|set| set.len()).sum()
    };
    tracing::debug!(
        "  views of per-frame memory per frame (placed buffer views in the title's graphics heap, in a slot of a \
         thread's set for the frame): {:.0} made at the title's making of the view, its record carrying the slot (in \
         the transient pool {:.0}, elsewhere in the graphics heap {:.0}); {:.0} made at a bind (no slot carried, or one \
         a change met) and {:.0} found again so; placed buffer views kept by address, by where their memory lies: \
         transient pool {:.0}, elsewhere in the graphics heap {:.0}, anywhere else {:.0}; {:.1} sets begun; now \
         {alive} sets not ended with {held} slots; since the start {given_back} sets given back with {given} slots",
        per(N::Carried.into()),
        per(N::CarriedClass + 0),
        per(N::CarriedClass + 1),
        per(N::FallbackMade.into()),
        per(N::FallbackFound.into()),
        per(N::PlacedClass + 0),
        per(N::PlacedClass + 1),
        per(N::PlacedClass + 2),
        per(N::Sets.into()),
    );
    let (waiting, live, oldest, serial) = {
        let order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
        (order.ended.len(), order.live.len(), order.live.first().copied(), order.serial)
    };
    let oldest = oldest.map_or_else(|| "none".to_owned(), |first| format!("made live {} lists ago", serial - first));
    static SERIAL_SEEN: AtomicU64 = AtomicU64::new(0);
    let made_live = serial - SERIAL_SEEN.swap(serial, Relaxed);
    tracing::debug!(
        "  the order of lists (staged views are given back only when no list that may name them is live) per frame: \
         {:.0} lists made live, {:.0} kept views and {:.1} sets of views of per-frame memory ended; now {waiting} \
         wait, {live} lists are live, the oldest {oldest}",
        made_live as f64 / frames,
        per(N::EndedViews.into()),
        per(N::EndedSets.into()),
    );
    ways::line(frames);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_filter_never_has_false_negatives_across_edges_and_wide_ranges() {
        let filter = RangeFilter::new();
        assert!(!filter.may_meet(0, u64::MAX));

        let recorded = [
            (0x10_0000u64, 0x10_0400u64),
            (0x20_F000, 0x22_1000),
            (0x50_0000, 0x57_FFFF),
        ];
        for &(a, b) in &recorded {
            filter.record(a, b);
        }
        assert!(!filter.wide.load(Relaxed));

        assert!(!filter.may_meet(0x0F_0000, 0x10_0000));
        assert!(!filter.may_meet(0x57_FFFF, 0x60_0000));
        for &(a, b) in &recorded {
            assert!(filter.may_meet(a, b));
            assert!(filter.may_meet(a.saturating_sub(16), a + 1));
            assert!(filter.may_meet(b - 1, b + 16));
            assert!(filter.may_meet((a + b) / 2, (a + b) / 2 + 1));
        }
        assert!(filter.may_meet(0x10_0000, 0x58_0000));

        let rejected = (0x30u64..0x4Fu64)
            .filter(|&blk| !filter.may_meet(blk << 16, (blk + 1) << 16))
            .count();
        assert!(rejected > 20, "expected bloom filter to reject most disjoint interior blocks, rejected {rejected}");

        filter.record(0x80_0000, 0x90_0000);
        assert!(filter.wide.load(Relaxed));
        assert!(filter.may_meet(0x85_0000, 0x85_0100));
        assert!(!filter.may_meet(0x90_0000, 0xA0_0000));
    }

    #[test]
    fn range_filter_matches_linear_oracle_under_random_queries() {
        let mut seed = 0x1234_5678_9ABC_DEF0u64;
        let mut next = || {
            seed ^= seed >> 12;
            seed ^= seed << 25;
            seed ^= seed >> 27;
            seed.wrapping_mul(0x2545_f491_4f6c_dd1d)
        };
        for _ in 0..16 {
            let filter = RangeFilter::new();
            let mut ranges = Vec::new();
            for _ in 0..64 {
                let start = (next() & 0x0FFF_FFF0) + 0x1_0000_0000;
                let len = (next() % (256 * 1024)) + 1;
                let end = start + len;
                filter.record(start, end);
                ranges.push((start, end));
            }
            for _ in 0..500 {
                let q0 = (next() & 0x0FFF_FFF0) + 0x1_0000_0000;
                let q1 = q0 + (next() % (128 * 1024)) + 1;
                let overlaps = ranges.iter().any(|&(a, b)| a < q1 && q0 < b);
                if overlaps {
                    assert!(filter.may_meet(q0, q1), "false negative for {q0:#x}..{q1:#x}");
                }
            }
        }
    }

    #[test]
    fn range_filter_seqcst_protocol_never_misses_concurrent_change() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicUsize;

        let n = 4_000usize;
        let filter = Arc::new(RangeFilter::new());
        let ranges = Arc::new(Mutex::new(Vec::<(u64, u64, usize)>::with_capacity(n)));
        let seq = Arc::new(AtomicU64::new(0));
        let owners: Arc<Vec<AtomicU64>> = Arc::new((0..n).map(|_| AtomicU64::new(0)).collect());
        let started = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(2));
        let mut must_invalidate = vec![false; n];

        let (f2, r2, s2, o2, st2, b2) = (
            filter.clone(),
            ranges.clone(),
            seq.clone(),
            owners.clone(),
            started.clone(),
            barrier.clone(),
        );
        let changer = std::thread::spawn(move || {
            b2.wait();
            for i in 0..n {
                while st2.load(Acquire) <= i {
                    std::hint::spin_loop();
                }
                let start = 0x1000_0000 + (i as u64) * 0x2_0000;
                let end = start + 0x1000;
                s2.fetch_add(1, SeqCst);
                if f2.may_meet(start, end) {
                    let g = r2.lock().unwrap();
                    for &(a, b, slot) in g.iter() {
                        if a < end && start < b {
                            let _ = o2[slot].compare_exchange(1, 0, AcqRel, Relaxed);
                        }
                    }
                }
            }
        });

        barrier.wait();
        for (i, must) in must_invalidate.iter_mut().enumerate() {
            let start = 0x1000_0000 + (i as u64) * 0x2_0000;
            let end = start + 0x1000;
            let stamp = seq.load(SeqCst);
            started.store(i + 1, Release);
            *must = stamp <= i as u64;
            filter.record(start, end);
            owners[i].store(1, Release);
            ranges.lock().unwrap().push((start, end, i));
            let now = seq.load(SeqCst);
            if now != stamp && stamp <= i as u64 && now > i as u64 {
                let _ = owners[i].compare_exchange(1, 0, AcqRel, Relaxed);
            }
        }
        changer.join().unwrap();

        let checked = must_invalidate.iter().filter(|&&m| m).count();
        let leaked = owners
            .iter()
            .enumerate()
            .filter(|&(i, o)| must_invalidate[i] && o.load(Acquire) != 0)
            .count();
        assert_eq!(checked, n, "every iteration must race after stamp");
        assert_eq!(leaked, 0, "{leaked} of {checked} slots missed invalidation under concurrent record/changed");
    }

    #[test]
    fn change_log_keeps_a_burst_and_met_since_reads_as_before() {
        let mut log = VecDeque::new();
        let burst = 4 * 4096u64;
        for seq in 1..=burst {
            log_change(&mut log, (seq, seq << 8, (seq << 8) + 16));
        }
        let all = changes_from(&log, 0, burst).expect("the whole burst is kept");
        assert_eq!(all.len() as u64, burst);
        assert_eq!(all[0], (burst << 8, (burst << 8) + 16));
        assert_eq!(changes_from(&log, 7, 8), Some(vec![(8 << 8, (8 << 8) + 16)]));
        let recent = burst - 100;
        assert!(met_in(&log, recent, ((burst - 50) << 8, ((burst - 50) << 8) + 1)));
        assert!(!met_in(&log, recent, (recent << 8, (recent << 8) + 16)));
        let stale = burst - MET_LOOK - 1;
        assert!(met_in(&log, stale, (1, 2)));
        assert!(!met_in(&log, burst - MET_LOOK, (1, 2)));
        let full = LOG as u64 + 10;
        for seq in burst + 1..=full {
            log_change(&mut log, (seq, seq << 8, (seq << 8) + 16));
        }
        assert_eq!(log.len(), LOG);
        assert_eq!(changes_from(&log, 9, full), None);
        assert_eq!(changes_from(&log, 10, full).map(|v| v.len()), Some(LOG));
        assert_eq!(changes_from(&log, 10, 11), Some(vec![(11 << 8, (11 << 8) + 16)]));
        assert_eq!(
            changes_from(&log, 12, 14),
            Some(vec![(14 << 8, (14 << 8) + 16), (13 << 8, (13 << 8) + 16)])
        );
        let wrap = LOG as u64;
        assert_eq!(
            changes_from(&log, wrap - 1, wrap + 1),
            Some(vec![
                ((wrap + 1) << 8, ((wrap + 1) << 8) + 16),
                (wrap << 8, (wrap << 8) + 16),
            ])
        );
        assert_eq!(changes_from(&log, full, full + 5), Some(Vec::new()));
        assert_eq!(changes_from(&log, 14, 12), Some(Vec::new()));
        assert_eq!(changes_from(&VecDeque::new(), 0, 1), None);
    }

    fn fake_kept(key: u64, range: Option<(u64, u64)>) -> Arc<Kept> {
        Arc::new(Kept {
            staged: Staged {
                slot: 0,
                index: 0,
                resource: None,
                #[cfg(feature = "diagnostics")]
                why: 0,
            },
            view: View::Constant(0, 256),
            is_texture: false,
            key,
            range,
            stamp: 0,
            met: AtomicBool::new(false),
            resolved: None,
            texture: None,
            used: AtomicU64::new(0),
        })
    }

    fn init_page(table: &Table, page_idx: usize) {
        let _ = table.0[page_idx].get_or_init(|| (0..PAGE).map(|_| Entry::default()).collect());
    }

    fn put_entry(
        table: &Table,
        ranged: &Mutex<Option<Ranged<u32, u32>>>,
        idx: u32,
        used: u64,
        key_val: u64,
        range: Option<(u64, u64)>,
    ) {
        let e = table.entry(idx).expect("valid page index");
        e.used.store(used, Relaxed);
        if let Some((a, b)) = range {
            ranged
                .lock()
                .unwrap()
                .get_or_insert_with(Ranged::default)
                .insert(idx, 1, a, b);
        }
        let kept = fake_kept(key_val, range);
        let view_ptr = Arc::as_ptr(&kept).cast_mut();
        *e.kept.lock().unwrap() = Some(kept);
        e.view.store(view_ptr, Release);
        e.key.store(key_val, Release);
    }

    #[test]
    fn forgot_retires_the_kept_view_at_once_instead_of_waiting_for_sweep() {
        let table = Table([const { OnceLock::new() }; PAGES]);
        let ranged = Mutex::new(None);
        let idx = 7u32;
        let generation = 3u32;
        let key_val = u64::from(generation) << 32;
        init_page(&table, idx as usize / PAGE);
        put_entry(&table, &ranged, idx, 10, key_val, Some((0x2000, 0x2100)));
        let e = table.made(idx).expect("page just initialized");
        assert!(!e.view.load(Acquire).is_null(), "put_entry must leave a view in place");

        assert!(forgot_in(&table, &ranged, idx, generation + 1).is_none());
        assert_eq!(e.key.load(Acquire), key_val);
        assert_eq!(e.used.load(Relaxed), 10);
        assert!(!e.view.load(Acquire).is_null());
        assert!(e.kept.lock().unwrap().is_some());
        assert_eq!(ranged.lock().unwrap().as_ref().map_or(0, |r| r.by_id.len()), 1);

        let ended = forgot_in(&table, &ranged, idx, generation)
            .expect("matching generation should retire its kept view immediately");
        assert!(matches!(ended, Ended::Kept(_)));
        assert_eq!(e.key.load(Acquire), 0);
        assert_eq!(e.used.load(Relaxed), 0);
        assert!(e.view.load(Acquire).is_null());
        assert!(e.kept.lock().unwrap().is_none());
        assert_eq!(ranged.lock().unwrap().as_ref().map_or(0, |r| r.by_id.len()), 0);

        assert!(forgot_in(&table, &ranged, idx, generation).is_none());
    }

    #[test]
    fn forgot_preserves_reused_entry_of_newer_generation() {
        let table = Table([const { OnceLock::new() }; PAGES]);
        let ranged = Mutex::new(None);
        let idx = 9u32;
        let old_gen = 3u32;
        let new_gen = 4u32;
        let new_key = u64::from(new_gen) << 32;
        init_page(&table, idx as usize / PAGE);
        put_entry(&table, &ranged, idx, 25, new_key, Some((0x4000, 0x4100)));
        let e = table.made(idx).expect("page just initialized");

        assert!(forgot_in(&table, &ranged, idx, old_gen).is_none());
        assert_eq!(e.key.load(Acquire), new_key, "newer generation key must stay published");
        assert_eq!(e.used.load(Relaxed), 25, "newer generation use frame must stay");
        assert!(!e.view.load(Acquire).is_null(), "newer generation view must stay");
        assert!(e.kept.lock().unwrap().is_some(), "newer generation kept view must stay");
        assert_eq!(ranged.lock().unwrap().as_ref().map_or(0, |r| r.by_id.len()), 1);
    }

    #[test]
    fn sweep_incremental_cursor_sweeps_quarter_and_wraps_cleanly() {
        let table = Table([const { OnceLock::new() }; PAGES]);
        let ranged = Mutex::new(None);
        let cursor = AtomicUsize::new(0);

        let mut retired = Vec::new();
        assert_eq!(sweep_table_incremental(&table, &ranged, N::LetGo, &cursor, 100, &mut retired), 0);
        assert!(retired.is_empty());

        let pages = [0, 3, 7, 15, 31, 64, 512, PAGES - 1];
        for &p in &pages {
            init_page(&table, p);
            let idx = (p * PAGE) as u32;
            put_entry(&table, &ranged, idx, 10, 1, Some((0x1000 + p as u64 * 0x100, 0x1080 + p as u64 * 0x100)));
        }

        let expected_batches = [[0, 3], [7, 15], [31, 64], [512, PAGES - 1]];
        for (step, expected) in expected_batches.iter().enumerate() {
            retired.clear();
            let swept = sweep_table_incremental(&table, &ranged, N::LetGo, &cursor, 100, &mut retired);
            assert_eq!(swept, 2, "step {step} swept wrong page count");
            assert_eq!(retired.len(), 2, "step {step} retired wrong entries");
            for &p in expected {
                let idx = (p * PAGE) as u32;
                assert!(table.made(idx).unwrap().kept.lock().unwrap().is_none(), "page {p} not swept");
            }
        }
        assert_eq!(cursor.load(Relaxed), 0);
        assert_eq!(ranged.lock().unwrap().as_ref().map_or(0, |r| r.by_id.len()), 0);

        put_entry(&table, &ranged, 0, 10, 2, None);
        put_entry(&table, &ranged, (3 * PAGE) as u32, 10, 2, None);
        retired.clear();
        assert_eq!(sweep_table_incremental(&table, &ranged, N::LetGo, &cursor, 100, &mut retired), 2);
        assert_eq!(retired.len(), 2);
        assert_eq!(cursor.load(Relaxed), 4);
    }

    #[test]
    fn sweep_skips_ranged_lock_when_range_none_and_batches_past_reaped_from() {
        let table_a = Table([const { OnceLock::new() }; PAGES]);
        let table_b = Table([const { OnceLock::new() }; PAGES]);
        let ranged_a = Mutex::new(None);
        let ranged_b = Mutex::new(None);
        let cursor_a = AtomicUsize::new(0);
        let cursor_b = AtomicUsize::new(0);

        for i in 0..20u32 {
            put_entry(&table_a, &ranged_a, i, 10, 1, None);
            put_entry(&table_b, &ranged_b, i, 10, 1, None);
        }

        let _ranged_guard = ranged_a.lock().unwrap();
        let mut retired = Vec::new();
        assert_eq!(sweep_table_incremental(&table_a, &ranged_a, N::LetGo, &cursor_a, 100, &mut retired), 1);
        assert_eq!(sweep_table_incremental(&table_b, &ranged_b, N::LetGoPlaced, &cursor_b, 100, &mut retired), 1);
        drop(_ranged_guard);

        assert_eq!(retired.len(), 40);
        assert!(retired.len() >= REAPED_FROM);

        let mut order = Order { serial: 5, live: BTreeSet::new(), ended: VecDeque::new() };
        order.live.insert(5);
        let ready_while_live = order.retire_batch(retired);
        assert!(ready_while_live.is_empty());
        assert_eq!(order.ended.len(), 40);

        order.live.remove(&5);
        let ready = order.ready();
        assert_eq!(ready.len(), 40);
        assert!(ready.len() >= REAPED_FROM);
    }

    #[test]
    fn ranged_framed_index_clears_only_the_views_a_change_meets() {
        let mut inner = SetInner::default();
        inner.range_add(0, 11, (100, 200));
        inner.range_add(1, 22, (150, 160));
        inner.range_add(2, 33, (500, 600));
        inner.range_add(3, 44, (10, 11));
        let owners: Vec<AtomicU64> = [11u64, 22, 33, 44].into_iter().map(AtomicU64::new).collect();
        inner.clear_meeting_ranged(&owners, 155, 156);
        let owned: Vec<u64> = owners.iter().map(|o| o.load(Relaxed)).collect();
        assert_eq!(owned, [0, 0, 33, 44]);
        let mut boundary = SetInner::default();
        boundary.range_add(0, 11, (100, 200));
        boundary.range_add(1, 22, (200, 201));
        boundary.range_add(2, 33, (10, 20));
        let owners: Vec<AtomicU64> = [11u64, 22, 33].into_iter().map(AtomicU64::new).collect();
        boundary.clear_meeting_ranged(&owners, 200, 201);
        let owned: Vec<u64> = owners.iter().map(|o| o.load(Relaxed)).collect();
        assert_eq!(owned, [11, 0, 33]);
        let owners: Vec<AtomicU64> = [11u64, 22, 33].into_iter().map(AtomicU64::new).collect();
        boundary.clear_meeting_ranged(&owners, 0, 1000);
        boundary.clear_meeting_ranged(&owners, 0, 1000);
        let owned: Vec<u64> = owners.iter().map(|o| o.load(Relaxed)).collect();
        assert_eq!(owned, [0, 0, 0]);
    }

    #[test]
    fn sweep_shared_shard_skips_a_busy_shard_when_nonblocking() {
        let shard = std::sync::Arc::new(std::sync::RwLock::new(Some(Map::default())));
        shard.write().unwrap().as_mut().unwrap().insert(7, fake_kept(7, None));
        let ranged: Mutex<Option<Ranged<u64, Arc<Kept>>>> = Mutex::new(None);
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let held = shard.clone();
        let holder = std::thread::spawn(move || {
            let _guard = held.write().unwrap();
            locked_tx.send(()).unwrap();
            let _ = release_rx.recv();
        });
        locked_rx.recv().unwrap();
        assert!(sweep_shared_shard(&shard, &ranged, 100, true).is_empty());
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        assert_eq!(shard.read().unwrap().as_ref().unwrap().len(), 1);
        let gone = sweep_shared_shard(&shard, &ranged, 100, false);
        assert_eq!(gone.len(), 1);
        assert!(shard.read().unwrap().as_ref().unwrap().is_empty());
    }

    #[test]
    #[ignore = "manual release benchmark"]
    fn benchmark_stage_incremental_sweep() {
        use std::hint::black_box;
        use std::time::Instant;

        fn percentiles_us(samples: &mut [u64]) -> (f64, f64, f64) {
            samples.sort_unstable();
            let pick = |pct: usize| -> f64 {
                let idx = (samples.len() - 1) * pct / 100;
                samples[idx] as f64 / 1000.0
            };
            (pick(50), pick(95), pick(99))
        }

        const ALLOC_PAGES: usize = 32;
        const EXPIRED_PER_PAGE: usize = 8;
        const ROUNDS: usize = 128;

        let old_table = Table([const { OnceLock::new() }; PAGES]);
        let old_ranged = Mutex::new(None);
        for p in 0..ALLOC_PAGES {
            init_page(&old_table, p);
        }
        let old_order = Mutex::new(Order { serial: 1, live: BTreeSet::new(), ended: VecDeque::new() });
        let mut old_samples = Vec::with_capacity(ROUNDS);
        let mut old_allocs = 0usize;
        let mut old_bytes = 0usize;
        let mut old_max_pages = 0usize;
        let mut old_max_retired = 0usize;

        for round in 0..ROUNDS {
            for p in 0..ALLOC_PAGES {
                for j in 0..EXPIRED_PER_PAGE {
                    let idx = (p * PAGE + j) as u32;
                    put_entry(&old_table, &old_ranged, idx, 10, (round as u64) + 1, None);
                }
            }
            let t0 = Instant::now();
            let mut swept_pages = 0usize;
            let mut retired_n = 0usize;
            for (p, page) in old_table.0.iter().enumerate() {
                let Some(page) = page.get() else { continue };
                swept_pages += 1;
                for (n, e) in page.iter().enumerate() {
                    let used = e.used.load(Relaxed);
                    if used == 0 {
                        continue;
                    }
                    let key = e.key.load(Acquire);
                    if key != 0 && (used + IDLE_FRAMES >= 100 || e.key.compare_exchange(key, 0, AcqRel, Relaxed).is_err()) {
                        continue;
                    }
                    let Ok(mut held) = e.kept.try_lock() else { continue };
                    if e.key.load(Acquire) != 0 {
                        continue;
                    }
                    e.used.store(0, Relaxed);
                    e.view.store(std::ptr::null_mut(), Release);
                    if let Some(kept) = held.take() {
                        let ready = old_order.lock().unwrap().retire_batch(std::iter::once(Ended::Kept(kept)));
                        old_allocs += 1;
                        old_bytes += ready.capacity() * std::mem::size_of::<Ended>();
                        retired_n += 1;
                        black_box(ready);
                    }
                    if let Some(ranged) = old_ranged.lock().unwrap().as_mut() {
                        ranged.remove((p * PAGE + n) as u32);
                    }
                }
            }
            old_max_pages = old_max_pages.max(swept_pages);
            old_max_retired = old_max_retired.max(retired_n);
            old_samples.push(t0.elapsed().as_nanos() as u64);
        }

        let new_table = Table([const { OnceLock::new() }; PAGES]);
        let new_ranged = Mutex::new(None);
        for p in 0..ALLOC_PAGES {
            init_page(&new_table, p);
        }
        let cursor = AtomicUsize::new(0);
        let new_order = Mutex::new(Order { serial: 1, live: BTreeSet::new(), ended: VecDeque::new() });
        let mut new_samples = Vec::with_capacity(ROUNDS);
        let mut new_allocs = 0usize;
        let mut new_bytes = 0usize;
        let mut new_max_pages = 0usize;
        let mut new_max_retired = 0usize;
        let mut retired = Vec::with_capacity(ALLOC_PAGES * EXPIRED_PER_PAGE);

        for round in 0..ROUNDS {
            for p in 0..ALLOC_PAGES {
                for j in 0..EXPIRED_PER_PAGE {
                    let idx = (p * PAGE + j) as u32;
                    put_entry(&new_table, &new_ranged, idx, 10, (round as u64) + 1, None);
                }
            }
            let t0 = Instant::now();
            retired.clear();
            let swept_pages = sweep_table_incremental(&new_table, &new_ranged, N::LetGo, &cursor, 100, &mut retired);
            let retired_n = retired.len();
            if !retired.is_empty() {
                let ready = new_order.lock().unwrap().retire_batch(retired.drain(..));
                new_allocs += 1;
                new_bytes += ready.capacity() * std::mem::size_of::<Ended>();
                black_box(ready);
            }
            new_max_pages = new_max_pages.max(swept_pages);
            new_max_retired = new_max_retired.max(retired_n);
            new_samples.push(t0.elapsed().as_nanos() as u64);
        }

        let (op50, op95, op99) = percentiles_us(&mut old_samples);
        let (np50, np95, np99) = percentiles_us(&mut new_samples);
        println!(
            "synthetic_ab_stage_sweep ({ROUNDS} rounds, {ALLOC_PAGES} alloc pages x {EXPIRED_PER_PAGE} expired): \
             old p50={op50:.2}us p95={op95:.2}us p99={op99:.2}us allocs={old_allocs} bytes={old_bytes} max_pages={old_max_pages} max_retired={old_max_retired} | \
             new p50={np50:.2}us p95={np95:.2}us p99={np99:.2}us allocs={new_allocs} bytes={new_bytes} max_pages={new_max_pages} max_retired={new_max_retired}"
        );
    }

    #[test]
    fn key_hasher_mixes_each_word_and_trailing_byte() {
        let hash = |bytes: &[u8]| {
            let mut h = KeyHasher::default();
            h.write_usize(0x1234);
            h.write(bytes);
            h.finish()
        };
        let mut data: [u8; 65] = std::array::from_fn(|i| i as u8);
        let mut expected = KeyHasher::default();
        expected.write_usize(0x1234);
        expected.write_usize(12);
        expected.write_u64(u64::from_ne_bytes([1, 2, 3, 4, 5, 6, 7, 8]));
        expected.write_u32(u32::from_ne_bytes([9, 10, 11, 12]));
        assert_eq!(hash(&data[1..13]), expected.finish());

        for len in 0..=64 {
            let bytes = &mut data[1..1 + len];
            let original = hash(bytes);
            for i in 0..len {
                bytes[i] ^= 0x80;
                assert_ne!(hash(bytes), original, "length {len}, byte {i}");
                bytes[i] ^= 0x80;
            }
        }
    }

    #[test]
    fn promoted_table_keys_match_borrowed_slots_after_growth() {
        let mut bundles = crate::host::FastMap::default();
        for i in 0..128u32 {
            bundles.insert(vec![7, i, 9, 0x1234, 0x8000_0000], i);
        }
        for i in 0..128u32 {
            let slots = [7, i, 9, 0x1234, 0x8000_0000];
            assert_eq!(bundles.get(slots.as_slice()), Some(&i));
            assert_eq!(bundles.get(&slots[..4]), None);
            assert_eq!(bundles.get([7, i, 9, 0x1234, 0].as_slice()), None);
        }
    }
}
