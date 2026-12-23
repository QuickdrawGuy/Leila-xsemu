use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}, fence};
use std::sync::{Arc, Mutex, RwLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Class {
    Streamed = 0,
    WcHeap = 1,
}

#[cfg(feature = "diagnostics")]
pub(crate) const CLASSES: usize = 2;

pub(crate) struct Final {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) generation: u64,
    pub(crate) class: Class,
    pub(crate) origin: usize,
    #[cfg(feature = "diagnostics")]
    pub(crate) how: &'static str,
    #[cfg(feature = "diagnostics")]
    chain: [u64; crate::writers::DEPTH],
    #[cfg(feature = "diagnostics")]
    check: check::State,
}

#[derive(Clone, Copy, Debug)]
struct ClassBounds {
    count: usize,
    min: usize,
    max: usize,
}

impl ClassBounds {
    const EMPTY: Self = Self {
        count: 0,
        min: usize::MAX,
        max: 0,
    };
}

struct FinalsTable {
    map: BTreeMap<usize, Arc<Final>>,
    classes: [ClassBounds; 2],
}

impl FinalsTable {
    const fn new() -> Self {
        Self {
            map: BTreeMap::new(),
            classes: [ClassBounds::EMPTY; 2],
        }
    }

    fn recompute_bounds(&mut self) {
        self.classes = [ClassBounds::EMPTY; 2];
        for f in self.map.values() {
            let c = &mut self.classes[f.class as usize];
            c.count += 1;
            c.min = c.min.min(f.start);
            c.max = c.max.max(f.end);
        }
    }

    fn note_removed(&mut self, gone: &[Arc<Final>]) {
        let mut removed_count = [0usize; 2];
        let mut min_removed_start = [None::<usize>; 2];
        let mut max_removed_start = [None::<usize>; 2];

        for f in gone {
            let idx = f.class as usize;
            let c = self.classes[idx];
            removed_count[idx] += 1;
            if f.start == c.min {
                min_removed_start[idx] = Some(f.start);
            }
            if f.end == c.max {
                max_removed_start[idx] = Some(f.start);
            }
        }

        for class in [Class::Streamed, Class::WcHeap] {
            let idx = class as usize;
            let n = removed_count[idx];
            if n == 0 {
                continue;
            }
            let c = &mut self.classes[idx];
            c.count -= n;
            if c.count == 0 {
                *c = ClassBounds::EMPTY;
                continue;
            }
            if let Some(old_min) = min_removed_start[idx] {
                c.min = self
                    .map
                    .range(old_min..)
                    .find(|(_, r)| r.class == class)
                    .map_or(usize::MAX, |(_, r)| r.start);
            }
            if let Some(old_max_start) = max_removed_start[idx] {
                c.max = self
                    .map
                    .range(..old_max_start)
                    .rev()
                    .find(|(_, r)| r.class == class)
                    .map_or(0, |(_, r)| r.end);
            }
        }
    }

    fn remove_overlapping(&mut self, from: usize, to: usize) -> Vec<Arc<Final>> {
        let gone = overlapping(&self.map, from, to);
        if gone.is_empty() {
            return gone;
        }
        for f in &gone {
            self.map.remove(&f.start);
        }
        self.note_removed(&gone);
        gone
    }

    fn insert_replacing(&mut self, entry: Arc<Final>) -> Vec<Arc<Final>> {
        let gone = self.remove_overlapping(entry.start, entry.end);
        let class = entry.class;
        let (start, end) = (entry.start, entry.end);
        let prev = self.map.insert(start, entry);
        if prev.is_some() {
            self.recompute_bounds();
        } else {
            let c = &mut self.classes[class as usize];
            c.count += 1;
            c.min = c.min.min(start);
            c.max = c.max.max(end);
        }
        gone
    }

    fn remove_origin(&mut self, class: Class, origin: usize) -> Vec<Arc<Final>> {
        let starts: Vec<usize> = self
            .map
            .range(origin..)
            .take_while(|(_, f)| f.class == class && f.origin == origin)
            .map(|(&start, _)| start)
            .collect();
        if starts.is_empty() {
            return Vec::new();
        }
        let gone: Vec<Arc<Final>> = starts.iter().filter_map(|s| self.map.remove(s)).collect();
        if !gone.is_empty() {
            self.note_removed(&gone);
        }
        gone
    }
}

#[repr(align(64))]
struct FinalsFast {
    seq: AtomicU64,
    streamed_count: AtomicUsize,
    streamed_min: AtomicUsize,
    streamed_max: AtomicUsize,
    wc_count: AtomicUsize,
    wc_min: AtomicUsize,
    wc_max: AtomicUsize,
}

impl FinalsFast {
    const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            streamed_count: AtomicUsize::new(0),
            streamed_min: AtomicUsize::new(usize::MAX),
            streamed_max: AtomicUsize::new(0),
            wc_count: AtomicUsize::new(0),
            wc_min: AtomicUsize::new(usize::MAX),
            wc_max: AtomicUsize::new(0),
        }
    }

    fn begin_publish(&self) -> u64 {
        let s = self.seq.load(Relaxed);
        debug_assert_eq!(s & 1, 0);
        self.seq.store(s.wrapping_add(1), Relaxed);
        fence(Release);
        s
    }

    fn end_publish(&self, s: u64, table: &FinalsTable) {
        let [streamed, wc] = table.classes;
        self.streamed_count.store(streamed.count, Relaxed);
        self.streamed_min.store(streamed.min, Relaxed);
        self.streamed_max.store(streamed.max, Relaxed);
        self.wc_count.store(wc.count, Relaxed);
        self.wc_min.store(wc.min, Relaxed);
        self.wc_max.store(wc.max, Relaxed);
        self.seq.store(s.wrapping_add(2), Release);
    }

    #[inline]
    fn snapshot(&self) -> Option<[ClassBounds; 2]> {
        let s1 = self.seq.load(Acquire);
        if s1 & 1 != 0 {
            return None;
        }
        let streamed = ClassBounds {
            count: self.streamed_count.load(Relaxed),
            min: self.streamed_min.load(Relaxed),
            max: self.streamed_max.load(Relaxed),
        };
        let wc = ClassBounds {
            count: self.wc_count.load(Relaxed),
            min: self.wc_min.load(Relaxed),
            max: self.wc_max.load(Relaxed),
        };
        fence(Acquire);
        if self.seq.load(Acquire) != s1 {
            return None;
        }
        Some([streamed, wc])
    }
}

struct FinalsIndex {
    table: RwLock<FinalsTable>,
    fast: FinalsFast,
}

impl FinalsIndex {
    const fn new() -> Self {
        Self {
            table: RwLock::new(FinalsTable::new()),
            fast: FinalsFast::new(),
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, FinalsTable> {
        self.table.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, FinalsTable> {
        self.table.write().unwrap_or_else(|e| e.into_inner())
    }

    #[inline]
    fn may_meet(&self, from: usize, to: usize) -> bool {
        if from >= to {
            return false;
        }
        let Some([streamed, wc]) = self.fast.snapshot() else {
            return true;
        };
        (streamed.count > 0 && from < streamed.max && to > streamed.min)
            || (wc.count > 0 && from < wc.max && to > wc.min)
    }

    #[inline]
    fn may_meet_class(&self, class: Class, from: usize, to: usize) -> bool {
        if from >= to {
            return false;
        }
        let Some(classes) = self.fast.snapshot() else {
            return true;
        };
        let c = classes[class as usize];
        c.count > 0 && from < c.max && to > c.min
    }

    #[inline]
    fn may_have_origin_at_or_after(&self, class: Class, origin: usize) -> bool {
        let Some(classes) = self.fast.snapshot() else {
            return true;
        };
        let c = classes[class as usize];
        c.count > 0 && origin <= c.max
    }

    #[inline]
    fn in_class(&self, class: Class, at: usize) -> bool {
        let to = at.saturating_add(1);
        if !self.may_meet_class(class, at, to) {
            return false;
        }
        self.read()
            .map
            .range(..=at)
            .next_back()
            .is_some_and(|(_, f)| at < f.end && f.class == class)
    }

    fn insert_replacing(&self, entry: Arc<Final>) -> Vec<Arc<Final>> {
        let mut table = self.write();
        let s = self.fast.begin_publish();
        let gone = table.insert_replacing(entry);
        self.fast.end_publish(s, &table);
        gone
    }

    fn remove_overlapping(&self, from: usize, to: usize) -> Vec<Arc<Final>> {
        let mut table = self.write();
        if !has_overlapping(&table.map, from, to) {
            return Vec::new();
        }
        let s = self.fast.begin_publish();
        let gone = table.remove_overlapping(from, to);
        self.fast.end_publish(s, &table);
        gone
    }

    fn remove_origin(&self, class: Class, origin: usize) -> Vec<Arc<Final>> {
        if !self.may_have_origin_at_or_after(class, origin) {
            return Vec::new();
        }
        if !self
            .read()
            .map
            .range(origin..)
            .next()
            .is_some_and(|(_, f)| f.class == class && f.origin == origin)
        {
            return Vec::new();
        }
        let mut table = self.write();
        if !table
            .map
            .range(origin..)
            .next()
            .is_some_and(|(_, f)| f.class == class && f.origin == origin)
        {
            return Vec::new();
        }
        let s = self.fast.begin_publish();
        let gone = table.remove_origin(class, origin);
        self.fast.end_publish(s, &table);
        gone
    }
}

static FINALS: FinalsIndex = FinalsIndex::new();
static GENERATION: AtomicU64 = AtomicU64::new(1);

fn finals() -> std::sync::RwLockReadGuard<'static, FinalsTable> {
    FINALS.read()
}

#[inline]
pub(crate) fn touches(from: usize, to: usize) -> bool {
    FINALS.may_meet(from, to)
}

#[inline]
fn has_overlapping(map: &BTreeMap<usize, Arc<Final>>, from: usize, to: usize) -> bool {
    map.range(..to).next_back().is_some_and(|(_, f)| f.end > from)
}

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
fn overlapping(map: &BTreeMap<usize, Arc<Final>>, from: usize, to: usize) -> Vec<Arc<Final>> {
    let mut v: Vec<Arc<Final>> =
        map.range(..to).rev().take_while(|(_, f)| f.end > from).map(|(_, f)| f.clone()).collect();
    v.reverse();
    v
}

enum SmallFinals {
    One(Arc<Final>),
    Many(Vec<Arc<Final>>),
}

impl SmallFinals {
    #[inline]
    fn as_slice(&self) -> &[Arc<Final>] {
        match self {
            SmallFinals::One(f) => std::slice::from_ref(f),
            SmallFinals::Many(v) => v.as_slice(),
        }
    }
}

fn overlapping_small(map: &BTreeMap<usize, Arc<Final>>, from: usize, to: usize) -> Option<SmallFinals> {
    if from >= to {
        return None;
    }
    let mut iter = map.range(..to).rev().take_while(|(_, f)| f.end > from);
    let first = iter.next()?.1.clone();
    let Some((_, second)) = iter.next() else {
        return Some(SmallFinals::One(first));
    };
    let mut v = Vec::with_capacity(4);
    v.push(first);
    v.push(second.clone());
    v.extend(iter.map(|(_, f)| f.clone()));
    v.reverse();
    Some(SmallFinals::Many(v))
}

#[inline]
pub(crate) fn in_class(class: Class, at: usize) -> bool {
    FINALS.in_class(class, at)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn meeting(from: usize, to: usize) -> Vec<Arc<Final>> {
    if !touches(from, to) {
        return Vec::new();
    }
    overlapping(&finals().map, from, to)
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum Ended {
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    Replaced,
    Released,
    ReleasedInMap,
    CopiedBack,
    Written,
    LockOpened,
    BufferReleased,
    Allocated,
}

#[cfg(feature = "diagnostics")]
pub(crate) const ENDS: usize = 8;

fn gone_for(gone: &[Arc<Final>], why: Ended) {
    #[cfg(feature = "diagnostics")]
    for f in gone {
        counts::gone(f.class, f.end - f.start);
        counts::ended(f.class, why);
        if f.class == Class::WcHeap && matches!(why, Ended::CopiedBack | Ended::Written) {
            crate::wcheap::ended_by_us(f);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (gone, why);
}

pub(crate) fn end(from: usize, to: usize, why: Ended) {
    if !touches(from, to) {
        return;
    }
    #[cfg(feature = "diagnostics")]
    if matches!(why, Ended::LockOpened) {
        let over = overlapping(&finals().map, from, to);
        if over.is_empty() {
            return;
        }
        for f in &over {
            check::again(f, "the next lock");
        }
    } else if !has_overlapping(&finals().map, from, to) {
        return;
    }
    #[cfg(not(feature = "diagnostics"))]
    if !has_overlapping(&finals().map, from, to) {
        return;
    }
    let gone = FINALS.remove_overlapping(from, to);
    gone_for(&gone, why);
}

pub(crate) fn end_origin(class: Class, origin: usize, why: Ended) {
    let gone = FINALS.remove_origin(class, origin);
    gone_for(&gone, why);
}

pub(crate) fn make(class: Class, start: usize, end: usize, origin: usize, how: &'static str) -> u64 {
    let generation = GENERATION.fetch_add(1, Relaxed);
    #[cfg(feature = "diagnostics")]
    let chain = if check::on(class) { crate::writers::title_chain() } else { Default::default() };
    #[cfg(not(feature = "diagnostics"))]
    let _ = how;
    let entry = Arc::new(Final {
        start,
        end,
        generation,
        class,
        origin,
        #[cfg(feature = "diagnostics")]
        how,
        #[cfg(feature = "diagnostics")]
        chain,
        #[cfg(feature = "diagnostics")]
        check: Default::default(),
    });
    let gone = FINALS.insert_replacing(entry);
    gone_for(&gone, Ended::Replaced);
    #[cfg(feature = "diagnostics")]
    counts::made(class, end - start);
    generation
}

pub(crate) fn written(at: usize, len: usize, copy_back: bool) {
    if len == 0 {
        return;
    }
    let why = if copy_back { Ended::CopiedBack } else { Ended::Written };
    let to = at.saturating_add(len);
    end(at, to, why);
    if let Some(bound) = crate::streamed::alias(at) {
        end(bound, bound.saturating_add(len), why);
    }
}

pub(crate) fn remapped(at: usize, len: usize) {
    #[cfg(feature = "diagnostics")]
    if touches(at, at.saturating_add(len)) {
        for f in overlapping(&finals().map, at, at.saturating_add(len)) {
            counts::add(f.class, counts::REMAPS, 1);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (at, len);
}

#[derive(Default)]
pub(crate) struct Held(Mutex<BTreeMap<usize, (u64, Vec<(usize, usize)>)>>);

impl Held {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<usize, (u64, Vec<(usize, usize)>)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn mark_batch(&self, uploaded: &[(usize, usize, &Arc<Final>)]) {
        let mut held = self.lock();
        for &(a, b, f) in uploaded {
            let entry = held.entry(f.start).or_insert_with(|| (f.generation, Vec::new()));
            if entry.0 != f.generation {
                continue;
            }
            merge_interval(&mut entry.1, a, b);
        }
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn holds(&self, f: &Final, a: usize, b: usize) -> usize {
        let held = self.lock();
        match held.get(&f.start) {
            Some((generation, parts)) if *generation == f.generation => {
                let mut absent = 0usize;
                for_each_missing(parts, a, b, |x, y| absent += y - x);
                (b - a) - absent
            }
            _ => 0,
        }
    }
}

fn merge_interval(parts: &mut Vec<(usize, usize)>, a: usize, b: usize) {
    if parts.is_empty() {
        parts.push((a, b));
        return;
    }
    if let Some(last) = parts.last_mut()
        && a >= last.0
    {
        if a <= last.1 {
            last.1 = last.1.max(b);
        } else {
            parts.push((a, b));
        }
        return;
    }
    parts.push((a, b));
    parts.sort_unstable();
    let mut write = 0usize;
    for read in 1..parts.len() {
        let (x, y) = parts[read];
        if x <= parts[write].1 {
            parts[write].1 = parts[write].1.max(y);
        } else {
            write += 1;
            parts[write] = (x, y);
        }
    }
    parts.truncate(write + 1);
}

#[inline]
fn for_each_missing(parts: &[(usize, usize)], a: usize, b: usize, mut emit: impl FnMut(usize, usize)) {
    if a >= b {
        return;
    }
    if let [(x, y)] = parts
        && *x <= a
        && b <= *y
    {
        return;
    }
    let mut at = a;
    for &(x, y) in parts {
        if y <= at {
            continue;
        }
        if x >= b {
            break;
        }
        if x > at {
            emit(at, x);
        }
        at = at.max(y);
        if at >= b {
            return;
        }
    }
    if at < b {
        emit(at, b);
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Path {
    Refresh,
    BySize,
}

pub(crate) fn refresh(
    held: &Held,
    from: usize,
    to: usize,
    path: Path,
    mut copy: impl FnMut(usize, usize) -> usize,
) -> Option<(Vec<(usize, usize)>, usize)> {
    if !touches(from, to) {
        return None;
    }
    let found = overlapping_small(&finals().map, from, to)?;
    let finals = found.as_slice();
    let mut plain = Vec::new();
    let mut upload: Vec<(usize, usize, &Arc<Final>)> = Vec::new();
    #[cfg(feature = "diagnostics")]
    let mut passed: Vec<&Arc<Final>> = Vec::new();
    #[cfg(feature = "diagnostics")]
    let mut skipped = [0usize; CLASSES];
    {
        let mut h = held.lock();
        let mut stale_first: Option<usize> = None;
        let mut stale_rest: Vec<usize> = Vec::new();
        for (&start, &(generation, _)) in h.range(from..to) {
            let live = finals
                .binary_search_by_key(&start, |f| f.start)
                .is_ok_and(|idx| finals[idx].generation == generation);
            if !live {
                if stale_first.is_none() {
                    stale_first = Some(start);
                } else {
                    stale_rest.push(start);
                }
            }
        }
        if let Some(first) = stale_first {
            h.remove(&first);
            for start in stale_rest {
                h.remove(&start);
            }
        }
        let mut at = from;
        for f in finals {
            let (a, b) = (f.start.max(from), f.end.min(to));
            if at < a {
                plain.push((at, a));
            }
            let entry = h.entry(f.start).or_insert_with(|| (f.generation, Vec::new()));
            if entry.0 != f.generation {
                entry.0 = f.generation;
                entry.1.clear();
            }
            #[cfg(feature = "diagnostics")]
            let mut taking = 0usize;
            for_each_missing(&entry.1, a, b, |x, y| {
                #[cfg(feature = "diagnostics")]
                {
                    taking += y - x;
                }
                upload.push((x, y, f));
            });
            #[cfg(feature = "diagnostics")]
            if taking < b - a {
                skipped[f.class as usize] += b - a - taking;
                passed.push(f);
            }
            at = b;
        }
        if at < to {
            plain.push((at, to));
        }
    }
    let mut copied = 0;
    if !upload.is_empty() {
        for &(a, b, f) in &upload {
            copied += copy(a, b);
            #[cfg(feature = "diagnostics")]
            {
                counts::uploaded(f.class, path, b - a);
                check::taken(f);
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = f;
        }
        held.mark_batch(&upload);
    }
    #[cfg(feature = "diagnostics")]
    {
        let nothing_else = upload.is_empty() && plain.is_empty();
        let mut met = [false; CLASSES];
        for f in finals {
            met[f.class as usize] = true;
        }
        for class in [Class::Streamed, Class::WcHeap] {
            if met[class as usize] {
                counts::skipped(class, path, skipped[class as usize], nothing_else);
            }
        }
        for f in passed {
            check::passed(f);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = path;
    Some((plain, copied))
}

#[cfg(feature = "diagnostics")]
pub(crate) fn view_bound(at: usize, len: usize) {
    let end = at.saturating_add(len.max(1));
    let over: Vec<Arc<Final>> = if touches(at, end) {
        overlapping(&finals().map, at, end).into_iter().filter(|f| f.class == Class::Streamed).collect()
    } else {
        Vec::new()
    };
    let which = match over.as_slice() {
        [] => counts::VIEWS_OUTSIDE,
        [f] if f.start <= at && end <= f.end => counts::VIEWS_INSIDE,
        _ => counts::VIEWS_PARTLY,
    };
    counts::add(Class::Streamed, which, 1);
}

#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Reader {
    Other = 0,
    Refresh,
    BySize,
    Once,
    Check,
}

#[cfg(feature = "diagnostics")]
pub(crate) const READERS: usize = 5;

#[cfg(feature = "diagnostics")]
thread_local! {
    static READING: std::cell::Cell<Reader> = const { std::cell::Cell::new(Reader::Other) };
}

#[cfg(feature = "diagnostics")]
pub(crate) fn reading(reader: Reader) {
    READING.set(reader);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn read(from: usize, len: usize) {
    let reader = READING.replace(Reader::Other);
    let to = from.saturating_add(len);
    if !touches(from, to) {
        return;
    }
    for f in overlapping(&finals().map, from, to) {
        counts::add(f.class, counts::READ_INSIDE + reader as usize, (f.end.min(to) - f.start.max(from)) as u64);
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) mod counts {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::{CLASSES, Class, ENDS, Ended, Path, READERS};

    static NOW: [[AtomicU64; 2]; CLASSES] = [const { [const { AtomicU64::new(0) }; 2] }; CLASSES];

    pub(crate) const MADE: usize = 0;
    pub(crate) const MADE_BYTES: usize = 1;
    pub(crate) const ENDED: usize = 2;
    pub(crate) const REMAPS: usize = ENDED + ENDS;
    pub(crate) const SKIPS: usize = REMAPS + 1;
    pub(crate) const SKIP_BYTES: usize = SKIPS + 2;
    pub(crate) const SKIPPED_WHOLE: usize = SKIP_BYTES + 2;
    pub(crate) const UPLOADS: usize = SKIPPED_WHOLE + 2;
    pub(crate) const UPLOAD_BYTES: usize = UPLOADS + 2;
    pub(crate) const VIEWS_INSIDE: usize = UPLOAD_BYTES + 2;
    pub(crate) const VIEWS_PARTLY: usize = VIEWS_INSIDE + 1;
    pub(crate) const VIEWS_OUTSIDE: usize = VIEWS_PARTLY + 1;
    pub(crate) const READ_INSIDE: usize = VIEWS_OUTSIDE + 1;
    pub(crate) const CHECKS: usize = READ_INSIDE + READERS;
    pub(crate) const CHECK_BYTES: usize = CHECKS + 1;
    pub(crate) const N: usize = CHECK_BYTES + 1;

    static FRAME: [[AtomicU64; N]; CLASSES] = [const { [const { AtomicU64::new(0) }; N] }; CLASSES];
    static EVER: [[AtomicU64; 3]; CLASSES] = [const { [const { AtomicU64::new(0) }; 3] }; CLASSES];
    pub(crate) const EVER_COPIED_BACK: usize = 0;
    pub(crate) const EVER_CHANGED: usize = 1;
    pub(crate) const EVER_UNREADABLE: usize = 2;

    pub(crate) fn add(class: Class, what: usize, n: u64) {
        FRAME[class as usize][what].fetch_add(n, Relaxed);
    }

    pub(crate) fn take(class: Class) -> [u64; N] {
        std::array::from_fn(|i| FRAME[class as usize][i].swap(0, Relaxed))
    }

    pub(crate) fn now(class: Class) -> (u64, u64) {
        (NOW[class as usize][0].load(Relaxed), NOW[class as usize][1].load(Relaxed))
    }

    pub(crate) fn ever(class: Class, what: usize) -> u64 {
        EVER[class as usize][what].load(Relaxed)
    }

    pub(super) fn ever_add(class: Class, what: usize) -> u64 {
        EVER[class as usize][what].fetch_add(1, Relaxed) + 1
    }

    pub(super) fn made(class: Class, size: usize) {
        add(class, MADE, 1);
        add(class, MADE_BYTES, size as u64);
        NOW[class as usize][0].fetch_add(1, Relaxed);
        NOW[class as usize][1].fetch_add(size as u64, Relaxed);
    }

    pub(super) fn gone(class: Class, size: usize) {
        NOW[class as usize][0].fetch_sub(1, Relaxed);
        NOW[class as usize][1].fetch_sub(size as u64, Relaxed);
    }

    pub(super) fn ended(class: Class, why: Ended) {
        add(class, ENDED + why as usize, 1);
        if matches!(why, Ended::CopiedBack) {
            ever_add(class, EVER_COPIED_BACK);
        }
    }

    pub(super) fn skipped(class: Class, path: Path, bytes: usize, whole: bool) {
        if bytes > 0 {
            add(class, SKIPS + path as usize, 1);
            add(class, SKIP_BYTES + path as usize, bytes as u64);
        }
        if whole {
            add(class, SKIPPED_WHOLE + path as usize, 1);
        }
    }

    pub(super) fn uploaded(class: Class, path: Path, bytes: usize) {
        add(class, UPLOADS + path as usize, 1);
        add(class, UPLOAD_BYTES + path as usize, bytes as u64);
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) mod check {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    use std::sync::{Mutex, OnceLock};

    use super::{CLASSES, Class, Final, Reader, counts};

    pub(crate) fn on(class: Class) -> bool {
        static ON: [OnceLock<bool>; CLASSES] = [const { OnceLock::new() }; CLASSES];
        *ON[class as usize].get_or_init(|| {
            let (variable, words) = match class {
                Class::Streamed => (
                    "LEILA_STREAMED_FINAL_CHECK",
                    "streamed chunks checked (LEILA_STREAMED_FINAL_CHECK=1): each final range's title bytes are \
                     checksummed at its first copy and again, once a frame, whenever a copy of it is passed over",
                ),
                Class::WcHeap => (
                    "LEILA_WCHEAP_FINAL_CHECK",
                    "write-combined heap checked (LEILA_WCHEAP_FINAL_CHECK=1): each final range's title bytes are \
                     checksummed at its first copy and again, once a frame, whenever a copy of it is passed over; no \
                     lock of the title's is open on a final range, so a change is a write outside every lock seen",
                ),
            };
            let on = std::env::var_os(variable).is_some_and(|v| v == "1");
            if on {
                tracing::debug!("{words}");
            }
            on
        })
    }

    #[derive(Default)]
    pub(super) struct State {
        sum: Mutex<Option<Option<u64>>>,
        frame: AtomicU64,
        said: AtomicBool,
    }

    fn sum(class: Class, start: usize, end: usize) -> Option<u64> {
        thread_local! {
            static SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        SCRATCH.with(|s| {
            let mut s = s.borrow_mut();
            s.clear();
            s.resize(end - start, 0);
            super::reading(Reader::Check);
            if !crate::host::read_into(start as *const u8, &mut s) {
                return None;
            }
            counts::add(class, counts::CHECK_BYTES, (end - start) as u64);
            let hash = blake3::hash(&s);
            let mut first = [0u8; 8];
            first.copy_from_slice(&hash.as_bytes()[..8]);
            Some(u64::from_le_bytes(first))
        })
    }

    pub(super) fn taken(f: &Final) {
        if !on(f.class) {
            return;
        }
        let mut kept = f.check.sum.lock().unwrap_or_else(|e| e.into_inner());
        if kept.is_none() {
            let now = sum(f.class, f.start, f.end);
            if now.is_none() {
                counts::ever_add(f.class, counts::EVER_UNREADABLE);
            }
            *kept = Some(now);
        }
    }

    pub(super) fn passed(f: &Final) {
        if !on(f.class) {
            return;
        }
        let frame = crate::frame::current() + 1;
        if f.check.frame.swap(frame, Relaxed) == frame {
            return;
        }
        again(f, "a copy passing over it");
    }

    pub(super) fn again(f: &Final, found: &'static str) {
        if !on(f.class) {
            return;
        }
        let Some(Some(first)) = *f.check.sum.lock().unwrap_or_else(|e| e.into_inner()) else {
            return;
        };
        counts::add(f.class, counts::CHECKS, 1);
        let Some(now) = sum(f.class, f.start, f.end) else {
            return;
        };
        if now != first && !super::finals().map.get(&f.start).is_some_and(|g| g.generation == f.generation) {
            return;
        }
        if now != first && !f.check.said.swap(true, Relaxed) {
            let n = counts::ever_add(f.class, counts::EVER_CHANGED);
            match f.class {
                Class::Streamed => tracing::warn!(
                    address = format_args!("{:#x}", f.start),
                    title_address = format_args!("{:#x}", f.origin),
                    size = f.end - f.start,
                    generation = f.generation,
                    ranges_so_far = n,
                    "streamed chunks: a final range's title bytes changed after its placement \
                     (LEILA_STREAMED_FINAL_CHECK; said once per range)"
                ),
                Class::WcHeap => tracing::warn!(
                    address = format_args!("{:#x}", f.start),
                    buffer = format_args!("{:#x}", f.origin),
                    size = f.end - f.start,
                    generation = f.generation,
                    made_final_by = f.how,
                    its_callers = crate::writers::chain_text(&f.chain),
                    found_at = found,
                    ranges_so_far = n,
                    "write-combined heap: a final range's title bytes changed with no lock of the title's open on it \
                     (LEILA_WCHEAP_FINAL_CHECK; said once per range)"
                ),
            }
        }
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    crate::streamed::report(frames);
    crate::wcheap::report(frames);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_final(class: Class, start: usize, end: usize, origin: usize, generation: u64) -> Arc<Final> {
        Arc::new(Final {
            start,
            end,
            generation,
            class,
            origin,
            #[cfg(feature = "diagnostics")]
            how: "test",
            #[cfg(feature = "diagnostics")]
            chain: Default::default(),
            #[cfg(feature = "diagnostics")]
            check: Default::default(),
        })
    }

    #[test]
    fn model_based_remove_overlapping_and_bounds_match_full_recomputation() {
        fn exact_bounds(map: &BTreeMap<usize, Arc<Final>>) -> [ClassBounds; 2] {
            let mut out = [ClassBounds::EMPTY; 2];
            for f in map.values() {
                let c = &mut out[f.class as usize];
                c.count += 1;
                c.min = c.min.min(f.start);
                c.max = c.max.max(f.end);
            }
            out
        }

        fn assert_bounds_exact(idx: &FinalsIndex, context: &str) {
            let snap = idx.fast.snapshot().expect("no concurrent writer");
            let table = idx.read();
            let expected = exact_bounds(&table.map);
            for class in [Class::Streamed, Class::WcHeap] {
                let a = snap[class as usize];
                let b = expected[class as usize];
                assert_eq!(
                    (a.count, a.min, a.max),
                    (b.count, b.min, b.max),
                    "class={class:?} mismatch after {context}: got={a:?} expected={b:?}"
                );
            }
            for f in table.map.values() {
                assert!(
                    idx.may_meet(f.start, f.end),
                    "false negative may_meet({:#x}..{:#x}) after {context}",
                    f.start,
                    f.end
                );
                assert!(
                    idx.may_meet_class(f.class, f.start, f.end),
                    "false negative may_meet_class({:?}, {:#x}..{:#x}) after {context}",
                    f.class,
                    f.start,
                    f.end
                );
                assert!(idx.may_meet(f.start, f.start + 1));
                assert!(idx.may_meet(f.end - 1, f.end));
            }
            for probe_base in [0x0800usize, 0x1_0000usize] {
                for slot in 0..16usize {
                    let from = probe_base + slot * 0x4000;
                    let to = from + 0x2800;
                    let hits = overlapping(&table.map, from, to);
                    if !hits.is_empty() {
                        assert!(
                            idx.may_meet(from, to),
                            "false negative may_meet({from:#x}..{to:#x}) with map candidate after {context}"
                        );
                        for f in &hits {
                            assert!(idx.may_meet_class(f.class, from, to));
                        }
                    }
                }
            }
        }

        let idx = FinalsIndex::new();
        let mut gen_id = 1u64;
        let mut next_gen = || {
            let g = gen_id;
            gen_id += 1;
            g
        };

        idx.insert_replacing(make_final(Class::WcHeap, 0x2000, 0x3000, 0x2000, next_gen()));
        assert_bounds_exact(&idx, "insert sole WcHeap");
        idx.remove_overlapping(0x2000, 0x3000);
        assert_bounds_exact(&idx, "remove sole WcHeap");
        assert_eq!(idx.fast.snapshot().unwrap()[Class::WcHeap as usize].count, 0);

        idx.insert_replacing(make_final(Class::Streamed, 0x1000, 0x2000, 0x1000, next_gen()));
        idx.insert_replacing(make_final(Class::Streamed, 0x3000, 0x4000, 0x3000, next_gen()));
        idx.insert_replacing(make_final(Class::Streamed, 0x5000, 0x6000, 0x5000, next_gen()));
        assert_bounds_exact(&idx, "insert 3 Streamed");
        idx.remove_overlapping(0x1000, 0x2000);
        assert_bounds_exact(&idx, "remove first Streamed");
        idx.remove_overlapping(0x5000, 0x6000);
        assert_bounds_exact(&idx, "remove last Streamed");
        idx.remove_overlapping(0x3000, 0x4000);
        assert_bounds_exact(&idx, "remove final remaining Streamed");

        idx.insert_replacing(make_final(Class::WcHeap, 0x1000, 0x2000, 0x1000, next_gen()));
        idx.insert_replacing(make_final(Class::Streamed, 0x2000, 0x3000, 0x2000, next_gen()));
        idx.insert_replacing(make_final(Class::WcHeap, 0x3000, 0x4000, 0x3000, next_gen()));
        idx.insert_replacing(make_final(Class::Streamed, 0x4000, 0x5000, 0x4000, next_gen()));
        idx.insert_replacing(make_final(Class::WcHeap, 0x6000, 0x7000, 0x6000, next_gen()));
        idx.insert_replacing(make_final(Class::Streamed, 0x7000, 0x8000, 0x7000, next_gen()));
        assert_bounds_exact(&idx, "insert interleaved mixed-class ranges");
        let gone = idx.remove_overlapping(0x1000, 0x5000);
        assert_eq!(gone.len(), 4);
        assert_bounds_exact(&idx, "remove multi mixed-class (first=WcHeap, last=Streamed)");
        idx.insert_replacing(make_final(Class::Streamed, 0x5000, 0x6000, 0x5000, next_gen()));
        let gone = idx.remove_overlapping(0x5000, 0x7000);
        assert_eq!(gone.len(), 2);
        assert_bounds_exact(&idx, "remove multi mixed-class (first=Streamed, last=WcHeap)");
        idx.remove_overlapping(0x7000, 0x8000);
        assert_bounds_exact(&idx, "drain all");

        let mut seed = 0xA1B2_C3D4_E5F6_0718u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        for step in 0..1_000usize {
            let op = next() % 10;
            let class = if next() & 1 == 0 { Class::Streamed } else { Class::WcHeap };
            if op < 5 {
                let slot = (next() % 64) as usize;
                let width = 1 + (next() % 4) as usize;
                let start = 0x1_0000 + slot * 0x1000;
                let end = start + width * 0x1000;
                let origin = 0x1_0000 + ((next() % 8) as usize) * 0x1000;
                if step % 4 != 0 && has_overlapping(&idx.read().map, start, end) {
                    continue;
                }
                idx.insert_replacing(make_final(class, start, end, origin, next_gen()));
                assert_bounds_exact(&idx, &format!("step {step} insert {class:?} {start:#x}..{end:#x}"));
            } else if op < 8 {
                let slot = (next() % 64) as usize;
                let width = 1 + (next() % 12) as usize;
                let from = 0x1_0000 + slot * 0x1000;
                let to = from + width * 0x1000;
                idx.remove_overlapping(from, to);
                assert_bounds_exact(&idx, &format!("step {step} remove_overlapping {from:#x}..{to:#x}"));
            } else {
                let origin = 0x1_0000 + ((next() % 8) as usize) * 0x1000;
                idx.remove_origin(class, origin);
                assert_bounds_exact(&idx, &format!("step {step} remove_origin {class:?} {origin:#x}"));
            }
        }
    }

    #[test]
    fn finals_index_per_class_bounds_and_inter_heap_gap_exactness() {
        let idx = FinalsIndex::new();
        let mut reference: BTreeMap<usize, Arc<Final>> = BTreeMap::new();
        let mut gen_id = 1u64;

        let check = |idx: &FinalsIndex, reference: &BTreeMap<usize, Arc<Final>>| {
            let probes = [
                (0x1000usize, 0x1800usize),
                (0x2000, 0x3000),
                (0x2800, 0x3800),
                (0x3000, 0x4000),
                (0x5000, 0x6000),
                (0x8000, 0x9000),
                (0x8800, 0x9800),
                (0xA000, 0xB000),
                (0xC000, 0xD000),
            ];
            for &(from, to) in &probes {
                let ref_over = overlapping(reference, from, to);
                let ref_any = !ref_over.is_empty();
                if ref_any {
                    assert!(idx.may_meet(from, to), "false negative may_meet({from:#x}..{to:#x})");
                }
                assert_eq!(has_overlapping(&idx.read().map, from, to), ref_any);
                for class in [Class::Streamed, Class::WcHeap] {
                    let ref_in = overlapping(reference, from, from + 1).iter().any(|f| f.class == class);
                    assert_eq!(idx.in_class(class, from), ref_in, "in_class({class:?}, {from:#x})");
                }
            }
            let t = idx.read();
            for class in [Class::Streamed, Class::WcHeap] {
                let mut count = 0usize;
                let mut min = usize::MAX;
                let mut max = 0usize;
                for f in reference.values().filter(|f| f.class == class) {
                    count += 1;
                    min = min.min(f.start);
                    max = max.max(f.end);
                }
                let c = t.classes[class as usize];
                assert_eq!((c.count, c.min, c.max), (count, min, max), "bounds for {class:?}");
            }
        };

        check(&idx, &reference);
        assert!(!idx.may_meet(0x2000, 0x3000));
        assert!(!idx.may_meet(0x3000, 0x3000));

        for (class, s, e, orig) in [
            (Class::WcHeap, 0x2000, 0x3000, 0x2000),
            (Class::WcHeap, 0x3000, 0x4000, 0x2000),
            (Class::Streamed, 0x8000, 0x9000, 0x8000),
            (Class::Streamed, 0xA000, 0xB000, 0xA000),
        ] {
            gen_id += 1;
            let f = make_final(class, s, e, orig, gen_id);
            assert!(idx.insert_replacing(f.clone()).is_empty());
            reference.insert(s, f);
            check(&idx, &reference);
        }
        assert!(!idx.may_meet(0x4000, 0x8000));
        assert!(!idx.may_meet_class(Class::Streamed, 0x2000, 0x4000));
        assert!(!idx.may_meet_class(Class::WcHeap, 0x8000, 0xB000));

        gen_id += 1;
        let wide = make_final(Class::Streamed, 0x8800, 0xA800, 0x8800, gen_id);
        let replaced = idx.insert_replacing(wide.clone());
        assert_eq!(replaced.len(), 2);
        reference.remove(&0x8000);
        reference.remove(&0xA000);
        reference.insert(0x8800, wide);
        check(&idx, &reference);

        let gone_wc = idx.remove_origin(Class::WcHeap, 0x2000);
        assert_eq!(gone_wc.len(), 2);
        reference.remove(&0x2000);
        reference.remove(&0x3000);
        check(&idx, &reference);
        assert!(!idx.may_meet_class(Class::WcHeap, 0x2000, 0x4000));

        let gone_s = idx.remove_overlapping(0x8000, 0xB000);
        assert_eq!(gone_s.len(), 1);
        reference.remove(&0x8800);
        check(&idx, &reference);
        assert!(!idx.may_meet(0x0, usize::MAX));
    }

    #[test]
    fn merge_interval_matches_sort_and_coalesce_reference() {
        let ref_merge = |parts: &mut Vec<(usize, usize)>, a: usize, b: usize| {
            parts.push((a, b));
            parts.sort_unstable();
            let mut joined: Vec<(usize, usize)> = Vec::with_capacity(parts.len());
            for &(x, y) in parts.iter() {
                match joined.last_mut() {
                    Some(last) if x <= last.1 => last.1 = last.1.max(y),
                    _ => joined.push((x, y)),
                }
            }
            *parts = joined;
        };

        let mut rng = 0x51a7_3c91u32;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            rng as usize
        };

        for _ in 0..100 {
            let mut fast = Vec::new();
            let mut slow = Vec::new();
            for _ in 0..40 {
                let a = (next() % 64) * 16;
                let b = a + (1 + next() % 8) * 16;
                merge_interval(&mut fast, a, b);
                ref_merge(&mut slow, a, b);
                assert_eq!(fast, slow);
            }
        }
    }

    #[test]
    fn finals_index_concurrent_seqlock_stress() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicBool;

        const READERS: usize = 4;
        const ITERS: usize = 2_000;
        let idx = FinalsIndex::new();
        idx.insert_replacing(make_final(Class::WcHeap, 0x1000_0000, 0x1010_0000, 0x1000_0000, 1));
        idx.insert_replacing(make_final(Class::Streamed, 0x8000_0000, 0x8010_0000, 0x8000_0000, 2));

        let done = AtomicBool::new(false);
        let expanding_published = AtomicUsize::new(0);
        let start = Barrier::new(READERS + 1);
        let (idx_ref, done_ref, exp_ref, start_ref) = (&idx, &done, &expanding_published, &start);

        std::thread::scope(|s| {
            for r in 0..READERS {
                s.spawn(move || {
                    start_ref.wait();
                    let mut n = 0usize;
                    while !done_ref.load(Acquire) || n < 64 {
                        assert!(idx_ref.in_class(Class::WcHeap, 0x1000_1000));
                        assert!(idx_ref.in_class(Class::Streamed, 0x8000_1000));
                        assert!(!idx_ref.in_class(Class::Streamed, 0x1000_1000));
                        assert!(!idx_ref.in_class(Class::WcHeap, 0x7000_0000));
                        assert!(!idx_ref.in_class(Class::Streamed, 0x7000_0000));
                        let k = exp_ref.load(Acquire);
                        if k > 0 {
                            let latest = 0x5000_0000 + (k - 1) * 0x2000;
                            assert!(
                                idx_ref.may_meet(latest, latest + 0x1000),
                                "false negative may_meet on newly expanded range {latest:#x}"
                            );
                            assert!(
                                idx_ref.may_meet_class(Class::WcHeap, latest, latest + 0x1000),
                                "false negative may_meet_class on newly expanded range {latest:#x}"
                            );
                        }
                        let _ = idx_ref.may_meet(0x2000_0000 + ((n + r) & 31) * 0x1_0000, 0x2000_1000 + ((n + r) & 31) * 0x1_0000);
                        n += 1;
                    }
                });
            }
            s.spawn(move || {
                start_ref.wait();
                for step in 0..ITERS {
                    if step % 4 == 0 {
                        let k = step / 4;
                        let base = 0x5000_0000 + k * 0x2000;
                        idx_ref.insert_replacing(make_final(
                            Class::WcHeap,
                            base,
                            base + 0x1000,
                            base,
                            10_000 + k as u64,
                        ));
                        exp_ref.store(k + 1, Release);
                    }
                    let slot = step & 31;
                    let base = 0x2000_0000 + slot * 0x1_0000;
                    if idx_ref.remove_overlapping(base, base + 0x4000).is_empty() {
                        idx_ref.insert_replacing(make_final(
                            Class::WcHeap,
                            base,
                            base + 0x4000,
                            base,
                            10 + step as u64,
                        ));
                    }
                }
                done_ref.store(true, Release);
            });
        });
    }

    #[test]
    fn remove_origin_handles_adjacent_origins_and_classes() {
        let idx = FinalsIndex::new();
        idx.insert_replacing(make_final(Class::Streamed, 0x1000, 0x2000, 0x1000, 1));
        idx.insert_replacing(make_final(Class::WcHeap, 0x2000, 0x3000, 0x2000, 2));
        idx.insert_replacing(make_final(Class::WcHeap, 0x3000, 0x4000, 0x2000, 3));
        idx.insert_replacing(make_final(Class::WcHeap, 0x4000, 0x5000, 0x2000, 4));
        idx.insert_replacing(make_final(Class::WcHeap, 0x5000, 0x6000, 0x5000, 5));
        idx.insert_replacing(make_final(Class::Streamed, 0x6000, 0x7000, 0x6000, 6));

        assert!(idx.remove_origin(Class::Streamed, 0x2000).is_empty());
        assert!(idx.remove_origin(Class::WcHeap, 0x0800).is_empty());
        assert!(idx.remove_origin(Class::WcHeap, 0x9000).is_empty());

        let gone = idx.remove_origin(Class::WcHeap, 0x2000);
        assert_eq!(gone.len(), 3);
        let snap = idx.fast.snapshot().unwrap();
        assert_eq!((snap[Class::WcHeap as usize].count, snap[Class::WcHeap as usize].min, snap[Class::WcHeap as usize].max), (1, 0x5000, 0x6000));
        assert_eq!((snap[Class::Streamed as usize].count, snap[Class::Streamed as usize].min, snap[Class::Streamed as usize].max), (2, 0x1000, 0x7000));
        assert!(!idx.may_meet_class(Class::WcHeap, 0x2000, 0x5000));
        assert!(idx.may_meet_class(Class::WcHeap, 0x5000, 0x6000));

        assert_eq!(idx.remove_origin(Class::WcHeap, 0x5000).len(), 1);
        let snap = idx.fast.snapshot().unwrap();
        assert_eq!((snap[Class::WcHeap as usize].count, snap[Class::WcHeap as usize].min, snap[Class::WcHeap as usize].max), (0, usize::MAX, 0));
        assert_eq!((snap[Class::Streamed as usize].count, snap[Class::Streamed as usize].min, snap[Class::Streamed as usize].max), (2, 0x1000, 0x7000));
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_finals_per_class_vs_monolithic_span() {
        use std::time::Instant;

        let idx = FinalsIndex::new();
        let old: RwLock<BTreeMap<usize, Arc<Final>>> = RwLock::new(BTreeMap::new());
        for i in 0..128usize {
            let wc = make_final(Class::WcHeap, 0x2_0000_0000 + i * 0x20_0000, 0x2_0010_0000 + i * 0x20_0000, 0x2_0000_0000, i as u64 + 1);
            let st = make_final(Class::Streamed, 0x8_0000_0000 + i * 0x20_0000, 0x8_0010_0000 + i * 0x20_0000, 0x8_0000_0000, i as u64 + 200);
            idx.insert_replacing(wc.clone());
            idx.insert_replacing(st.clone());
            let mut g = old.write().unwrap();
            g.insert(wc.start, wc);
            g.insert(st.start, st);
        }
        let old_span = [0x2_0000_0000usize, 0x8_1000_0000usize];
        let probes = [
            (0x3_1000_0000usize, 0x3_1000_4000usize),
            (0x4_2000_0000usize, 0x4_2000_4000usize),
            (0x5_3000_0000usize, 0x5_3000_4000usize),
            (0x6_4000_0000usize, 0x6_4000_4000usize),
        ];
        let threads = 8usize;
        let iters = 1_000_000usize;

        let t0 = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let mut hits = 0usize;
                    for i in 0..iters {
                        let (from, to) = probes[i & 3];
                        let ok = from < to
                            && from < old_span[1]
                            && to > old_span[0]
                            && !overlapping(&old.read().unwrap(), from, to).is_empty();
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
                        let (from, to) = probes[i & 3];
                        let ok = idx.may_meet(from, to) && has_overlapping(&idx.read().map, from, to);
                        hits += usize::from(ok);
                    }
                    std::hint::black_box(hits);
                });
            }
        });
        let new_dt = t1.elapsed();

        eprintln!(
            "8T x {iters} inter-heap finals probes (WcHeap + Streamed active): old(monolithic SPAN + RwLock)={:.2} ms -> new(FinalsIndex per-class seqlock)={:.2} ms, speedup={:.2}x",
            old_dt.as_secs_f64() * 1e3,
            new_dt.as_secs_f64() * 1e3,
            old_dt.as_secs_f64() / new_dt.as_secs_f64(),
        );
    }

    static REFRESH_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn for_each_missing_matches_reference_across_layouts() {
        fn collect(parts: &[(usize, usize)], a: usize, b: usize) -> Vec<(usize, usize)> {
            let mut out = Vec::new();
            for_each_missing(parts, a, b, |x, y| out.push((x, y)));
            out
        }

        assert_eq!(collect(&[], 10, 10), vec![]);
        assert_eq!(collect(&[], 20, 10), vec![]);
        assert_eq!(collect(&[], 10, 50), vec![(10, 50)]);
        assert_eq!(collect(&[(10, 50)], 10, 50), vec![]);
        assert_eq!(collect(&[(0, 100)], 10, 50), vec![]);
        assert_eq!(collect(&[(0, 20)], 10, 50), vec![(20, 50)]);
        assert_eq!(collect(&[(30, 60)], 10, 50), vec![(10, 30)]);
        assert_eq!(collect(&[(20, 40)], 10, 50), vec![(10, 20), (40, 50)]);
        assert_eq!(
            collect(&[(0, 5), (15, 25), (35, 45), (60, 70)], 10, 50),
            vec![(10, 15), (25, 35), (45, 50)]
        );
        assert_eq!(collect(&[(10, 30), (30, 50)], 10, 50), vec![]);
    }

    #[test]
    fn refresh_scoped_eviction_and_batch_mark_preserve_outside_entries() {
        let _serial = REFRESH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = 0x5_0000_0000usize;
        end(base, base + 0x2_0000, Ended::Released);

        let g1 = make(Class::WcHeap, base + 0x1000, base + 0x3000, base, "t1");
        let _g2 = make(Class::WcHeap, base + 0x5000, base + 0x7000, base, "t2");
        let _g_out = make(Class::WcHeap, base + 0x1_0000, base + 0x1_2000, base + 0x1_0000, "out");

        let held = Held::default();
        let (plain_out, copied_out) =
            refresh(&held, base + 0x1_0000, base + 0x1_2000, Path::Refresh, |a, b| b - a).unwrap();
        assert!(plain_out.is_empty());
        assert_eq!(copied_out, 0x2000);

        let mut copied_ranges = Vec::new();
        let (plain, copied) = refresh(&held, base, base + 0x8000, Path::Refresh, |a, b| {
            copied_ranges.push((a, b));
            b - a
        })
        .unwrap();
        assert_eq!(
            plain,
            vec![(base, base + 0x1000), (base + 0x3000, base + 0x5000), (base + 0x7000, base + 0x8000)]
        );
        assert_eq!(copied_ranges, vec![(base + 0x1000, base + 0x3000), (base + 0x5000, base + 0x7000)]);
        assert_eq!(copied, 0x4000);

        let (plain2, copied2) = refresh(&held, base, base + 0x8000, Path::Refresh, |_, _| {
            panic!("already held ranges must not be re-copied")
        })
        .unwrap();
        assert_eq!(plain2, plain);
        assert_eq!(copied2, 0);

        end(base + 0x1000, base + 0x3000, Ended::Released);
        let g2_new = make(Class::WcHeap, base + 0x5000, base + 0x7000, base, "t2-new");
        assert_ne!(g1, g2_new);

        let mut copied3 = Vec::new();
        let (plain3, bytes3) = refresh(&held, base, base + 0x8000, Path::Refresh, |a, b| {
            copied3.push((a, b));
            b - a
        })
        .unwrap();
        assert_eq!(plain3, vec![(base, base + 0x5000), (base + 0x7000, base + 0x8000)]);
        assert_eq!(copied3, vec![(base + 0x5000, base + 0x7000)]);
        assert_eq!(bytes3, 0x2000);

        {
            let h = held.lock();
            assert!(!h.contains_key(&(base + 0x1000)), "ended entry inside [from, to) must be evicted");
            assert_eq!(h.get(&(base + 0x5000)).map(|e| e.0), Some(g2_new));
            assert!(h.contains_key(&(base + 0x1_0000)), "entry outside [from, to) must be preserved");
        }

        let (_, c_out2) = refresh(&held, base + 0x1_0000, base + 0x1_2000, Path::Refresh, |_, _| {
            panic!("outside entry should remain cached")
        })
        .unwrap();
        assert_eq!(c_out2, 0);

        end(base, base + 0x2_0000, Ended::Released);
    }

    #[test]
    fn overlapping_small_matches_overlapping() {
        let mut map = BTreeMap::new();
        for i in 0..4usize {
            let a = 0x1000 + i * 0x1000;
            map.insert(a, make_final(Class::WcHeap, a, a + 0x800, a, i as u64 + 1));
        }
        for &(from, to) in &[
            (0usize, 0x1000usize),
            (0x1100, 0x1800),
            (0x1100, 0x4900),
            (0x1800, 0x2000),
            (0x2000, 0x2100),
            (0x3800, 0x5000),
        ] {
            let key = |v: &[Arc<Final>]| v.iter().map(|f| (f.start, f.end, f.generation)).collect::<Vec<_>>();
            let small = overlapping_small(&map, from, to).map(|s| s.as_slice().to_vec()).unwrap_or_default();
            assert_eq!(key(&small), key(&overlapping(&map, from, to)), "{from:#x}..{to:#x}");
        }
    }
}
