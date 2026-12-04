use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Bound, RangeBounds};
use std::sync::{Condvar, Mutex, RwLock};

pub(crate) const PAGE: usize = 64 << 10;
const KERNEL_PAGE: usize = 4096;

const PARTS: usize = PAGE / KERNEL_PAGE;
const WHOLE: u16 = u16::MAX;

fn parts_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PAGE_PARTS").is_none_or(|v| v != "0"))
}

impl Journal {
    fn note(&mut self, page: usize, parts: u16, now: u64) -> u64 {
        let before = self.written.insert(page, now).unwrap_or(0);
        if self.sync_epochs {
            WRITTEN_EPOCHS.set(page, now);
        }
        if parts == WHOLE || !parts_on() {
            self.parts.remove(&page);
            return before;
        }
        let all = self.parts.entry(page).or_insert([before; PARTS]);
        for (k, at) in all.iter_mut().enumerate() {
            if parts >> k & 1 != 0 {
                *at = now;
            }
        }
        before
    }

    fn parts_since(&self, page: usize, taken: u64) -> u16 {
        match self.parts.get(&page) {
            Some(all) => all.iter().enumerate().filter(|(_, at)| **at > taken).fold(0, |m, (k, _)| m | 1 << k),
            None => WHOLE,
        }
    }
}

pub(crate) fn parts_written(pages: &[(usize, u64)]) -> Vec<u16> {
    if pages.is_empty() {
        return Vec::new();
    }
    let j = journal();
    pages.iter().map(|&(page, taken)| j.parts_since(page, taken)).collect()
}

pub(crate) fn part_runs(parts: u16) -> impl Iterator<Item = (usize, usize)> {
    let mut remaining = u32::from(parts);
    std::iter::from_fn(move || {
        if remaining == 0 {
            return None;
        }
        let first = remaining.trailing_zeros();
        let shifted = remaining >> first;
        let end = if shifted & 2 == 0 {
            remaining &= remaining - 1;
            first + 1
        } else {
            let end = first + shifted.trailing_ones();
            remaining &= u32::MAX << end;
            end
        };
        Some((first as usize, end as usize))
    })
}

static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_asking() -> u64 {
    ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

pub(crate) fn latest_asking() -> u64 {
    ASKED.load(std::sync::atomic::Ordering::Relaxed)
}

static OWNED: RwLock<Vec<(usize, usize)>> = RwLock::new(Vec::new());

fn owned_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_MEMORY_OWNED").is_none_or(|v| v != "0"))
}

pub(crate) fn own(start: usize, len: usize) -> bool {
    if !owned_on() || len == 0 || !start.is_multiple_of(PAGE) || !len.is_multiple_of(PAGE) {
        return false;
    }
    let mut owned = OWNED.write().unwrap_or_else(|e| e.into_inner());
    owned.push((start / PAGE, (start + len) / PAGE));
    true
}

pub(crate) fn disown(start: usize) {
    let mut owned = OWNED.write().unwrap_or_else(|e| e.into_inner());
    owned.retain(|r| r.0 != start / PAGE);
}

fn owned(first: usize, last: usize) -> bool {
    let owned = OWNED.read().unwrap_or_else(|e| e.into_inner());
    owned_in(&owned, first, last)
}

#[inline]
fn owned_in(owned: &[(usize, usize)], first: usize, last: usize) -> bool {
    owned.iter().any(|&(a, b)| a <= first && last <= b)
}

fn owned_snapshot() -> Vec<(usize, usize)> {
    OWNED.read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub(crate) fn owner_wrote(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let (first, last) = (at / PAGE, (at + len).div_ceil(PAGE));
    if !owned(first, last) {
        return wrote(at, len);
    }
    let mut j = journal_mut();
    let now = next_asking();
    if j.kept {
        j.ahead_asked = now;
    }
    for page in first..last {
        let (from, to) = (at.max(page * PAGE) - page * PAGE, (at + len).min((page + 1) * PAGE) - page * PAGE);
        let (a, b) = (from / KERNEL_PAGE, to.div_ceil(KERNEL_PAGE));
        let parts = if b - a >= PARTS { WHOLE } else { (((1u32 << (b - a)) - 1) << a) as u16 };
        j.note(page, parts, now);
    }
}

pub(crate) struct Tracked {
    start: usize,
    end: usize,
    seen: Mutex<BTreeMap<usize, u64>>,
}

pub(crate) fn track(start: usize, len: usize, views: bool) -> Option<Tracked> {
    let end = start.checked_add(len)?;
    if len == 0 || writes(start, end, views).is_none() {
        return None;
    }
    Some(Tracked {
        start,
        end,
        seen: Mutex::default(),
    })
}

struct Journal {
    written: BTreeMap<usize, u64>,
    parts: std::collections::HashMap<usize, [u64; PARTS], std::hash::BuildHasherDefault<PageHash>>,
    ahead: Vec<(usize, usize)>,
    ahead_asked: u64,
    kept: bool,
    sync_epochs: bool,
}

static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn is_kept() -> bool {
    KEPT.load(std::sync::atomic::Ordering::Acquire)
}

#[cfg(test)]
pub(crate) fn written_asking(page: usize) -> Option<u64> {
    journal().written.get(&page).copied()
}

static AHEAD_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[inline]
fn bump_ahead_gen() {
    AHEAD_GEN.fetch_add(1, std::sync::atomic::Ordering::Release);
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn ahead_snapshot_into(out: &mut Vec<(usize, usize)>) {
    out.clear();
    out.extend_from_slice(&journal().ahead);
}

static WRITING_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

const WRITE_LOG_CAP: usize = 256;

struct WriteLog {
    last_ep: u64,
    min_lost_ep: u64,
    entries: std::collections::VecDeque<(u64, usize, usize)>,
}

static WRITE_LOG: Mutex<WriteLog> = Mutex::new(WriteLog {
    last_ep: 1,
    min_lost_ep: 0,
    entries: std::collections::VecDeque::new(),
});

pub(crate) fn epochs_on() -> bool {
    crate::host::watch_pipe::on() || crate::askline::on()
}

#[inline]
pub(crate) fn begin_write_epoch() -> u64 {
    WRITING_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
}

pub(crate) fn record_write_epoch(at: usize, len: usize) -> u64 {
    let aliases = if len > 0 { elsewhere(at, len) } else { Vec::new() };
    let mut log = WRITE_LOG.lock().unwrap_or_else(|e| e.into_inner());
    let ep = begin_write_epoch();
    if ep != log.last_ep + 1 {
        log.min_lost_ep = log.min_lost_ep.max(ep - 1);
    }
    log.last_ep = ep;
    let push_entry = |log: &mut WriteLog, start: usize, end: usize| {
        if log.entries.len() >= WRITE_LOG_CAP
            && let Some((old_ep, _, _)) = log.entries.pop_front()
        {
            log.min_lost_ep = log.min_lost_ep.max(old_ep);
        }
        log.entries.push_back((ep, start, end));
    };
    push_entry(&mut log, at, at.saturating_add(len));
    for (_, others) in aliases {
        for other in others {
            push_entry(&mut log, other, other.saturating_add(BLOCK));
        }
    }
    ep
}

pub(crate) fn record_write_epoch_spans(spans: &[(usize, usize)]) -> u64 {
    if spans.is_empty() {
        return current_write_epoch();
    }
    let aliases = elsewhere_in(spans.iter().copied());
    let mut log = WRITE_LOG.lock().unwrap_or_else(|e| e.into_inner());
    let ep = begin_write_epoch();
    if ep != log.last_ep + 1 {
        log.min_lost_ep = log.min_lost_ep.max(ep - 1);
    }
    log.last_ep = ep;
    let push_entry = |log: &mut WriteLog, start: usize, end: usize| {
        if log.entries.len() >= WRITE_LOG_CAP
            && let Some((old_ep, _, _)) = log.entries.pop_front()
        {
            log.min_lost_ep = log.min_lost_ep.max(old_ep);
        }
        log.entries.push_back((ep, start, end));
    };
    for &(at, len) in spans {
        push_entry(&mut log, at, at.saturating_add(len));
    }
    for (_, others) in aliases {
        for other in others {
            push_entry(&mut log, other, other.saturating_add(BLOCK));
        }
    }
    ep
}

pub(crate) fn writes_since_epoch(since_ep: u64) -> Option<Vec<(usize, usize)>> {
    if current_write_epoch() == since_ep {
        return Some(Vec::new());
    }
    let log = WRITE_LOG.lock().unwrap_or_else(|e| e.into_inner());
    let cur = current_write_epoch();
    if cur == since_ep {
        return Some(Vec::new());
    }
    if log.last_ep != cur
        || since_ep < log.min_lost_ep
        || log.entries.front().is_none_or(|e| e.0 > since_ep + 1)
    {
        return None;
    }
    let out: Vec<(usize, usize)> = log
        .entries
        .iter()
        .filter_map(|&(ep, s, e)| (ep > since_ep && s < e).then_some((s, e)))
        .collect();
    Some(out)
}

#[inline]
pub(crate) fn current_write_epoch() -> u64 {
    WRITING_EPOCH.load(std::sync::atomic::Ordering::SeqCst)
}

pub(crate) fn ahead_snapshot_cached(out: &mut Vec<(usize, usize)>, cached_gen: &mut u64) {
    let current = AHEAD_GEN.load(std::sync::atomic::Ordering::Acquire);
    if *cached_gen == current && current != 0 {
        return;
    }
    let j = journal();
    let after = AHEAD_GEN.load(std::sync::atomic::Ordering::Acquire);
    out.clear();
    out.extend_from_slice(&j.ahead);
    *cached_gen = after;
}

struct PageEpochs([std::sync::atomic::AtomicPtr<EpochMid>; PageEpochs::L0_LEN]);

type EpochLeaf = [std::sync::atomic::AtomicU64; PageEpochs::L2_LEN];
type EpochMid = [std::sync::atomic::AtomicPtr<EpochLeaf>; PageEpochs::L1_LEN];

impl PageEpochs {
    const L0_LEN: usize = 1 << 15;
    const L1_LEN: usize = 1 << 6;
    const L2_LEN: usize = 1 << 10;
    const L1_SHIFT: usize = 10;
    const L0_SHIFT: usize = 16;
    const MAX_PAGES: usize = Self::L0_LEN * Self::L1_LEN * Self::L2_LEN;

    const fn new() -> Self {
        Self([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Self::L0_LEN])
    }

    fn set(&self, page: usize, now: u64) {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Release};
        let l0 = page >> Self::L0_SHIFT;
        let Some(slot0) = self.0.get(l0) else {
            return;
        };
        let mut mid_ptr = slot0.load(Acquire);
        if mid_ptr.is_null() {
            let fresh = Box::into_raw(Box::new([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Self::L1_LEN]));
            match slot0.compare_exchange(std::ptr::null_mut(), fresh, AcqRel, Acquire) {
                Ok(_) => mid_ptr = fresh,
                Err(existing) => {
                    drop(unsafe { Box::from_raw(fresh) });
                    mid_ptr = existing;
                }
            }
        }
        let mid = unsafe { &*mid_ptr };
        let l1 = (page >> Self::L1_SHIFT) & (Self::L1_LEN - 1);
        let slot1 = &mid[l1];
        let mut leaf_ptr = slot1.load(Acquire);
        if leaf_ptr.is_null() {
            let fresh = Box::into_raw(Box::new([const { std::sync::atomic::AtomicU64::new(0) }; Self::L2_LEN]));
            match slot1.compare_exchange(std::ptr::null_mut(), fresh, AcqRel, Acquire) {
                Ok(_) => leaf_ptr = fresh,
                Err(existing) => {
                    drop(unsafe { Box::from_raw(fresh) });
                    leaf_ptr = existing;
                }
            }
        }
        let leaf = unsafe { &*leaf_ptr };
        leaf[page & (Self::L2_LEN - 1)].store(now, Release);
    }

    fn all_within(&self, first: usize, last: usize, taken: &[std::sync::atomic::AtomicU64], ranged: u64) -> bool {
        use std::sync::atomic::Ordering::Acquire;
        if last > Self::MAX_PAGES {
            return false;
        }
        if last == first + 1 {
            let t = taken[0].load(Acquire).max(ranged);
            if t == 0 {
                return false;
            }
            let l0 = first >> Self::L0_SHIFT;
            let mid_ptr = self.0[l0].load(Acquire);
            if mid_ptr.is_null() {
                return true;
            }
            let mid = unsafe { &*mid_ptr };
            let leaf_ptr = mid[(first >> Self::L1_SHIFT) & (Self::L1_LEN - 1)].load(Acquire);
            if leaf_ptr.is_null() {
                return true;
            }
            let leaf = unsafe { &*leaf_ptr };
            let w = leaf[first & (Self::L2_LEN - 1)].load(Acquire);
            return w <= t;
        }
        if ranged == 0 && taken.iter().any(|at| at.load(Acquire) == 0) {
            return false;
        }
        let mut page = first;
        while page < last {
            let l0 = page >> Self::L0_SHIFT;
            let mid_ptr = self.0[l0].load(Acquire);
            if mid_ptr.is_null() {
                page = ((l0 + 1) << Self::L0_SHIFT).min(last);
                continue;
            }
            let mid = unsafe { &*mid_ptr };
            let l0_end = ((l0 + 1) << Self::L0_SHIFT).min(last);
            while page < l0_end {
                let l1 = (page >> Self::L1_SHIFT) & (Self::L1_LEN - 1);
                let l1_end = (((page >> Self::L1_SHIFT) + 1) << Self::L1_SHIFT).min(l0_end);
                let leaf_ptr = mid[l1].load(Acquire);
                if leaf_ptr.is_null() {
                    page = l1_end;
                    continue;
                }
                let leaf = unsafe { &*leaf_ptr };
                while page < l1_end {
                    let w = leaf[page & (Self::L2_LEN - 1)].load(Acquire);
                    if w != 0 {
                        let t = taken[page - first].load(Acquire).max(ranged);
                        if w > t {
                            return false;
                        }
                    }
                    page += 1;
                }
            }
        }
        true
    }

    fn collect_range(&self, first: usize, last: usize) -> Vec<(usize, u64)> {
        self.collect_after(first, last, 0)
    }

    fn collect_after(&self, first: usize, last: usize, since: u64) -> Vec<(usize, u64)> {
        use std::sync::atomic::Ordering::Acquire;
        if first >= last || last > Self::MAX_PAGES {
            return Vec::new();
        }
        if last == first + 1 {
            let l0 = first >> Self::L0_SHIFT;
            let mid_ptr = self.0[l0].load(Acquire);
            if mid_ptr.is_null() {
                return Vec::new();
            }
            let mid = unsafe { &*mid_ptr };
            let leaf_ptr = mid[(first >> Self::L1_SHIFT) & (Self::L1_LEN - 1)].load(Acquire);
            if leaf_ptr.is_null() {
                return Vec::new();
            }
            let leaf = unsafe { &*leaf_ptr };
            let w = leaf[first & (Self::L2_LEN - 1)].load(Acquire);
            return if w > since { vec![(first, w)] } else { Vec::new() };
        }
        let mut out = Vec::new();
        let mut page = first;
        while page < last {
            let l0 = page >> Self::L0_SHIFT;
            let mid_ptr = self.0[l0].load(Acquire);
            if mid_ptr.is_null() {
                page = ((l0 + 1) << Self::L0_SHIFT).min(last);
                continue;
            }
            let mid = unsafe { &*mid_ptr };
            let l0_end = ((l0 + 1) << Self::L0_SHIFT).min(last);
            while page < l0_end {
                let l1 = (page >> Self::L1_SHIFT) & (Self::L1_LEN - 1);
                let l1_end = (((page >> Self::L1_SHIFT) + 1) << Self::L1_SHIFT).min(l0_end);
                let leaf_ptr = mid[l1].load(Acquire);
                if leaf_ptr.is_null() {
                    page = l1_end;
                    continue;
                }
                let leaf = unsafe { &*leaf_ptr };
                while page < l1_end {
                    let w = leaf[page & (Self::L2_LEN - 1)].load(Acquire);
                    if w > since {
                        out.push((page, w));
                    }
                    page += 1;
                }
            }
        }
        out
    }

    fn any_after(&self, first: usize, last: usize, since: u64) -> bool {
        use std::sync::atomic::Ordering::Acquire;
        if first >= last || last > Self::MAX_PAGES {
            return false;
        }
        if last == first + 1 {
            let l0 = first >> Self::L0_SHIFT;
            let mid_ptr = self.0[l0].load(Acquire);
            if mid_ptr.is_null() {
                return false;
            }
            let mid = unsafe { &*mid_ptr };
            let leaf_ptr = mid[(first >> Self::L1_SHIFT) & (Self::L1_LEN - 1)].load(Acquire);
            if leaf_ptr.is_null() {
                return false;
            }
            let leaf = unsafe { &*leaf_ptr };
            return leaf[first & (Self::L2_LEN - 1)].load(Acquire) > since;
        }
        let mut page = first;
        while page < last {
            let l0 = page >> Self::L0_SHIFT;
            let mid_ptr = self.0[l0].load(Acquire);
            if mid_ptr.is_null() {
                page = ((l0 + 1) << Self::L0_SHIFT).min(last);
                continue;
            }
            let mid = unsafe { &*mid_ptr };
            let l0_end = ((l0 + 1) << Self::L0_SHIFT).min(last);
            while page < l0_end {
                let l1 = (page >> Self::L1_SHIFT) & (Self::L1_LEN - 1);
                let l1_end = (((page >> Self::L1_SHIFT) + 1) << Self::L1_SHIFT).min(l0_end);
                let leaf_ptr = mid[l1].load(Acquire);
                if leaf_ptr.is_null() {
                    page = l1_end;
                    continue;
                }
                let leaf = unsafe { &*leaf_ptr };
                while page < l1_end {
                    if leaf[page & (Self::L2_LEN - 1)].load(Acquire) > since {
                        return true;
                    }
                    page += 1;
                }
            }
        }
        false
    }
}

static WRITTEN_EPOCHS: PageEpochs = PageEpochs::new();

static JOURNAL: RwLock<Journal> = RwLock::new(Journal {
    written: BTreeMap::new(),
    parts: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
    ahead: Vec::new(),
    ahead_asked: 0,
    kept: false,
    sync_epochs: true,
});

fn journal() -> std::sync::RwLockReadGuard<'static, Journal> {
    if let Ok(j) = JOURNAL.try_read() {
        return j;
    }
    waited(1, || JOURNAL.read().unwrap_or_else(|e| e.into_inner()))
}

fn journal_mut() -> std::sync::RwLockWriteGuard<'static, Journal> {
    if let Ok(j) = JOURNAL.try_write() {
        return j;
    }
    waited(2, || JOURNAL.write().unwrap_or_else(|e| e.into_inner()))
}

#[cfg(feature = "diagnostics")]
static WAITS: [[std::sync::atomic::AtomicU64; 2]; 4] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 4];

#[cfg(feature = "diagnostics")]
fn waited<T>(what: usize, f: impl FnOnce() -> T) -> T {
    use std::sync::atomic::Ordering::Relaxed;
    let began = std::time::Instant::now();
    let got = f();
    WAITS[what][0].fetch_add(1, Relaxed);
    WAITS[what][1].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    got
}

#[cfg(not(feature = "diagnostics"))]
fn waited<T>(_: usize, f: impl FnOnce() -> T) -> T {
    f()
}

#[cfg(feature = "diagnostics")]
pub(crate) fn lock_waits(frames: f64) -> String {
    let of = |what: usize| {
        let [n, ns] = [0, 1].map(|i| WAITS[what][i].swap(0, std::sync::atomic::Ordering::Relaxed));
        format!("{:.0} {:.2} ms", n as f64 / frames, ns as f64 / 1e6 / frames)
    };
    let [locked, waiting, holding, unlocked, opening, fell] =
        std::array::from_fn(|i| FAULTS[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    format!(
        "ranges held {}, journal read {}, journal noted in {}, guards {}; write faults opened under the guards' lock {locked:.0} \
         ({:.2} ms waiting for it, {:.2} ms holding it), without it {unlocked:.0} ({:.2} ms), going the locked way after all \
         {fell:.0} (LEILA_FAULT_UNLOCKED)",
        of(0),
        of(1),
        of(2),
        of(3),
        waiting / 1e6,
        holding / 1e6,
        opening / 1e6
    )
}

static ASKING: (Mutex<Vec<(usize, usize)>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

struct Asking(usize, usize);

impl Asking {
    fn hold(first: usize, last: usize) -> Asking {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if held.iter().any(|&(a, b)| a < last && first < b) {
            held = waited(0, || {
                let mut held = held;
                while held.iter().any(|&(a, b)| a < last && first < b) {
                    held = ASKING.1.wait(held).unwrap_or_else(|e| e.into_inner());
                }
                held
            });
        }
        held.push((first, last));
        Asking(first, last)
    }

    fn hold_all() -> Asking {
        Asking::hold(0, usize::MAX)
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = held.iter().position(|&r| r == (self.0, self.1)) {
            held.swap_remove(i);
        }
        drop(held);
        ASKING.1.notify_all();
    }
}

fn hold_pages() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_ASK_HOLD_ALL").is_none_or(|v| v != "1"))
}

struct Askings(Vec<(usize, usize)>);

impl Askings {
    fn hold(ranges: Vec<(usize, usize)>) -> Askings {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if held.iter().any(|&(a, b)| overlaps(&ranges, a, b)) {
            held = waited(0, || {
                let mut held = held;
                while held.iter().any(|&(a, b)| overlaps(&ranges, a, b)) {
                    held = ASKING.1.wait(held).unwrap_or_else(|e| e.into_inner());
                }
                held
            });
        }
        held.extend_from_slice(&ranges);
        Askings(ranges)
    }

    fn hold_or_all(ranges: Vec<(usize, usize)>) -> Result<Askings, Asking> {
        if hold_pages() { Ok(Askings::hold(ranges)) } else { Err(Asking::hold_all()) }
    }
}

impl Drop for Askings {
    fn drop(&mut self) {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        for range in &self.0 {
            if let Some(i) = held.iter().position(|r| r == range) {
                held.swap_remove(i);
            }
        }
        drop(held);
        ASKING.1.notify_all();
    }
}

fn overlaps(ranges: &[(usize, usize)], a: usize, b: usize) -> bool {
    let i = ranges.partition_point(|&(_, end)| end <= a);
    ranges.get(i).is_some_and(|&(start, _)| start < b)
}

fn merged(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.retain(|r| r.0 < r.1);
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

thread_local! {
    static FOUND: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

thread_local! {
    static REFUSED: std::cell::RefCell<(u64, u64, std::collections::HashSet<(usize, usize)>)> =
        std::cell::RefCell::new((u64::MAX, 0, Default::default()));
}

static GIVEN: Mutex<(u64, std::collections::VecDeque<(usize, usize)>)> = Mutex::new((0, std::collections::VecDeque::new()));
static GIVEN_TOLD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const GIVEN_KEPT: usize = 256;

static NEAR: [std::sync::atomic::AtomicU64; 128] = [const { std::sync::atomic::AtomicU64::new(0) }; 128];

fn near_bits(at: usize, end: usize, mut f: impl FnMut(usize, u64) -> bool) {
    let (from, to) = (at >> 20, end.saturating_sub(1).max(at) >> 20);
    if to - from >= 8192 {
        for word in 0..NEAR.len() {
            if !f(word, u64::MAX) {
                return;
            }
        }
        return;
    }
    for mib in from..=to {
        let hash = (mib as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 51;
        if !f(hash as usize / 64, 1 << (hash % 64)) {
            return;
        }
    }
}

fn keep_refusals() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_REFUSED_KEEP").is_none_or(|v| v != "0"))
}

fn refusals_stand() -> u64 {
    crate::frame::current() / 64
}

fn refusals_given(at: usize, len: usize) {
    use std::sync::atomic::Ordering::{Relaxed, Release};
    if len == 0 || !keep_refusals() {
        return;
    }
    let mut near = false;
    near_bits(at, at.saturating_add(len), |word, bit| {
        near = NEAR[word].load(Relaxed) & bit != 0;
        !near
    });
    if !near {
        return;
    }
    let mut g = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
    g.1.push_back((at / PAGE, at.saturating_add(len).div_ceil(PAGE)));
    if g.1.len() > GIVEN_KEPT {
        g.1.pop_front();
    }
    g.0 += 1;
    GIVEN_TOLD.store(g.0, Release);
}

fn refusals<T>(f: impl FnOnce(&mut std::collections::HashSet<(usize, usize)>) -> T) -> T {
    use std::sync::atomic::Ordering::Acquire;
    let stand = refusals_stand();
    REFUSED.with(|r| {
        let mut r = r.borrow_mut();
        let (at, seen, ranges) = &mut *r;
        if *at != stand {
            *at = stand;
            *seen = GIVEN_TOLD.load(Acquire);
            ranges.clear();
        } else if GIVEN_TOLD.load(Acquire) != *seen {
            let g = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
            let new = (g.0 - *seen) as usize;
            if new > g.1.len() {
                ranges.clear();
            } else {
                for &(a, b) in g.1.iter().skip(g.1.len() - new) {
                    ranges.retain(|&(first, last)| b <= first || last <= a);
                }
            }
            *seen = g.0;
        }
        f(ranges)
    })
}

static KERNEL_WATCH_LOCK: Mutex<()> = Mutex::new(());

fn kernel_written(first: usize, last: usize) -> Option<Vec<(usize, u16)>> {
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    if keep_refusals() && refusals(|r| r.contains(&(first, last))) {
        crate::askline::kernel((last - first) as u64, None, 0);
        return None;
    }
    let metering = std::time::Instant::now();
    let how = crate::askfast::how();
    let whose = crate::askline::metered();
    let cycles = crate::askfast::cycles();
    FOUND.with(|found| {
        let mut found = found.borrow_mut();
        let room = (last - first) * PAGE / KERNEL_PAGE;
        if found.len() < room {
            found.resize(room, 0);
        }
        let mut count = room;
        let ask = |flags: u32, found: &mut Vec<usize>, count: &mut usize| -> bool {
            use crate::memcalls::sys::GetWriteWatch;
            let mut granularity = 0;
            let mut call = |found: &mut Vec<usize>, count: &mut usize| {
                unsafe {
                    GetWriteWatch(
                        flags,
                        (first * PAGE) as *const _,
                        (last - first) * PAGE,
                        found.as_mut_ptr().cast(),
                        count,
                        &mut granularity,
                    )
                }
            };
            let rc = if crate::host::watch_pipe::on() {
                let _kernel_guard = KERNEL_WATCH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                call(found, count)
            } else {
                call(found, count)
            };
            rc != 0
        };
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let failed = match how {
            crate::askfast::How::Reset => ask(WRITE_WATCH_FLAG_RESET, &mut found, &mut count),
            crate::askfast::How::FindOnly => ask(0, &mut found, &mut count),
            crate::askfast::How::Both => {
                let failed = ask(0, &mut found, &mut count);
                let find_ns = metering.elapsed().as_nanos() as u64;
                if failed {
                    true
                } else {
                    let named: Vec<usize> = found[..count].to_vec();
                    count = room;
                    let resetting = std::time::Instant::now();
                    let failed = ask(WRITE_WATCH_FLAG_RESET, &mut found, &mut count);
                    if !failed {
                        crate::askfast::checked(find_ns, resetting.elapsed().as_nanos() as u64, &named, &found[..count]);
                    }
                    failed
                }
            }
        };
        let ns = metering.elapsed().as_nanos() as u64;
        crate::askfast::call(
            whose,
            how != crate::askfast::How::FindOnly,
            (!failed).then_some(count as u64),
            ns,
            if cycles > 0 { crate::askfast::cycles().saturating_sub(cycles) } else { 0 },
        );
        if !failed && count > 0 && how == crate::askfast::How::FindOnly {
            crate::askfast::found_at(found[0] / PAGE, found[count - 1] / PAGE + 1);
        }
        #[cfg(feature = "diagnostics")]
        {
            tally(10, u64::from(failed));
            tally(11, started.elapsed().as_nanos() as u64);
        }
        crate::askline::kernel((last - first) as u64, (!failed).then_some(count as u64), ns);
        if failed {
            if keep_refusals() {
                near_bits(first * PAGE, last * PAGE, |word, bit| {
                    NEAR[word].fetch_or(bit, std::sync::atomic::Ordering::Relaxed);
                    true
                });
                refusals(|r| r.insert((first, last)));
            }
            return None;
        }
        #[cfg(feature = "diagnostics")]
        {
            tally(12, count as u64);
            use crate::copystat::{C, add};
            add(C::Watches, 1);
            add(C::WatchUs, started.elapsed().as_micros() as u64);
            slow(started.elapsed().as_micros() as u64);
            tally(0, 1);
            tally(1, ((last - first) * (PAGE >> 10)) as u64);
        }
        let mut pages: Vec<(usize, u16)> = Vec::new();
        for &at in &found[..count] {
            let (page, part) = (at / PAGE, 1u16 << (at % PAGE / KERNEL_PAGE));
            match pages.last_mut() {
                Some((last, parts)) if *last == page => *parts |= part,
                _ => pages.push((page, part)),
            }
        }
        Some(pages)
    })
}

const AHEAD_GAP: usize = (8 << 20) / PAGE;

const AHEAD_MAX: usize = (1 << 30) / PAGE;

fn ahead_gap() -> usize {
    static GAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *GAP.get_or_init(|| {
        let asked = std::env::var("LEILA_AHEAD_GAP_KB").ok().and_then(|v| v.trim().parse::<usize>().ok());
        let gap = asked.map_or(AHEAD_GAP, gap_pages);
        if asked.is_some() {
            tracing::info!(kb = gap * (PAGE >> 10), "ranges asked ahead are joined over this gap (LEILA_AHEAD_GAP_KB)");
        }
        gap
    })
}

fn gap_pages(kb: usize) -> usize {
    kb.saturating_mul(1 << 10) / PAGE
}

fn once_gap() -> usize {
    static GAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *GAP.get_or_init(|| {
        let asked = std::env::var("LEILA_ASK_ONCE_GAP_KB").ok().and_then(|v| v.trim().parse::<usize>().ok());
        let gap = asked.map_or(gap_pages(512), gap_pages);
        if asked.is_some() {
            tracing::info!(kb = gap * (PAGE >> 10), "gaps joined by a kept write-watch asking (LEILA_ASK_ONCE_GAP_KB)");
        }
        gap
    })
}

fn ahead_runs(pieces: &[(usize, usize)], gap: usize) -> Vec<(usize, usize, usize, usize)> {
    let mut runs = Vec::new();
    let mut i = 0;
    while i < pieces.len() {
        let first = pieces[i].0;
        let mut last = pieces[i].1;
        let mut k = i + 1;
        while k < pieces.len() && pieces[k].0 <= last + gap && last.max(pieces[k].1) - first <= AHEAD_MAX {
            last = last.max(pieces[k].1);
            k += 1;
        }
        runs.push((i, k, first, last));
        i = k;
    }
    runs
}

fn ask_by_res() -> bool {
    crate::toggled!("LEILA_ASK_BY_RES")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResSpan {
    end: usize,
    watchable: bool,
    res_id: usize,
}

static RES_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static RES_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static RES_CACHE: Mutex<BTreeMap<usize, ResSpan>> = Mutex::new(BTreeMap::new());

fn res_invalidate(at: usize, len: usize) {
    RES_GEN.fetch_add(1, std::sync::atomic::Ordering::Release);
    if RES_COUNT.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return;
    }
    let first = at / PAGE;
    let mut cache = RES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if len == 0 {
        let covering = cache.range(..=first).next_back().map(|(&k, &s)| (k, s)).filter(|&(_, s)| s.end > first);
        if let Some((key, span)) = covering {
            cache.remove(&key);
            if span.res_id != 0 {
                cache.retain(|_, s| s.res_id != span.res_id);
            }
        }
    } else {
        let last = at.saturating_add(len).div_ceil(PAGE);
        let covering = cache.range(..=first).next_back().map(|(&k, &s)| (k, s)).filter(|&(_, s)| s.end > first);
        if let Some((key, _)) = covering {
            cache.remove(&key);
        }
        let keys: Vec<usize> = cache.range(first..last).map(|(&k, _)| k).collect();
        for key in keys {
            cache.remove(&key);
        }
    }
    RES_COUNT.store(cache.len(), std::sync::atomic::Ordering::Release);
}

fn res_probe_page(page: usize, want: usize) -> (usize, ResSpan, bool) {
    use crate::memcalls::sys::{
        GetWriteWatch, MEMORY_BASIC_INFORMATION, MEM_FREE, MEM_PRIVATE, VirtualQuery,
    };
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let n = unsafe { VirtualQuery((page * PAGE) as *const _, &mut info, size_of_val(&info)) };
    if n == 0 || info.State == MEM_FREE || info.RegionSize == 0 {
        return (page, ResSpan { end: page + 1, watchable: false, res_id: 0 }, false);
    }
    let reg_base = info.BaseAddress as usize;
    let reg_end = reg_base.saturating_add(info.RegionSize);
    let fallback = (page, ResSpan { end: page + 1, watchable: false, res_id: 0 }, false);
    if info.Type != MEM_PRIVATE {
        if reg_base.is_multiple_of(PAGE) && reg_end.is_multiple_of(PAGE) && reg_end > reg_base {
            return (
                reg_base / PAGE,
                ResSpan { end: reg_end / PAGE, watchable: false, res_id: reg_base / PAGE },
                true,
            );
        }
        return fallback;
    }
    let mut one = 0usize;
    let mut count = 1usize;
    let mut granularity = 0u32;
    let watchable = unsafe {
        GetWriteWatch(
            0,
            (page * PAGE) as *const _,
            PAGE,
            (&raw mut one).cast::<*mut std::ffi::c_void>(),
            &mut count,
            &mut granularity,
        ) == 0
    };
    let alloc_base = info.AllocationBase as usize;
    if watchable {
        if res_bounded() {
            let end = allocation_end_upto(alloc_base, page * PAGE, want.saturating_mul(PAGE)) / PAGE;
            if alloc_base.is_multiple_of(PAGE) && page < end {
                return (page, ResSpan { end, watchable: true, res_id: alloc_base / PAGE }, true);
            }
            return (
                reg_base / PAGE,
                ResSpan { end: (reg_end / PAGE).max(page + 1), watchable: true, res_id: alloc_base / PAGE },
                false,
            );
        }
        let alloc_end = allocation_end(alloc_base, page * PAGE);
        if alloc_base.is_multiple_of(PAGE) && alloc_end > alloc_base {
            let start = alloc_base / PAGE;
            let end = alloc_end / PAGE;
            if start <= page && page < end {
                return (start, ResSpan { end, watchable: true, res_id: start }, true);
            }
        }
        return (
            reg_base / PAGE,
            ResSpan { end: (reg_end / PAGE).max(page + 1), watchable: true, res_id: alloc_base / PAGE },
            false,
        );
    }
    if reg_base.is_multiple_of(PAGE) && reg_end.is_multiple_of(PAGE) && reg_end > reg_base {
        return (
            reg_base / PAGE,
            ResSpan { end: reg_end / PAGE, watchable: false, res_id: reg_base / PAGE },
            true,
        );
    }
    fallback
}

fn res_clip_pieces(pieces: &[(usize, usize)]) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    for &(first, last) in pieces {
        let mut cur = first;
        while cur < last {
            let cached = {
                let cache = RES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                cache.range(..=cur).next_back().map(|(&k, &s)| (k, s)).filter(|&(_, s)| s.end > cur)
            };
            let span = match cached {
                Some((_, span)) => span,
                None => {
                    let res_gen = RES_GEN.load(std::sync::atomic::Ordering::Acquire);
                    let probing = std::time::Instant::now();
                    PROBE_QUERIES.with(|q| q.set(0));
                    let probed = res_probe_page(cur, last);
                    crate::askline::probe(
                        2 + PROBE_QUERIES.with(std::cell::Cell::get),
                        probing.elapsed().as_nanos() as u64,
                    );
                    if probed.2 {
                        let mut cache = RES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                        if RES_GEN.load(std::sync::atomic::Ordering::Acquire) == res_gen {
                            let (start, span) = (probed.0, probed.1);
                            let covering = cache
                                .range(..=start)
                                .next_back()
                                .map(|(&k, &s)| (k, s))
                                .filter(|&(_, s)| s.end > start);
                            if let Some((key, _)) = covering {
                                cache.remove(&key);
                            }
                            let keys: Vec<usize> = cache.range(start..span.end).map(|(&k, _)| k).collect();
                            for key in keys {
                                cache.remove(&key);
                            }
                            cache.insert(start, span);
                            RES_COUNT.store(cache.len(), std::sync::atomic::Ordering::Release);
                        }
                    }
                    probed.1
                }
            };
            let seg_end = span.end.min(last);
            if seg_end <= cur {
                break;
            }
            if span.watchable {
                out.push((cur, seg_end, span.res_id));
            }
            cur = seg_end;
        }
    }
    out
}

fn res_runs(pieces: &[(usize, usize, usize)], gap: usize) -> Vec<(usize, usize, usize, usize)> {
    let mut runs = Vec::new();
    let mut i = 0;
    while i < pieces.len() {
        let first = pieces[i].0;
        let res_id = pieces[i].2;
        let mut last = pieces[i].1;
        let mut k = i + 1;
        while k < pieces.len()
            && pieces[k].2 == res_id
            && pieces[k].0 <= last.saturating_add(gap)
            && last.max(pieces[k].1) - first <= AHEAD_MAX
        {
            last = last.max(pieces[k].1);
            k += 1;
        }
        runs.push((i, k, first, last));
        i = k;
    }
    runs
}

type AskRuns = fn(&[(usize, usize)], &mut Vec<(usize, usize)>, &mut Vec<(usize, u16)>);

fn ask_by_res_runs(
    tagged: &[(usize, usize, usize)],
    runs: &[(usize, usize, usize, usize)],
    fallback: AskRuns,
) -> (Vec<(usize, usize)>, Vec<(usize, u16)>) {
    let one = |&(i, k, first, last): &(usize, usize, usize, usize), asked: &mut Vec<(usize, usize)>, written: &mut Vec<(usize, u16)>| {
        match kernel_written(first, last) {
            Some(pages) => {
                written.extend(pages);
                asked.push((first, last));
            }
            None => {
                res_invalidate(first * PAGE, (last - first) * PAGE);
                let pieces: Vec<(usize, usize)> = tagged[i..k].iter().map(|&(first, last, _)| (first, last)).collect();
                fallback(&pieces, asked, written);
            }
        }
    };
    if ask_wide() && runs.len() >= ASK_WIDE_MIN {
        return wide_runs(runs.len(), &|n, asked, written| one(&runs[n], asked, written));
    }
    let (mut asked, mut written) = (Vec::new(), Vec::new());
    for run in runs {
        one(run, &mut asked, &mut written);
    }
    (asked, written)
}

const ASK_WIDE_MIN: usize = 4;

fn ask_wide() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_ASK_WIDE").is_some_and(|v| v == "1"))
}

type Found = (Vec<(usize, usize)>, Vec<(usize, u16)>);

fn wide_runs(
    len: usize,
    each: &(dyn Fn(usize, &mut Vec<(usize, usize)>, &mut Vec<(usize, u16)>) + Sync),
) -> Found {
    let out: Vec<std::sync::Mutex<Found>> = (0..len).map(|_| std::sync::Mutex::new((Vec::new(), Vec::new()))).collect();
    crate::shadow::wide_each_scoped(len, 1, &|from, to| {
        for n in from..to {
            let mut slot = out[n].lock().unwrap_or_else(|e| e.into_inner());
            let (asked, written) = &mut *slot;
            each(n, asked, written);
        }
    });
    let (mut asked, mut written) = (Vec::new(), Vec::new());
    for slot in out {
        let (a, w) = slot.into_inner().unwrap_or_else(|e| e.into_inner());
        asked.extend(a);
        written.extend(w);
    }
    (asked, written)
}

pub(crate) fn ask_ahead(ranges: &[(usize, usize)]) {
    if is_kept() {
        return;
    }
    crate::heap_hooks::tell_watch();
    let owned_ranges = owned_snapshot();
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|r| r.0 < r.1 && !published_after_tell(r.0, r.1))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .filter(|&(first, last)| !owned_in(&owned_ranges, first, last) && !not_write_watched(first, last))
        .collect();
    if pieces.len() < 2 {
        return;
    }
    pieces.sort_unstable();
    if journal().kept {
        return;
    }
    let held;
    let (asked, written) = if ask_by_res() {
        let mut tagged = res_clip_pieces(&pieces);
        if tagged.len() < 2 {
            return;
        }
        tagged.sort_unstable();
        tagged.dedup();
        let runs: Vec<(usize, usize, usize, usize)> =
            res_runs(&tagged, ahead_gap()).into_iter().filter(|&(i, k, ..)| k - i >= 2).collect();
        if runs.is_empty() {
            return;
        }
        held = Askings::hold_or_all(merged(runs.iter().map(|&(.., first, last)| (first, last)).collect()));
        ask_by_res_runs(&tagged, &runs, ask_run)
    } else {
        let runs = ahead_runs(&pieces, ahead_gap());
        held = Askings::hold_or_all(merged(runs.iter().map(|&(.., first, last)| (first, last)).collect()));
        if ask_wide() && runs.len() >= ASK_WIDE_MIN {
            wide_runs(runs.len(), &|n, asked, written| {
                let (i, k, ..) = runs[n];
                ask_run(&pieces[i..k], asked, written);
            })
        } else {
            let (mut asked, mut written) = (Vec::new(), Vec::new());
            for &(i, k, ..) in &runs {
                ask_run(&pieces[i..k], &mut asked, &mut written);
            }
            (asked, written)
        }
    };
    note_hot(&written);
    map_title_writes(&written);
    let mut j = journal_mut();
    j.ahead_asked = next_asking();
    j.ahead = merged(asked);
    bump_ahead_gen();
    let now = j.ahead_asked;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
    drop(held);
}

#[cfg(feature = "diagnostics")]
static SLOW: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
fn slow(us: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if us >= 1000 {
        SLOW[0].fetch_add(1, Relaxed);
        SLOW[1].fetch_add(us, Relaxed);
    }
    SLOW[2].fetch_max(us, Relaxed);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn slow_asks() -> [u64; 3] {
    [0, 1, 2].map(|i| SLOW[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

fn early() -> Option<std::time::Duration> {
    static EVERY: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| {
        let ms = match std::env::var("LEILA_ASK_EARLY") {
            Ok(v) => v.trim().parse::<f64>().unwrap_or(2.0),
            Err(_) => 0.0,
        };
        std::time::Duration::try_from_secs_f64(ms / 1000.0).ok().filter(|d| !d.is_zero())
    })
}

static HOT: Mutex<BTreeMap<usize, u32>> = Mutex::new(BTreeMap::new());
const EARLY_MOST: usize = 24;
const EARLY_PIECE: usize = (2 << 20) / PAGE;
static HOT_MOVED: Condvar = Condvar::new();

static EARLY: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(feature = "diagnostics")]
pub(crate) fn early_asks() -> [u64; 2] {
    [0, 1].map(|i| EARLY[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

fn note_hot(written: &[(usize, u16)]) {
    let Some(every) = early() else {
        return;
    };
    let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
    for (page, _) in written {
        let n = hot.entry(page / EARLY_PIECE).or_default();
        *n = (*n + 1).min(1 << 10);
    }
    HOT_MOVED.notify_one();
    drop(hot);
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("leila-ask-early".into()).spawn(move || ask_early(every));
    });
}

fn map_title_writes(written: &[(usize, u16)]) {
    if !crate::pagemap::on() {
        return;
    }
    let frame = crate::frame::current();
    for &(page, _) in written {
        crate::pagemap::cpu_wrote((page * PAGE) as u64, PAGE as u64, frame);
    }
}

fn ask_early(every: std::time::Duration) {
    use std::sync::atomic::Ordering::Relaxed;
    const IDLE: u32 = 100;
    let mut round = 0u32;
    let mut idle = 0;
    let mut last = 0u64;
    loop {
        std::thread::sleep(every);
        let pieces: Vec<usize> = {
            let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
            let now = ASKED.load(Relaxed);
            idle = if now == last { idle + 1 } else { 0 };
            while idle > IDLE {
                hot = HOT_MOVED.wait(hot).unwrap_or_else(|e| e.into_inner());
                idle = 0;
            }
            round += 1;
            if round.is_multiple_of(64) {
                hot.retain(|_, n| {
                    *n /= 2;
                    *n > 0
                });
            }
            let mut most: Vec<(u32, usize)> = hot.iter().filter(|h| *h.1 >= 16).map(|(&p, &n)| (n, p)).collect();
            most.sort_unstable_by(|a, b| b.cmp(a));
            most.into_iter().take(EARLY_MOST).map(|(_, p)| p).collect()
        };
        let began = std::time::Instant::now();
        let mut asked = 0;
        for piece in pieces {
            if published(piece * EARLY_PIECE * PAGE, (piece + 1) * EARLY_PIECE * PAGE) {
                continue;
            }
            asked += 1;
            let _ = writes(piece * EARLY_PIECE * PAGE, (piece + 1) * EARLY_PIECE * PAGE, false);
        }
        EARLY[0].fetch_add(asked, Relaxed);
        EARLY[1].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        last = ASKED.load(Relaxed);
    }
}

pub(crate) fn ask_ahead_done() {
    if is_kept() {
        return;
    }
    let mut j = journal_mut();
    if !j.kept {
        j.ahead.clear();
        bump_ahead_gen();
    }
}

pub(crate) fn once() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_ASK_ONCE").is_none_or(|v| v != "0"))
}

pub(crate) fn ask_once(ranges: &[(usize, usize)]) {
    if !once() {
        return;
    }
    crate::host::watch_pipe::ask_once(ranges);
}

pub(crate) fn ask_once_direct(ranges: &[(usize, usize)]) {
    if !once() {
        return;
    }
    let _metered = crate::askline::Metered::new(1);
    let began = std::time::Instant::now();
    ask_once_body(ranges);
    use crate::askline::{ONCE_CALLS, ONCE_NS, STATS};
    STATS[ONCE_CALLS].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    STATS[ONCE_NS].fetch_add(began.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
}

fn once_pieces(ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
    crate::heap_hooks::tell_watch();
    let owned_ranges = owned_snapshot();
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|r| r.0 < r.1 && !published_after_tell(r.0, r.1))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .filter(|&(first, last)| !owned_in(&owned_ranges, first, last))
        .collect();
    pieces.sort_unstable();
    pieces.dedup();
    pieces
}

fn ask_pieces(
    pieces: &[(usize, usize)],
) -> Option<(Vec<(usize, usize)>, Vec<(usize, u16)>, Result<Askings, Asking>)> {
    let gap = crate::askcost::gap(once_gap());
    crate::askline::add(crate::askline::PIECES, pieces.len() as u64);
    if ask_by_res() {
        let mut tagged = res_clip_pieces(pieces);
        if tagged.is_empty() {
            return None;
        }
        tagged.sort_unstable();
        tagged.dedup();
        let runs = res_runs(&tagged, gap);
        crate::askline::add(crate::askline::RUNS, runs.len() as u64);
        let holding = std::time::Instant::now();
        let held = Askings::hold_or_all(merged(runs.iter().map(|&(.., first, last)| (first, last)).collect()));
        crate::askline::add(crate::askline::HOLD_NS, holding.elapsed().as_nanos() as u64);
        let (asked, written) = ask_by_res_runs(&tagged, &runs, ask_run_all);
        Some((merged(asked), written, held))
    } else {
        let runs = ahead_runs(pieces, gap);
        crate::askline::add(crate::askline::RUNS, runs.len() as u64);
        let holding = std::time::Instant::now();
        let held = Askings::hold_or_all(merged(runs.iter().map(|&(.., first, last)| (first, last)).collect()));
        crate::askline::add(crate::askline::HOLD_NS, holding.elapsed().as_nanos() as u64);
        let (mut asked, mut written) = (Vec::new(), Vec::new());
        for &(i, k, ..) in &runs {
            ask_run_all(&pieces[i..k], &mut asked, &mut written);
        }
        Some((merged(asked), written, held))
    }
}

fn ask_once_body(ranges: &[(usize, usize)]) {
    use std::sync::atomic::Ordering::Relaxed;
    ask_once_end();
    let mut pieces = once_pieces(ranges);
    if pieces.is_empty() {
        return;
    }
    let mut held_ahead: Vec<(usize, usize)> = Vec::new();
    if crate::askline::on() {
        if crate::askline::fresh_now() {
            crate::askline::STATS[crate::askline::FRESH_ASKS].fetch_add(1, Relaxed);
        } else if let Some((covered, rewritten)) = crate::askline::covered_now(writes_since_epoch) {
            let (ask, held) = crate::askline::split_covered(&pieces, &covered, &rewritten);
            let reasked = crate::askline::inside_count(&ask, &covered);
            crate::askline::STATS[crate::askline::HELD].fetch_add(held.len() as u64, Relaxed);
            crate::askline::STATS[crate::askline::REASKED].fetch_add(reasked as u64, Relaxed);
            if !held.is_empty() {
                crate::askline::STATS[crate::askline::USED].fetch_add(1, Relaxed);
            }
            pieces = ask;
            held_ahead = held;
        }
    }
    let fast = crate::askfast::Scope::begin();
    let (ahead, written, held) = match (pieces.is_empty(), held_ahead.is_empty()) {
        (true, true) => return,
        (true, false) => (Vec::new(), Vec::new(), None),
        (false, _) => match ask_pieces(&pieces) {
            Some((ahead, written, held)) => (ahead, written, Some(held)),
            None if held_ahead.is_empty() => return,
            None => (Vec::new(), Vec::new(), None),
        },
    };
    let ahead = if held_ahead.is_empty() {
        ahead
    } else {
        let mut all = ahead;
        all.extend(held_ahead);
        merged(all)
    };
    note_hot(&written);
    map_title_writes(&written);
    let mut j = journal_mut();
    let now = next_asking();
    j.ahead_asked = now;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
    j.kept = !ahead.is_empty();
    KEPT.store(j.kept, std::sync::atomic::Ordering::Release);
    j.ahead = ahead;
    bump_ahead_gen();
    drop(j);
    drop(held);
    reset_behind(fast.found());
}

pub(crate) fn pre_ask(ranges: &[(usize, usize)]) -> Option<(Vec<(usize, usize)>, u64)> {
    let _metered = crate::askline::Metered::new(2);
    let epoch = current_write_epoch();
    let pieces = once_pieces(ranges);
    if pieces.is_empty() {
        return None;
    }
    let fast = crate::askfast::Scope::begin();
    let (asked, written, held) = ask_pieces(&pieces)?;
    note_hot(&written);
    map_title_writes(&written);
    {
        let mut j = journal_mut();
        let now = next_asking();
        for (page, parts) in written {
            j.note(page, parts, now);
        }
    }
    drop(held);
    reset_behind(fast.found());
    (!asked.is_empty()).then_some((asked, epoch))
}

fn reset_behind(found: Vec<(usize, usize)>) {
    if found.is_empty() {
        return;
    }
    if let Err(found) = crate::askfast::queue(found, reset_now) {
        crate::askfast::STATS[crate::askfast::INLINE].fetch_add(found.len() as u64, std::sync::atomic::Ordering::Relaxed);
        reset_now(found);
    }
}

fn reset_now(ranges: Vec<(usize, usize)>) {
    use std::sync::atomic::Ordering::Relaxed;
    let res_of = |page: usize| {
        let cache = RES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .range(..=page)
            .next_back()
            .filter(|(_, s)| s.end > page && s.watchable && s.res_id != 0)
            .map(|(_, s)| s.res_id)
    };
    for (first, last, parts) in crate::askfast::group(ranges, res_of, crate::askfast::gap()) {
        let holding = std::time::Instant::now();
        let held = Askings::hold_or_all(vec![(first, last)]);
        crate::askfast::STATS[crate::askfast::HELPER_HOLD_NS].fetch_add(holding.elapsed().as_nanos() as u64, Relaxed);
        let mut written = Vec::new();
        match kernel_written(first, last) {
            Some(pages) => written = pages,
            None if parts.len() > 1 => {
                for (a, b) in parts {
                    if let Some(pages) = kernel_written(a, b) {
                        written.extend(pages);
                    }
                }
                written.sort_unstable_by_key(|&(page, _)| page);
                written.dedup_by(|b, a| {
                    if a.0 == b.0 {
                        a.1 |= b.1;
                        true
                    } else {
                        false
                    }
                });
            }
            None => {}
        }
        if !written.is_empty() {
            note_hot(&written);
            map_title_writes(&written);
            let mut j = journal_mut();
            let now = next_asking();
            for (page, parts) in written {
                j.note(page, parts, now);
            }
        }
        drop(held);
    }
}

pub(crate) fn ask_once_delta_reask_direct(uncovered: &[(usize, usize)], reask: &[(usize, usize)]) {
    if !once() || (uncovered.is_empty() && reask.is_empty()) {
        return;
    }
    if !reask.is_empty() {
        let cuts = merged(
            reask
                .iter()
                .filter(|&&(s, e)| s < e)
                .map(|&(s, e)| (s / PAGE, e.div_ceil(PAGE)))
                .collect(),
        );
        if !cuts.is_empty() {
            let mut j = journal_mut();
            let old = std::mem::take(&mut j.ahead);
            for (mut a, b) in old {
                for &(rs, re) in &cuts {
                    if re <= a {
                        continue;
                    }
                    if rs >= b {
                        break;
                    }
                    if a < rs {
                        j.ahead.push((a, rs));
                    }
                    a = a.max(re);
                    if a >= b {
                        break;
                    }
                }
                if a < b {
                    j.ahead.push((a, b));
                }
            }
            j.kept = !j.ahead.is_empty();
            KEPT.store(j.kept, std::sync::atomic::Ordering::Release);
            bump_ahead_gen();
        }
    }
    crate::heap_hooks::tell_watch();
    let owned_ranges = owned_snapshot();
    let existing = journal().ahead.clone();
    let mut pieces: Vec<(usize, usize)> = uncovered
        .iter()
        .chain(reask.iter())
        .filter(|&&(start, end)| start < end && !published_after_tell(start, end))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .filter(|&(first, last)| !ahead_contains(&existing, first, last) && !owned_in(&owned_ranges, first, last))
        .collect();
    if pieces.is_empty() {
        return;
    }
    pieces.sort_unstable();
    pieces.dedup();
    let runs = ahead_runs(&pieces, once_gap());
    let _held = Askings::hold_or_all(merged(runs.iter().map(|&(.., first, last)| (first, last)).collect()));
    let (mut asked, mut written) = (Vec::new(), Vec::new());
    for &(i, k, ..) in &runs {
        ask_run_all(&pieces[i..k], &mut asked, &mut written);
    }
    note_hot(&written);
    map_title_writes(&written);
    let mut j = journal_mut();
    let now = next_asking();
    j.ahead_asked = now;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
    j.ahead.extend(asked);
    let ahead = merged(std::mem::take(&mut j.ahead));
    j.kept = !ahead.is_empty();
    KEPT.store(j.kept, std::sync::atomic::Ordering::Release);
    j.ahead = ahead;
    bump_ahead_gen();
}

pub(crate) fn first() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| once() && std::env::var_os("LEILA_ASK_FIRST").is_some_and(|v| v == "1"))
}

pub(crate) struct AskedFirst(std::sync::Arc<(Mutex<bool>, Condvar)>);

impl AskedFirst {
    pub(crate) fn wait(self) {
        let done = &*self.0;
        let mut made = done.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*made {
            made = done.1.wait(made).unwrap_or_else(|e| e.into_inner());
        }
    }
}

pub(crate) fn ask_first(ranges: Vec<(usize, usize)>) -> AskedFirst {
    type Job = Box<dyn FnOnce() + Send>;
    static THREAD: std::sync::OnceLock<Option<Mutex<std::sync::mpsc::Sender<Job>>>> = std::sync::OnceLock::new();
    let done = std::sync::Arc::new((Mutex::new(false), Condvar::new()));
    let told = done.clone();
    let job: Job = Box::new(move || {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ask_once(&ranges)));
        *told.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        told.1.notify_all();
    });
    let thread = THREAD.get_or_init(|| {
        let (send, jobs) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("leila-ask".into())
            .spawn(move || {
                crate::cores::keep_on_fast_cores("leila-ask");
                let mut priority = crate::cores::Priority::new();
                jobs.into_iter().for_each(|job| {
                    priority.keep();
                    job()
                })
            })
            .ok()
            .map(|_| Mutex::new(send))
    });
    match thread {
        Some(send) => {
            if let Err(job) = send.lock().unwrap_or_else(|e| e.into_inner()).send(job) {
                (job.0)();
            }
        }
        None => job(),
    }
    AskedFirst(done)
}

pub(crate) fn ask_more(ranges: &[(usize, usize)]) -> bool {
    if !once() {
        return false;
    }
    let held = {
        let j = journal();
        j.kept.then(|| j.ahead.clone())
    };
    let Some(held) = held else {
        ask_once(ranges);
        return true;
    };
    let all_held = ranges.iter().all(|&(start, end)| {
        let (first, last) = (start / PAGE, end.div_ceil(PAGE));
        start >= end
            || published(start, end)
            || owned(first, last)
            || not_write_watched(first, last)
            || ahead_contains(&held, first, last)
    });
    if all_held {
        return false;
    }
    ask_rest(ranges);
    true
}

fn ask_rest(ranges: &[(usize, usize)]) {
    let mut ahead = journal().ahead.clone();
    crate::heap_hooks::tell_watch();
    let owned_ranges = owned_snapshot();
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|&&(start, end)| start < end && !published_after_tell(start, end))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .filter(|&(first, last)| {
            !ahead_contains(&ahead, first, last) && !owned_in(&owned_ranges, first, last) && !not_write_watched(first, last)
        })
        .collect();
    pieces.sort_unstable();
    pieces.dedup();
    let held;
    let (mut written, mut added) = (Vec::new(), Vec::new());
    if ask_by_res() {
        let mut tagged = res_clip_pieces(&pieces);
        if tagged.is_empty() {
            return;
        }
        tagged.sort_unstable();
        tagged.dedup();
        let runs = res_runs(&tagged, 0);
        held = Askings::hold_or_all(merged(runs.iter().map(|&(.., first, last)| (first, last)).collect()));
        for &(i, k, first, last) in &runs {
            if let Some(pages) = kernel_written(first, last) {
                written.extend(pages);
                added.push((first, last));
                continue;
            }
            res_invalidate(first * PAGE, (last - first) * PAGE);
            let mut covered_to = first;
            for &(a, b, _) in &tagged[i..k] {
                if covered_to < b && let Some(pages) = kernel_written(a, b) {
                    written.extend(pages);
                    added.push((a, b));
                    covered_to = b;
                }
            }
        }
    } else {
        let alone = merged(pieces.clone());
        held = Askings::hold_or_all(alone.clone());
        for (first, last) in alone {
            if let Some(pages) = kernel_written(first, last) {
                written.extend(pages);
                added.push((first, last));
                continue;
            }
            let begin = pieces.partition_point(|&(a, _)| a < first);
            let end = begin + pieces[begin..].partition_point(|&(a, _)| a < last);
            let mut covered_to = first;
            for &(a, b) in &pieces[begin..end] {
                if covered_to < b && let Some(pages) = kernel_written(a, b) {
                    written.extend(pages);
                    added.push((a, b));
                    covered_to = b;
                }
            }
        }
    }
    if !added.is_empty() {
        ahead.extend(added);
        ahead = merged(ahead);
    }
    note_hot(&written);
    map_title_writes(&written);
    let mut j = journal_mut();
    let now = next_asking();
    j.ahead_asked = now;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
    j.kept = !ahead.is_empty();
    KEPT.store(j.kept, std::sync::atomic::Ordering::Release);
    j.ahead = ahead;
    bump_ahead_gen();
    drop(held);
}

pub(crate) fn ask_once_end() {
    if !is_kept() {
        return;
    }
    let mut j = journal_mut();
    if j.kept {
        j.kept = false;
        KEPT.store(false, std::sync::atomic::Ordering::Release);
        j.ahead.clear();
        bump_ahead_gen();
    }
}

pub(crate) fn wrote(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    if epochs_on() {
        record_write_epoch(at, len);
    }
    if !is_kept() {
        return;
    }
    let mut j = journal_mut();
    if !j.kept {
        return;
    }
    let now = next_asking();
    j.ahead_asked = now;
    for page in at / PAGE..at.saturating_add(len).div_ceil(PAGE) {
        j.note(page, WHOLE, now);
    }
    for (_, others) in elsewhere(at, len) {
        for other in others {
            j.note(other / PAGE, WHOLE, now);
        }
    }
}

pub(crate) fn elsewhere_blocks(at: usize, len: usize) -> Vec<usize> {
    if len == 0 {
        return Vec::new();
    }
    let mut aliases = Vec::new();
    for (_, others) in elsewhere(at, len) {
        aliases.extend(others);
    }
    aliases
}

fn elsewhere(at: usize, len: usize) -> Vec<(usize, Vec<usize>)> {
    elsewhere_in([(at, len)])
}

fn elsewhere_in(spans: impl IntoIterator<Item = (usize, usize)>) -> Vec<(usize, Vec<usize>)> {
    if !view_guard() {
        return Vec::new();
    }
    let mut spans = spans.into_iter()
        .filter(|&(_, len)| len != 0)
        .map(|(at, len)| (at / BLOCK * BLOCK, at.saturating_add(len)))
        .peekable();
    if spans.peek().is_none() {
        return Vec::new();
    }
    crate::inplace::shown_elsewhere_in(spans)
}

fn ask_run(pieces: &[(usize, usize)], asked: &mut Vec<(usize, usize)>, written: &mut Vec<(usize, u16)>) {
    if pieces.len() < 2 {
        return;
    }
    let first = pieces[0].0;
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    if let Some(pages) = kernel_written(first, last) {
        written.extend(pages);
        asked.push((first, last));
        return;
    }
    let (a, b) = pieces.split_at(pieces.len() / 2);
    ask_run(a, asked, written);
    ask_run(b, asked, written);
}

fn ask_run_all(pieces: &[(usize, usize)], asked: &mut Vec<(usize, usize)>, written: &mut Vec<(usize, u16)>) {
    if pieces.is_empty() {
        return;
    }
    let first = pieces[0].0;
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    if asked.iter().rev().take(4).any(|&(x, y)| x <= first && last <= y) {
        return;
    }
    if let Some(pages) = kernel_written(first, last) {
        written.extend(pages);
        asked.push((first, last));
        return;
    }
    if pieces.len() == 1 {
        return;
    }
    let (a, b) = pieces.split_at(pieces.len() / 2);
    ask_run_all(a, asked, written);
    ask_run_all(b, asked, written);
}

#[inline]
fn ahead_contains(ahead: &[(usize, usize)], first: usize, last: usize) -> bool {
    debug_assert!(ahead.windows(2).all(|w| w[0].1 < w[1].0));
    if ahead.len() <= 8 {
        ahead.iter().any(|&(a, b)| a <= first && last <= b)
    } else {
        let i = ahead.partition_point(|&(a, _)| a <= first);
        i > 0 && ahead[i - 1].1 >= last
    }
}

pub(crate) fn asked(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>)> {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let j = journal();
    let of = |j: &Journal| {
        if j.sync_epochs {
            WRITTEN_EPOCHS.collect_range(first, last)
        } else {
            j.written.range(first..last).map(|(&p, &w)| (p, w)).collect()
        }
    };
    if ahead_contains(&j.ahead, first, last) {
        return Some((j.ahead_asked, of(&j)));
    }
    owned(first, last).then(|| (next_asking(), of(&j)))
}

pub(crate) fn would_wait(start: usize, end: usize, guarded: bool) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let ahead = ahead_contains(&journal().ahead, first, last);
    if ahead || guarded && published(start, end) {
        return false;
    }
    ASKING.0.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, b)| a < last && first < b)
}

pub(crate) fn writes(start: usize, end: usize, guarded: bool) -> Option<(u64, Vec<(usize, u64)>)> {
    writes_with(start, end, guarded, |j, first, last| {
        if j.sync_epochs {
            WRITTEN_EPOCHS.collect_range(first, last)
        } else {
            j.written.range(first..last).map(|(&p, &w)| (p, w)).collect()
        }
    })
}

pub(crate) fn writes_since(start: usize, end: usize, guarded: bool, since: u64) -> Option<(u64, bool)> {
    writes_with(start, end, guarded, |j, first, last| {
        if j.sync_epochs {
            WRITTEN_EPOCHS.any_after(first, last, since)
        } else {
            j.written.range(first..last).any(|(_, &w)| w > since)
        }
    })
}

pub(crate) fn writes_after(start: usize, end: usize, guarded: bool, after: u64) -> Option<(u64, Vec<(usize, u64)>)> {
    writes_with(start, end, guarded, |j, first, last| {
        if j.sync_epochs {
            WRITTEN_EPOCHS.collect_after(first, last, after)
        } else {
            j.written.range(first..last).filter(|&(_, &w)| w > after).map(|(&p, &w)| (p, w)).collect()
        }
    })
}

pub(crate) fn can_track(start: usize, end: usize, guarded: bool) -> bool {
    writes_with(start, end, guarded, |_, _, _| ()).is_some()
}

fn writes_with<T>(
    start: usize,
    end: usize,
    guarded: bool,
    project: impl Fn(&Journal, usize, usize) -> T,
) -> Option<(u64, T)> {
    if guarded && soft().is_none() {
        materialize(start, end.saturating_sub(start));
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let of = |j: &Journal| project(j, first, last);
    let ahead = |j: &Journal| ahead_contains(&j.ahead, first, last).then(|| (j.ahead_asked, of(j)));
    if let Some(known) = ahead(&journal()) {
        return Some(known);
    }
    if owned(first, last) {
        let j = journal();
        return Some((next_asking(), of(&j)));
    }
    if guarded && published(start, end) {
        #[cfg(feature = "diagnostics")]
        {
            tally(2, 1);
            crate::faultbook::note(crate::faultbook::What::Known, first, last, 0);
        }
        let j = journal();
        return Some((next_asking(), of(&j)));
    }
    if !guarded && light() && PROTECTED.any(first, last) {
        return None;
    }
    let _range = Asking::hold(first, last);
    if let Some(known) = ahead(&journal()) {
        return Some(known);
    }
    let mut guards_asked = false;
    let refused = guarded && not_write_watched(first, last);
    let pages = match if refused { None } else { kernel_written(first, last) } {
        Some(pages) => pages,
        None => {
            guards_asked = true;
            if !guarded {
                return None;
            }
            #[cfg(feature = "diagnostics")]
            let guarding = std::time::Instant::now();
            let written = guard(first * PAGE, last * PAGE).map(|pages| pages.into_iter().map(|p| (p, WHOLE)).collect::<Vec<_>>());
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                let us = guarding.elapsed().as_micros() as u64;
                add(C::GuardUs, us);
                if written.is_some() {
                    add(C::Watches, 1);
                    add(C::WatchUs, us);
                    slow(us);
                }
            }
            written?
        }
    };
    if pages.is_empty() {
        if guards_asked && light() {
            publish_range(first, last);
        }
        let j = journal();
        return Some((next_asking(), of(&j)));
    }
    map_title_writes(&pages);
    let answer = {
        let mut j = journal_mut();
        let now = next_asking();
        for &(page, parts) in &pages {
            j.note(page, parts, now);
        }
        (now, of(&j))
    };
    if guards_asked && light() {
        publish_range(first, last);
    }
    Some(answer)
}

#[allow(dead_code)]
pub(crate) fn nothing_new_with(
    ahead: &[(usize, usize)],
    start: usize,
    end: usize,
    base: usize,
    copied_at: &[std::sync::atomic::AtomicU64],
    ranged: u64,
) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let known = published(start, end);
    #[cfg(feature = "diagnostics")]
    if known {
        crate::faultbook::note(crate::faultbook::What::Known, first, last, 1);
    }
    let known = known || owned(first, last);
    if !known && !ahead_contains(ahead, first, last) {
        return false;
    }
    let Some(taken) = first.checked_sub(base).and_then(|from| copied_at.get(from..last - base)) else {
        return false;
    };
    WRITTEN_EPOCHS.all_within(first, last, taken, ranged)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn nothing_new_single(
    start: usize,
    end: usize,
    base: usize,
    copied_at: &[std::sync::atomic::AtomicU64],
    ranged: u64,
) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let known = published(start, end);
    #[cfg(feature = "diagnostics")]
    if known {
        crate::faultbook::note(crate::faultbook::What::Known, first, last, 1);
    }
    let known = known || owned(first, last);
    if !known && !ahead_contains(&journal().ahead, first, last) {
        return false;
    }
    let Some(taken) = first.checked_sub(base).and_then(|from| copied_at.get(from..last - base)) else {
        return false;
    };
    WRITTEN_EPOCHS.all_within(first, last, taken, ranged)
}

fn new_in(j: &Journal, known: bool, first: usize, last: usize, taken: &[u64], ranged: u64) -> bool {
    if !known && !ahead_contains(&j.ahead, first, last) {
        return false;
    }
    (ranged != 0 || taken.iter().all(|&at| at != 0))
        && j.written.range(first..last).all(|(&page, &write)| write <= taken[page - first].max(ranged))
}

pub(crate) fn nothing_new_all(looks: &[(usize, usize, Vec<u64>, u64)]) -> Vec<bool> {
    let known: Vec<bool> = looks
        .iter()
        .map(|&(start, end, ..)| {
            let known = published(start, end);
            #[cfg(feature = "diagnostics")]
            if known {
                crate::faultbook::note(crate::faultbook::What::Known, start / PAGE, end.div_ceil(PAGE), 1);
            }
            known || owned(start / PAGE, end.div_ceil(PAGE))
        })
        .collect();
    let j = journal();
    looks
        .iter()
        .zip(known)
        .map(|((start, end, taken, ranged), known)| new_in(&j, known, start / PAGE, end.div_ceil(PAGE), taken, *ranged))
        .collect()
}

impl Tracked {
    pub(crate) fn take(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        crate::host::watch_pipe::take_tracked(self, from, to)
    }

    pub(crate) fn take_direct(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        let (from, to) = (from.max(self.start), to.min(self.end));
        if from >= to {
            return Vec::new();
        }
        let Some((_, pages)) = writes(from, to, true) else {
            return Vec::new();
        };
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let mut new: Vec<(usize, u64)> = Vec::new();
        for (page, write) in pages {
            let last = seen.get(&page).copied();
            if last.is_some_and(|last| last >= write) || (page * PAGE).max(from) >= ((page + 1) * PAGE).min(to) {
                continue;
            }
            if (page * PAGE).max(self.start) >= from
                && ((page + 1) * PAGE).min(self.end) <= to
            {
                seen.insert(page, write);
            }
            new.push((page, last.unwrap_or(0)));
        }
        let parts = if crate::toggled!("LEILA_TAKE_PARTS") { parts_written(&new) } else { vec![WHOLE; new.len()] };
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (&(page, last), &parts) in new.iter().zip(&parts) {
            for (first, past) in part_runs(if last == 0 { WHOLE } else { parts }) {
                let (start, end) = ((page * PAGE + first * KERNEL_PAGE).max(from), (page * PAGE + past * KERNEL_PAGE).min(to));
                if start >= end {
                    continue;
                }
                match ranges.last_mut() {
                    Some((_, last)) if *last == start => *last = end,
                    _ => ranges.push((start, end)),
                }
            }
        }
        ranges
    }
}

const BLOCK: usize = PAGE;

pub(crate) fn light() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LIGHT_REFRESH").is_none_or(|v| v != "0"))
}

struct Bits([std::sync::atomic::AtomicPtr<BitsPiece>; Bits::PIECES]);

type BitsPiece = [std::sync::atomic::AtomicU64; Bits::WORDS];

impl Bits {
    const WORDS: usize = 1 << 10;
    const PIECES: usize = 1 << 15;

    const fn new() -> Bits {
        Bits([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Bits::PIECES])
    }

    fn piece(&self, word: usize) -> Option<&BitsPiece> {
        let piece = self.0.get(word / Bits::WORDS)?.load(std::sync::atomic::Ordering::Acquire);
        unsafe { piece.as_ref() }
    }

    fn set(&self, block: usize) {
        self.swap_on(block);
    }

    fn swap_on(&self, block: usize) -> bool {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, SeqCst};
        let word = block / 64;
        let Some(place) = self.0.get(word / Bits::WORDS) else {
            return true;
        };
        if place.load(Acquire).is_null() {
            let piece: Box<BitsPiece> = Box::new([const { std::sync::atomic::AtomicU64::new(0) }; Bits::WORDS]);
            let piece = Box::into_raw(piece);
            if place.compare_exchange(std::ptr::null_mut(), piece, AcqRel, Acquire).is_err() {
                drop(unsafe { Box::from_raw(piece) });
            }
        }
        let bit = 1 << (block % 64);
        self.piece(word).is_none_or(|piece| piece[word % Bits::WORDS].fetch_or(bit, SeqCst) & bit != 0)
    }

    fn word(&self, word: usize) -> u64 {
        self.piece(word).map_or(0, |piece| piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::SeqCst))
    }

    fn take(&self, block: usize) -> bool {
        self.any(block, block + 1) && {
            let (word, bit) = (block / 64, 1 << (block % 64));
            self.piece(word)
                .is_some_and(|piece| piece[word % Bits::WORDS].fetch_and(!bit, std::sync::atomic::Ordering::SeqCst) & bit != 0)
        }
    }

    fn clear(&self, block: usize) {
        let word = block / 64;
        if let Some(piece) = self.piece(word) {
            piece[word % Bits::WORDS].fetch_and(!(1 << (block % 64)), std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn clear_all(&self, first: usize, last: usize) {
        let last = last.min(Bits::PIECES * Bits::WORDS * 64);
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            match self.piece(word) {
                Some(piece) => {
                    piece[word % Bits::WORDS].fetch_and(!mask, std::sync::atomic::Ordering::SeqCst);
                    block = until;
                }
                None => block = (word / Bits::WORDS + 1) * Bits::WORDS * 64,
            }
        }
    }

    fn any(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            match self.piece(word) {
                Some(piece) => {
                    if piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::SeqCst) & mask != 0 {
                        return true;
                    }
                    block = until;
                }
                None => block = (word / Bits::WORDS + 1) * Bits::WORDS * 64,
            }
        }
        false
    }

    fn all(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            let Some(piece) = self.piece(word) else {
                return false;
            };
            if piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::Acquire) & mask != mask {
                return false;
            }
            block = until;
        }
        first < last
    }
}

static PUBLISHED: Bits = Bits::new();

static CLEAN_BITS: Bits = Bits::new();
static HELD_BITS: Bits = Bits::new();

fn fast_publish() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_FAST_PUBLISH"))
}

static PROTECTED: Bits = Bits::new();

static BESIDE: Bits = Bits::new();

static OPENING: Bits = Bits::new();

static OPEN_DONE: Bits = Bits::new();

fn fault_asks() -> bool {
    crate::asked_for!("LEILA_FAULT_ASK")
}

thread_local! {
    static AGAIN: std::cell::Cell<(usize, u32, Option<std::time::Instant>)> =
        const { std::cell::Cell::new((0, 0, None)) };
}

fn again(at: usize, most: u32) -> bool {
    again_at(at, most, std::time::Instant::now())
}

fn again_at(at: usize, most: u32, now: std::time::Instant) -> bool {
    const NEAR: std::time::Duration = std::time::Duration::from_millis(1);
    let (last, times, when) = AGAIN.get();
    let recent = last == at && when.is_some_and(|w| now.saturating_duration_since(w) < NEAR);
    let times = if recent { times } else { 0 };
    if times >= most {
        AGAIN.set((at, times, Some(now)));
        return false;
    }
    AGAIN.set((at, times + 1, Some(now)));
    true
}

static TOLD: Bits = Bits::new();

static ALIASED: Bits = Bits::new();

struct Opened {
    block: usize,
    at: std::time::Instant,
    others: Vec<usize>,
    hot: Option<std::time::Duration>,
    took: bool,
}

static OPENED: Mutex<Vec<Opened>> = Mutex::new(Vec::new());
static TO_SETTLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn unlocked() -> bool {
    #[cfg(test)]
    if UNLOCKED_IN_TEST.get() {
        return true;
    }
    crate::toggled!("LEILA_FAULT_UNLOCKED")
}

#[cfg(test)]
thread_local! {
    static UNLOCKED_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn one_view_test() -> ViewTest {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if VIEW_TEST_HELD.get() {
        return ViewTest(None);
    }
    let held = ONE.lock().unwrap_or_else(|e| e.into_inner());
    VIEW_TEST_HELD.set(true);
    ViewTest(Some(held))
}

#[cfg(test)]
thread_local! {
    static VIEW_TEST_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) struct ViewTest(Option<std::sync::MutexGuard<'static, ()>>);

#[cfg(test)]
impl Drop for ViewTest {
    fn drop(&mut self) {
        if self.0.take().is_some() {
            VIEW_TEST_HELD.set(false);
        }
    }
}

#[cfg(feature = "diagnostics")]
static FAULTS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

fn widen() -> usize {
    #[cfg(test)]
    {
        WIDEN_IN_TEST.get()
    }
    #[cfg(not(test))]
    {
        static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        *N.get_or_init(|| {
            let n = std::env::var("LEILA_GUARD_WIDEN").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0).min(15);
            if n != 0 {
                tracing::info!(n, "a write fault opens up to {n} guarded blocks after its own that were written with it the last time (LEILA_GUARD_WIDEN)");
            }
            n
        })
    }
}

#[cfg(test)]
thread_local! {
    static WIDEN_IN_TEST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

static FAULT_AT: [std::sync::atomic::AtomicU32; 1 << 14] = [const { std::sync::atomic::AtomicU32::new(0) }; 1 << 14];

fn fault_stamp() -> u32 {
    (streak_frame() as u32 & 0x7fff_ffff) + 1
}

fn stamp_age(now: u32, stamp: u32) -> u32 {
    now.wrapping_sub(stamp) & 0x7fff_ffff
}

fn faulted_now(block: usize) {
    FAULT_AT[block % FAULT_AT.len()].store(fault_stamp(), std::sync::atomic::Ordering::Relaxed);
}

fn widen_after(block: usize) -> usize {
    use std::sync::atomic::Ordering::Relaxed;
    let most = widen();
    if most == 0 {
        return 0;
    }
    let now = fault_stamp();
    let before = FAULT_AT[block % FAULT_AT.len()].swap(now, Relaxed);
    if before == 0 || stamp_age(now, before) > 2 || streak_frame().is_multiple_of(8) {
        return 0;
    }
    let Some((base, bytes)) = crate::inplace::view_span(block * BLOCK, false) else {
        return 0;
    };
    let end = ((base + bytes) / BLOCK).min(block + 1 + most);
    let mut n = 0;
    for next in block + 1..end {
        let then = FAULT_AT[next % FAULT_AT.len()].load(Relaxed);
        if then == 0
            || stamp_age(now, then) > stamp_age(now, before)
            || !PROTECTED.any(next, next + 1)
            || crate::gpu_owned::any_in(next, next + 1)
        {
            break;
        }
        if OPENING.swap_on(next) {
            break;
        }
        if !PUBLISHED.any(next, next + 1) || !PROTECTED.any(next, next + 1) || ALIASED.any(next, next + 1) {
            OPENING.clear(next);
            break;
        }
        n += 1;
    }
    n
}

fn open_unlocked(block: usize) -> bool {
    use std::sync::atomic::Ordering::{Relaxed, SeqCst};
    use crate::memcalls::sys::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    if OPENING.swap_on(block) {
        return false;
    }
    let others: Vec<usize> = if ALIASED.any(block, block + 1) {
        if !open_one_view() {
            OPENING.clear(block);
            return false;
        }
        crate::inplace::pages_of(block * BLOCK).into_iter().map(|page| page / BLOCK).filter(|&other| other != block).collect()
    } else {
        Vec::new()
    };
    let mut widened = if others.is_empty() { widen_after(block) } else { 0 };
    for &other in &others {
        TOLD.set(other);
        BESIDE.set(other);
    }
    BESIDE.set(block);
    for next in block + 1..=block + widened {
        BESIDE.set(next);
    }
    for &other in &others {
        PUBLISHED.clear(other);
    }
    PUBLISHED.clear(block);
    put_count(block).store(0, Relaxed);
    for next in block + 1..=block + widened {
        PUBLISHED.clear(next);
        put_count(next).store(0, Relaxed);
    }
    let at = std::time::Instant::now();
    let mut old = 0;
    let mut done = false;
    let mut foreign = false;
    if widened != 0 {
        done = unsafe { VirtualProtect((block * BLOCK) as *const _, (widened + 1) * BLOCK, PAGE_READWRITE, &mut old) } != 0;
        if done && !matches!(old, PAGE_READONLY | PAGE_READWRITE) {
            unsafe {
                let mut was = 0;
                VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut was);
                VirtualProtect(((block + 1) * BLOCK) as *const _, widened * BLOCK, PAGE_READONLY, &mut was);
            }
            done = false;
            foreign = true;
        } else if !done {
            crate::memcalls::fix(crate::memcalls::Fix::GuardWidenRefused, 1);
        }
        if !done {
            for next in block + 1..=block + widened {
                OPENING.clear(next);
            }
            widened = 0;
        } else {
            crate::memcalls::fix(crate::memcalls::Fix::GuardWidened, 1);
            crate::memcalls::fix(crate::memcalls::Fix::GuardWidenedBlocks, widened as u64);
        }
    }
    if !done && !foreign {
        done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) } != 0;
        if done && !matches!(old, PAGE_READONLY | PAGE_READWRITE) {
            unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
            done = false;
        }
    }
    let took = !(done && old == PAGE_READWRITE);
    if done {
        OPEN_DONE.set(block);
        for next in block + 1..=block + widened {
            OPEN_DONE.set(next);
            faulted_now(next);
        }
    }
    #[cfg(feature = "diagnostics")]
    let told = others.len();
    {
        let mut opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
        let hot = hot();
        opened.push(Opened { block, at, others, hot, took });
        for next in block + 1..=block + widened {
            opened.push(Opened { block: next, at, others: Vec::new(), hot, took: true });
        }
        TO_SETTLE.store(opened.len(), SeqCst);
    }
    #[cfg(feature = "diagnostics")]
    {
        tally(8, at.elapsed().as_nanos() as u64);
        if done {
            let ns = began.elapsed().as_nanos() as u64;
            FAULTS[3].fetch_add(1, Relaxed);
            FAULTS[4].fetch_add(ns, Relaxed);
            crate::faultbook::note(crate::faultbook::What::Unlocked, block, told, ns);
        }
    }
    done
}

fn settle(g: &mut Guards) {
    use std::sync::atomic::Ordering::SeqCst;
    if TO_SETTLE.load(SeqCst) == 0 {
        return;
    }
    let opened = {
        let mut opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
        TO_SETTLE.store(0, SeqCst);
        std::mem::take(&mut *opened)
    };
    for Opened { block, at, mut others, hot, took } in opened {
        if !took {
            for &other in &others {
                TOLD.clear(other);
            }
            OPEN_DONE.clear(block);
            OPENING.clear(block);
            continue;
        }
        if g.aliased.contains(block) {
            if others.is_empty() {
                others = crate::inplace::pages_of(block * BLOCK)
                    .into_iter()
                    .map(|page| page / BLOCK)
                    .filter(|&other| other != block)
                    .collect();
            }
            g.unalias(block);
        }
        for &other in &others {
            g.clean.remove(other);
            PUBLISHED.clear(other);
        }
        if g.protected.remove(block) {
            g.clean.remove(block);
            g.soft.remove(block);
            PUBLISHED.clear(block);
            PROTECTED.clear(block);
        }
        g.opened_at(block, at, hot);
        for &other in &others {
            TOLD.clear(other);
        }
        OPEN_DONE.clear(block);
        OPENING.clear(block);
    }
}

fn unsettled(first: usize, last: usize) -> bool {
    OPENING.any(first, last) || TOLD.any(first, last)
}

static PUT: [std::sync::atomic::AtomicU32; 1 << 13] = [const { std::sync::atomic::AtomicU32::new(0) }; 1 << 13];

fn put_count(block: usize) -> &'static std::sync::atomic::AtomicU32 {
    &PUT[block % PUT.len()]
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Beside {
    Done,
    Full,
    Cannot,
}

#[inline]
pub(crate) fn guards_any(at: usize, len: usize) -> bool {
    PROTECTED.any(at / BLOCK, (at.saturating_add(len) - 1) / BLOCK + 1)
}

pub(crate) fn put_beside(block: usize, weight: u32, put: impl FnOnce(usize)) -> Beside {
    use std::sync::atomic::Ordering::Relaxed;
    if !light() || !view_guard() || !PROTECTED.any(block, block + 1) || OPENING.any(block, block + 1) {
        return Beside::Cannot;
    }
    let count = put_count(block);
    if count.load(Relaxed) + weight > crate::titlewrite::MOST {
        return Beside::Full;
    }
    let Some(_reading) = title_memory_reading_now() else {
        return Beside::Cannot;
    };
    let Some((page, shown)) = crate::inplace::beside_page(block * BLOCK) else {
        return Beside::Cannot;
    };
    put(page.wrapping_sub(block * BLOCK));
    count.fetch_add(weight, Relaxed);
    for view in shown.iter().filter(|&&view| view != 0) {
        BESIDE.set(view / BLOCK);
    }
    for view in shown.iter().filter(|&&view| view != 0) {
        PUBLISHED.clear(view / BLOCK);
    }
    Beside::Done
}

pub(crate) fn nothing_put(block: usize) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let count = put_count(block);
    count.load(Relaxed) < crate::titlewrite::MOST && count.fetch_add(1, Relaxed) < crate::titlewrite::MOST
}

pub(crate) fn written_beside(at: usize) {
    let page = at / BLOCK * BLOCK;
    let mut views = crate::inplace::pages_of(page);
    if views.is_empty() {
        views.push(page);
    }
    for &view in &views {
        BESIDE.set(view / BLOCK);
    }
    for view in views {
        PUBLISHED.clear(view / BLOCK);
    }
}

pub(crate) fn unguarded(first: usize, last: usize) -> Vec<usize> {
    let g = guards();
    (first..last)
        .filter(|&block| !g.protected.contains(block) && !g.absent.contains(block))
        .collect()
}

pub(crate) fn opened_for_writing(at: usize) {
    let block = at / BLOCK;
    if crate::toggled!("LEILA_COPY_OPEN_UNLOCKED") && unlocked() {
        if PROTECTED.any(block, block + 1) {
            open_unlocked(block);
        }
        return;
    }
    let mut g = guards();
    if open(&mut g, at, at + 1) != 0 {
        g.opened(at / BLOCK);
    }
}

fn publish_range(first: usize, last: usize) {
    if fast_publish() {
        for word in first / 64..last.div_ceil(64) {
            let mask = in_word(word * 64, first, last);
            let ok = (CLEAN_BITS.word(word) | HELD_BITS.word(word))
                & !PUBLISHED.word(word)
                & !BESIDE.word(word)
                & !OPENING.word(word)
                & !TOLD.word(word)
                & mask;
            for bit in BitsOf(ok) {
                let page = word * 64 + bit;
                if !unsettled(page, page + 1) {
                    PUBLISHED.set(page);
                    if BESIDE.any(page, page + 1)
                        || unsettled(page, page + 1)
                        || !(CLEAN_BITS.any(page, page + 1) || HELD_BITS.any(page, page + 1))
                    {
                        PUBLISHED.clear(page);
                    }
                }
            }
        }
        return;
    }
    let g = guards();
    for word in first / 64..last.div_ceil(64) {
        let mask = in_word(word * 64, first, last);
        let ok = (g.clean.word(word) | g.held.word(word)) & mask;
        for bit in BitsOf(ok) {
            let page = word * 64 + bit;
            if !unsettled(page, page + 1) {
                PUBLISHED.set(page);
                if BESIDE.any(page, page + 1) || unsettled(page, page + 1) {
                    PUBLISHED.clear(page);
                }
            }
        }
    }
}

fn clean_or_held(g: &Guards, first: usize, last: usize) -> bool {
    for word in first / 64..last.div_ceil(64) {
        let mask = in_word(word * 64, first, last);
        if (g.clean.word(word) | g.held.word(word)) & mask != mask {
            return false;
        }
    }
    true
}

fn known_holes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_KNOWN_HOLES").is_none_or(|v| v != "0") && light())
}

fn placeholder(block: usize) -> bool {
    #[repr(C)]
    #[derive(Default)]
    struct Region {
        allocation_base: usize,
        allocation_protect: u32,
        region_type: u32,
        region_size: usize,
        commit_size: usize,
        partition_id: usize,
        node_preference: usize,
    }
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQueryVirtualMemory(
            process: *mut std::ffi::c_void,
            at: *const std::ffi::c_void,
            class: u32,
            out: *mut std::ffi::c_void,
            len: usize,
            returned: *mut usize,
        ) -> i32;
    }
    const MEMORY_REGION_INFORMATION_EX: u32 = 7;
    const PLACEHOLDER_RESERVATION: u32 = 1 << 8;
    const STATUS_INVALID_INFO_CLASS: i32 = 0xC000_0003_u32 as i32;
    static UNKNOWN_CLASS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if reserved_placeholder(block) {
        return true;
    }
    if UNKNOWN_CLASS.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    let mut region = Region::default();
    let status = unsafe {
        NtQueryVirtualMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            (block * BLOCK) as *const _,
            MEMORY_REGION_INFORMATION_EX,
            (&raw mut region).cast(),
            size_of::<Region>(),
            std::ptr::null_mut(),
        )
    };
    if status == STATUS_INVALID_INFO_CLASS {
        if !UNKNOWN_CLASS.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::info!(
                "the host does not tell placeholders (MemoryRegionInformationEx): the runtime's own reservations are taken instead"
            );
        }
        return reserved_placeholder(block);
    }
    status >= 0 && region.region_type & PLACEHOLDER_RESERVATION != 0
}

static PLACEHOLDERS: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

pub fn title_placeholder_reserved(at: usize, len: usize) {
    res_invalidate(at, len);
    if len == 0 {
        return;
    }
    PLACEHOLDERS.lock().unwrap_or_else(|e| e.into_inner()).insert(at, at.saturating_add(len));
}

fn reserved_placeholder(block: usize) -> bool {
    let at = block * BLOCK;
    let held = PLACEHOLDERS.lock().unwrap_or_else(|e| e.into_inner());
    held.range(..=at).next_back().is_some_and(|(_, &end)| at + BLOCK <= end)
}

fn reserved_placeholder_any(first: usize, last: usize) -> bool {
    if first >= last {
        return false;
    }
    let start = first * BLOCK;
    let end = last * BLOCK;
    let held = PLACEHOLDERS.lock().unwrap_or_else(|e| e.into_inner());
    if held.range(..=start).next_back().is_some_and(|(_, &r_end)| r_end > start) {
        return true;
    }
    held.range(start..end).next().is_some()
}

fn not_write_watched(first: usize, last: usize) -> bool {
    if !light() || first >= last {
        return false;
    }
    let start = first * PAGE;
    let len = (last - first) * PAGE;
    PROTECTED.any(first, last)
        || crate::inplace::cover(start, len) != crate::inplace::Cover::None
        || reserved_placeholder_any(first, last)
}

fn placeholders_freed(at: usize, len: usize) {
    let mut held = PLACEHOLDERS.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_empty() {
        return;
    }
    if len == 0 {
        held.remove(&at);
        return;
    }
    let end = at.saturating_add(len);
    let gone: Vec<usize> = held.range(..end).filter(|&(_, &e)| e > at).map(|(&s, _)| s).collect();
    for start in gone {
        held.remove(&start);
    }
}

pub fn title_memory_allocated(at: usize, len: usize) {
    res_invalidate(at, len);
    if epochs_on() && len != 0 {
        record_write_epoch(at, len);
    }
    refusals_given(at, len);
    #[cfg(feature = "diagnostics")]
    crate::backing::allocated(at, len);
    if len == 0 || !known_holes() {
        return;
    }
    let mut g = guards();
    let blocks: Vec<usize> = g.held.range(at / BLOCK..at.saturating_add(len).div_ceil(BLOCK)).collect();
    for block in blocks {
        g.held.remove(block);
        PUBLISHED.clear(block);
    }
}

pub(crate) fn look_at_holes() {
    const PARTS: usize = 100;
    if !known_holes() {
        return;
    }
    static FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let blocks: Vec<usize> = {
        let g = guards();
        let from = FROM.load(std::sync::atomic::Ordering::Relaxed);
        let part: Vec<usize> = g.held.range(from..).take(g.held.len() / PARTS + 1).collect();
        FROM.store(part.last().map_or(0, |b| b + 1), std::sync::atomic::Ordering::Relaxed);
        part
    };
    let mut until = 0;
    for block in blocks {
        if block >= until {
            until = uncommitted_end(block);
        }
        if block >= until {
            let mut g = guards();
            if g.held.remove(block) {
                PUBLISHED.clear(block);
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::warn!(
                        address = format_args!("{:#x}", block * BLOCK),
                        "a placeholder of the title's was filled with nobody telling (LEILA_KNOWN_HOLES=0 asks every time)"
                    );
                });
            }
        }
    }
}

pub(crate) fn guarded(start: usize, end: usize) -> bool {
    PROTECTED.any(start / BLOCK, end.div_ceil(BLOCK))
}

fn published(start: usize, end: usize) -> bool {
    crate::heap_hooks::tell_watch();
    published_after_tell(start, end)
}

#[inline]
fn published_after_tell(start: usize, end: usize) -> bool {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    light() && PUBLISHED.all(first, last) && !BESIDE.any(first, last)
}

#[cfg(feature = "diagnostics")]
static ASKS: [std::sync::atomic::AtomicU64; 13] = [const { std::sync::atomic::AtomicU64::new(0) }; 13];

#[cfg(feature = "diagnostics")]
fn tally(what: usize, n: u64) {
    ASKS[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn asks() -> [u64; 13] {
    std::array::from_fn(|i| ASKS[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

fn guards_timed() -> std::sync::MutexGuard<'static, Guards> {
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let g = guards();
    #[cfg(feature = "diagnostics")]
    tally(7, started.elapsed().as_nanos() as u64);
    g
}

struct Blocks {
    pieces: BTreeMap<usize, Box<[u64; Blocks::WORDS]>>,
    mirror: Option<&'static Bits>,
}

impl Blocks {
    const WORDS: usize = 1 << 10;
    const IN_PIECE: usize = Blocks::WORDS * 64;

    const fn new() -> Blocks {
        Blocks {
            pieces: BTreeMap::new(),
            mirror: None,
        }
    }

    const fn new_mirrored(mirror: &'static Bits) -> Blocks {
        Blocks {
            pieces: BTreeMap::new(),
            mirror: Some(mirror),
        }
    }

    fn word(&self, word: usize) -> u64 {
        self.pieces.get(&(word / Blocks::WORDS)).map_or(0, |piece| piece[word % Blocks::WORDS])
    }

    fn contains(&self, block: usize) -> bool {
        self.word(block / 64) >> (block % 64) & 1 != 0
    }

    fn insert(&mut self, block: usize) -> bool {
        let piece = self.pieces.entry(block / Blocks::IN_PIECE).or_insert_with(|| Box::new([0; Blocks::WORDS]));
        let word = &mut piece[block % Blocks::IN_PIECE / 64];
        let was = *word;
        *word |= 1 << (block % 64);
        if was != *word {
            if let Some(m) = self.mirror {
                m.set(block);
            }
            true
        } else {
            false
        }
    }

    fn remove(&mut self, block: usize) -> bool {
        let Some(piece) = self.pieces.get_mut(&(block / Blocks::IN_PIECE)) else {
            return false;
        };
        let word = &mut piece[block % Blocks::IN_PIECE / 64];
        let was = *word;
        *word &= !(1 << (block % 64));
        if was != *word {
            if let Some(m) = self.mirror {
                m.clear(block);
                if !(CLEAN_BITS.any(block, block + 1) || HELD_BITS.any(block, block + 1)) {
                    PUBLISHED.clear(block);
                }
            }
            true
        } else {
            false
        }
    }

    fn insert_all(&mut self, blocks: std::ops::Range<usize>) {
        for block in blocks {
            self.insert(block);
        }
    }

    fn range(&self, range: impl RangeBounds<usize>) -> impl Iterator<Item = usize> + '_ {
        let first = match range.start_bound() {
            Bound::Included(&first) => first,
            Bound::Excluded(&before) => before.saturating_add(1),
            Bound::Unbounded => 0,
        };
        let last = match range.end_bound() {
            Bound::Included(&last) => last.saturating_add(1),
            Bound::Excluded(&last) => last,
            Bound::Unbounded => usize::MAX,
        }
        .max(first);
        self.pieces.range(first / Blocks::IN_PIECE..=last / Blocks::IN_PIECE).flat_map(move |(&piece, words)| {
            let base = piece * Blocks::IN_PIECE;
            let from = first.max(base) - base;
            let to = last.min(base + Blocks::IN_PIECE).saturating_sub(base);
            let words = if from < to { &words[from / 64..to.div_ceil(64)] } else { &[][..] };
            words.iter().enumerate().flat_map(move |(k, &bits)| {
                let at = (from / 64 + k) * 64;
                BitsOf(bits & in_word(at, from, to)).map(move |bit| base + at + bit)
            })
        })
    }

    fn len(&self) -> usize {
        self.pieces.values().flat_map(|piece| piece.iter()).map(|word| word.count_ones() as usize).sum()
    }

    #[allow(dead_code)]
    fn all(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let Some(piece) = self.pieces.get(&(block / Blocks::IN_PIECE)) else {
                return false;
            };
            let base = block / Blocks::IN_PIECE * Blocks::IN_PIECE;
            let piece_end = (base + Blocks::IN_PIECE).min(last);
            while block < piece_end {
                let at = block / 64 * 64;
                let mask = in_word(at, block, piece_end);
                if piece[(at - base) / 64] & mask != mask {
                    return false;
                }
                block = (at + 64).min(piece_end);
            }
        }
        true
    }
}

fn in_word(at: usize, from: usize, to: usize) -> u64 {
    let low = from.saturating_sub(at).min(64);
    let high = to.saturating_sub(at).min(64);
    if low >= high { 0 } else { (u64::MAX >> (64 - (high - low))) << low }
}

struct BitsOf(u64);

impl Iterator for BitsOf {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        let bit = (self.0 != 0).then(|| self.0.trailing_zeros() as usize)?;
        self.0 &= self.0 - 1;
        Some(bit)
    }
}

fn open_one_view() -> bool {
    crate::toggled!("LEILA_OPEN_ONE_VIEW")
}

fn rest() -> std::time::Duration {
    #[cfg(test)]
    {
        REST_IN_TEST.get()
    }
    #[cfg(not(test))]
    {
        static US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        if !crate::toggled!("LEILA_GUARD_REST") {
            return std::time::Duration::ZERO;
        }
        let us = *US.get_or_init(|| {
            std::env::var("LEILA_GUARD_REST").ok().and_then(|v| v.trim().parse().ok()).filter(|us| *us > 1).unwrap_or(3000)
        });
        std::time::Duration::from_micros(us)
    }
}

#[cfg(test)]
thread_local! {
    static REST_IN_TEST: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
    static HOT_IN_TEST: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

fn hot() -> Option<std::time::Duration> {
    #[cfg(test)]
    {
        let keep = HOT_IN_TEST.get();
        (!keep.is_zero()).then_some(keep)
    }
    #[cfg(not(test))]
    {
        static HOT: std::sync::OnceLock<(std::time::Duration, Option<u32>)> = std::sync::OnceLock::new();
        let &(keep, _bit) = HOT.get_or_init(|| {
            let ms = std::env::var("LEILA_GUARD_HOT").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|ms| *ms > 0.0);
            #[cfg(any(feature = "diagnostics", feature = "ab"))]
            let bit = crate::ab::bit("LEILA_GUARD_HOT");
            #[cfg(not(any(feature = "diagnostics", feature = "ab")))]
            let bit = None;
            let ms = ms.or(bit.map(|_| 50.0)).unwrap_or(0.0);
            (std::time::Duration::from_secs_f64(ms.min(1e6) / 1000.0), bit)
        });
        #[cfg(any(feature = "diagnostics", feature = "ab"))]
        if _bit.is_some_and(|bit| !crate::ab::on(bit)) {
            return None;
        }
        (!keep.is_zero()).then_some(keep)
    }
}

fn streak() -> Option<(u64, u64)> {
    #[cfg(test)]
    {
        STREAK_IN_TEST.get()
    }
    #[cfg(not(test))]
    {
        static ON: std::sync::OnceLock<Option<(u64, u64)>> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            let frames = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|n| *n >= 1);
            let need = frames("LEILA_GUARD_STREAK")?;
            let keep = frames("LEILA_GUARD_STREAK_KEEP").unwrap_or(16).min(100_000);
            tracing::info!(
                need,
                keep,
                "guarded blocks opened by write faults in {need} frames in a row are kept writable for {keep} frames, told as written at every asking (LEILA_GUARD_STREAK, LEILA_GUARD_STREAK_KEEP)"
            );
            Some((need, keep))
        })
    }
}

#[cfg(test)]
thread_local! {
    static STREAK_IN_TEST: std::cell::Cell<Option<(u64, u64)>> = const { std::cell::Cell::new(None) };
    static FRAME_IN_TEST: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

fn streak_frame() -> u64 {
    #[cfg(test)]
    if let Some(frame) = FRAME_IN_TEST.get() {
        return frame;
    }
    crate::frame::current()
}

#[derive(Clone, Copy, Default)]
struct Streak {
    last: u64,
    run: u64,
    until: u64,
}

struct Guards {
    protected: Blocks,
    soft: Blocks,
    clean: Blocks,
    absent: Blocks,
    held: Blocks,
    foreign: BTreeSet<usize>,
    kernel: Vec<(usize, usize)>,
    changing: Vec<(usize, usize)>,
    aliased: Blocks,
    opened: std::collections::HashMap<usize, (std::time::Instant, std::time::Duration), std::hash::BuildHasherDefault<PageHash>>,
    streak: std::collections::HashMap<usize, Streak, std::hash::BuildHasherDefault<PageHash>>,
}

impl Guards {
    fn left_alone(&self, block: usize) -> bool {
        self.kernel.iter().chain(&self.changing).any(|&(first, last)| (first..last).contains(&block))
    }

    fn rests(&self, block: usize, rest: std::time::Duration) -> bool {
        self.opened.get(&block).is_some_and(|&(at, hot)| at.elapsed() < rest.max(hot)) || self.kept(block)
    }

    fn kept(&self, block: usize) -> bool {
        if self.streak.is_empty() || streak().is_none() {
            return false;
        }
        let kept = self.streak.get(&block).is_some_and(|s| s.until > streak_frame());
        if kept {
            crate::memcalls::fix(crate::memcalls::Fix::GuardKeptAsked, 1);
        }
        kept
    }

    fn faulted_in(&mut self, block: usize, frame: u64) {
        let Some((need, keep)) = streak() else {
            return;
        };
        const MANY: usize = 1 << 15;
        if self.streak.len() >= MANY {
            self.streak.retain(|_, s| s.until > frame || s.last.saturating_add(2) >= frame);
            if self.streak.len() >= MANY {
                self.streak.clear();
            }
        }
        let s = self.streak.entry(block).or_default();
        let after_keep = s.until != 0 && frame <= s.until + 1;
        if s.run == 0 || frame != s.last {
            s.run = if s.run != 0 && (frame == s.last + 1 || after_keep) { s.run + 1 } else { 1 };
            s.last = frame;
        }
        if s.run >= need && s.until <= frame {
            crate::memcalls::fix(
                if after_keep { crate::memcalls::Fix::GuardKeptAgain } else { crate::memcalls::Fix::GuardKept },
                1,
            );
            s.until = frame + keep;
        }
    }

    fn opened(&mut self, block: usize) {
        self.opened_at(block, std::time::Instant::now(), hot());
    }

    fn opened_at(&mut self, block: usize, at: std::time::Instant, hot: Option<std::time::Duration>) {
        const MANY: usize = 1 << 13;
        if self.opened.len() >= MANY {
            self.opened.retain(|_, (at, hot)| at.elapsed() < (*hot).max(std::time::Duration::from_millis(50)));
            if self.opened.len() >= MANY {
                self.opened.clear();
            }
        }
        put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        self.faulted_in(block, streak_frame());
        let hot = hot
            .filter(|&keep| {
                self.opened.get(&block).is_some_and(|&(before, rested)| at.saturating_duration_since(before) < rested.max(rest()) + keep)
            })
            .unwrap_or_default();
        self.opened.insert(block, (at, hot));
    }

    fn alias(&mut self, block: usize) {
        ALIASED.set(block);
        self.aliased.insert(block);
    }

    fn unalias(&mut self, block: usize) {
        if self.aliased.remove(block) {
            ALIASED.clear(block);
        }
    }
}

static GUARDS: Mutex<Guards> = Mutex::new(Guards {
    protected: Blocks::new(),
    soft: Blocks::new(),
    clean: Blocks::new_mirrored(&CLEAN_BITS),
    absent: Blocks::new(),
    held: Blocks::new_mirrored(&HELD_BITS),
    foreign: BTreeSet::new(),
    kernel: Vec::new(),
    changing: Vec::new(),
    aliased: Blocks::new(),
    opened: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
    streak: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
});

fn guards() -> std::sync::MutexGuard<'static, Guards> {
    let mut g = match GUARDS.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => waited(3, || GUARDS.lock().unwrap_or_else(|e| e.into_inner())),
    };
    settle(&mut g);
    g
}

struct Landed([std::sync::atomic::AtomicPtr<LandedPiece>; Landed::PIECES]);

type LandedPiece = [std::sync::atomic::AtomicU32; Landed::PAGES];

impl Landed {
    const PAGES: usize = 1 << 16;
    const PIECES: usize = 1 << 19;

    fn stamp(frame: u64) -> u32 {
        (frame as u32 & 0x7fff_ffff) + 1
    }

    fn note(&self, page: usize, frame: u64) {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};
        let Some(place) = self.0.get(page / Landed::PAGES) else {
            return;
        };
        let mut piece = place.load(Acquire);
        if piece.is_null() {
            let made: Box<LandedPiece> = Box::new([const { std::sync::atomic::AtomicU32::new(0) }; Landed::PAGES]);
            let made = Box::into_raw(made);
            piece = match place.compare_exchange(std::ptr::null_mut(), made, AcqRel, Acquire) {
                Ok(_) => made,
                Err(there) => {
                    drop(unsafe { Box::from_raw(made) });
                    there
                }
            };
        }
        let at = unsafe { &(&*piece)[page % Landed::PAGES] };
        let stamp = Landed::stamp(frame);
        if at.load(Relaxed) != stamp {
            at.store(stamp, Relaxed);
        }
    }

    fn since(&self, page: usize, since: u64, now: u64) -> bool {
        let Some(place) = self.0.get(page / Landed::PAGES) else {
            return false;
        };
        let Some(piece) = (unsafe { place.load(std::sync::atomic::Ordering::Acquire).as_ref() }) else {
            return false;
        };
        let stamp = piece[page % Landed::PAGES].load(std::sync::atomic::Ordering::Relaxed);
        stamp != 0 && u64::from(Landed::stamp(now).wrapping_sub(stamp) & 0x7fff_ffff) <= now.saturating_sub(since)
    }
}

static LANDED: Landed = Landed([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Landed::PIECES]);

#[derive(Default)]
struct PageHash(u64);

impl std::hash::Hasher for PageHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0 ^ n).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(26).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

pub(crate) fn landing(at: usize, len: usize) {
    landing_open_guards(at, len);
    landed_direct(&[(at, len)]);
}

pub(crate) fn landing_open_guards(at: usize, len: usize) {
    let last = at.saturating_add(len).div_ceil(BLOCK);
    if !light() || PROTECTED.any(at / BLOCK, last) {
        let mut g = guards_timed();
        let opened = open(&mut g, at, at.saturating_add(len));
        #[cfg(feature = "diagnostics")]
        {
            tally(6, opened as u64);
            crate::faultbook::note(crate::faultbook::What::Ours, at / BLOCK, last, opened as u64);
        }
        let _ = opened;
    }
}

pub(crate) fn landed_direct(spans: &[(usize, usize)]) {
    if spans.is_empty() {
        return;
    }
    if epochs_on() {
        record_write_epoch_spans(spans);
    }
    let frame = crate::frame::current();
    for &(at, len) in spans {
        let (first, last) = (at / KERNEL_PAGE, (at + len.max(1) - 1) / KERNEL_PAGE);
        (first..=last).for_each(|page| LANDED.note(page, frame));
        for (block, others) in elsewhere(at, len) {
            let block = block / KERNEL_PAGE;
            let here = first.max(block)..=last.min(block + BLOCK / KERNEL_PAGE - 1);
            for other in others {
                here.clone().for_each(|page| LANDED.note(page - block + other / KERNEL_PAGE, frame));
            }
        }
    }
    crate::descriptor::host::remapped_ranges(spans.iter().copied());
}

pub(crate) fn landed_beside(pages: &[usize], spans: &[(usize, usize)]) -> (u64, Vec<(usize, u64)>) {
    if epochs_on() {
        record_write_epoch_spans(spans);
    }
    let mut before = Vec::with_capacity(spans.len());
    let noted;
    let elsewhere = elsewhere_in(spans.iter().copied());
    {
        let frame = crate::frame::current();
        for &page in pages {
            LANDED.note(page, frame);
        }
        for (block, others) in &elsewhere {
            let first = block / KERNEL_PAGE;
            for &page in pages.iter().filter(|&&page| (first..first + BLOCK / KERNEL_PAGE).contains(&page)) {
                others.iter().for_each(|other| LANDED.note(page - first + other / KERNEL_PAGE, frame));
            }
        }
    }
    {
        let mut j = journal_mut();
        let now = next_asking();
        noted = now;
        let mut blocks: Vec<(usize, u16)> = Vec::with_capacity(spans.len());
        for &page in pages {
            let (block, part) = (page / PARTS, 1u16 << (page % PARTS));
            match blocks.last_mut() {
                Some((last, parts)) if *last == block => *parts |= part,
                _ => blocks.push((block, part)),
            }
        }
        for (block, parts) in blocks {
            before.push((block, j.note(block, parts, now)));
        }
        for (_, others) in &elsewhere {
            for other in others {
                j.note(other / PAGE, WHOLE, now);
            }
        }
    }
    let aliases = elsewhere.into_iter().flat_map(|(_, others)| others).map(|other| (other, BLOCK));
    crate::descriptor::host::remapped_ranges(spans.iter().copied().chain(aliases));
    (noted, before)
}

pub(crate) fn block_published(block: usize) -> bool {
    published(block * BLOCK, (block + 1) * BLOCK)
}

pub(crate) fn landed_lately(at: usize, len: usize, frames: u64) -> bool {
    let now = crate::frame::current();
    (at / 4096..=(at + len.max(1) - 1) / 4096).any(|page| LANDED.since(page, now.saturating_sub(frames), now))
}

pub(crate) fn written_since_taken(at: usize, len: usize) -> bool {
    if len == 0 {
        return false;
    }
    let g = guards();
    (at / BLOCK..=(at + len - 1) / BLOCK)
        .all(|b| !g.clean.contains(b) && !g.absent.contains(b) && !g.protected.contains(b))
}

pub(crate) fn release_for_gpu_owned(block: usize) {
    if !PROTECTED.any(block, block + 1) {
        return;
    }
    let mut g = guards();
    if !PROTECTED.any(block, block + 1) {
        return;
    }
    open(&mut g, block * BLOCK, (block + 1) * BLOCK);
}

fn guard(start: usize, end: usize) -> Option<Vec<usize>> {
    crate::heap_hooks::tell_watch();
    static ASK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    if crate::gpu_owned::any_in(first, last) {
        crate::gpu_owned::ensure_cpu_accessible(start, end.saturating_sub(start));
    }
    let known = !*ASK.get_or_init(|| std::env::var_os("LEILA_GUARD_ASK").is_some_and(|v| v == "1"))
        && (PROTECTED.any(first, first + 1) || {
            let g = guards_timed();
            g.protected.contains(first) || g.absent.contains(first)
        });
    if !known && !is_view(start, end) {
        return None;
    }
    install();
    let mut g = guards_timed();
    if clean_or_held(&g, first, last) && !unsettled(first, last) {
        if !BESIDE.any(first, last) {
            #[cfg(feature = "diagnostics")]
            tally(3, 1);
            return Some(Vec::new());
        }
        let mut written = Vec::new();
        for word in first / 64..last.div_ceil(64) {
            let dirty = g.clean.word(word) & BESIDE.word(word) & in_word(word * 64, first, last);
            for bit in BitsOf(dirty) {
                let block = word * 64 + bit;
                if BESIDE.take(block) {
                    put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
                }
                written.push(block);
            }
        }
        drop(g);
        #[cfg(feature = "diagnostics")]
        {
            tally(3, 1);
            crate::faultbook::note(crate::faultbook::What::Asked, first, last, written.len() as u64);
        }
        return Some(written);
    }
    let unsure: Vec<usize> = if fast_publish() {
        let mut out = Vec::new();
        for word in first / 64..last.div_ceil(64) {
            let bits = (g.absent.word(word) & !g.held.word(word)) & in_word(word * 64, first, last);
            for bit in BitsOf(bits) {
                out.push(word * 64 + bit);
            }
        }
        out
    } else {
        g.absent.range(first..last).filter(|block| !g.held.contains(*block)).collect()
    };
    let mut came: Vec<(usize, bool)> = Vec::new();
    if !unsure.is_empty() {
        drop(g);
        let mut uncommitted_until = first;
        for block in unsure {
            if block >= uncommitted_until {
                uncommitted_until = uncommitted_end(block);
                #[cfg(feature = "diagnostics")]
                tally(9, 1);
            }
            if block >= uncommitted_until {
                came.push((block, is_view(block * BLOCK, (block + 1) * BLOCK)));
            }
        }
        g = guards_timed();
    }
    let rest = rest();
    let mut soft_cache: Option<Vec<(usize, usize)>> = None;
    fn get_soft(cache: &mut Option<Vec<(usize, usize)>>, first: usize, last: usize) -> &[(usize, usize)] {
        cache.get_or_insert_with(|| soft_runs(first * BLOCK, (last - first) * BLOCK)).as_slice()
    }
    #[cfg(feature = "diagnostics")]
    tally(4, 1);
    for &(block, view) in &came {
        if g.absent.remove(block) && !view {
            g.foreign.insert(block);
        }
    }
    let mut written = Vec::new();
    for word in first / 64..last.div_ceil(64) {
        let known = (g.clean.word(word) & !BESIDE.word(word) | g.absent.word(word)) & !OPENING.word(word) & !TOLD.word(word);
        written.extend(BitsOf(!known & in_word(word * 64, first, last)).map(|bit| word * 64 + bit));
    }
    let mut run: Option<(usize, usize)> = None;
    for &block in &written {
        if let Some((from, to)) = run
            && to != block
        {
            let soft = get_soft(&mut soft_cache, first, last);
            protect(&mut g, from, to, soft);
            run = None;
            drop(g);
            g = guards_timed();
        }
        if unsettled(block, block + 1) {
            if let Some((from, to)) = run.take() {
                let soft = get_soft(&mut soft_cache, first, last);
                protect(&mut g, from, to, soft);
            }
            continue;
        }
        if BESIDE.take(block) {
            put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        }
        if g.protected.contains(block) {
            if let Some((from, to)) = run.take() {
                let soft = get_soft(&mut soft_cache, first, last);
                protect(&mut g, from, to, soft);
            }
            if g.clean.contains(block) {
                continue;
            }
            if cover(&mut g, block, block + 1) {
                g.clean.insert(block);
            }
        } else if !g.foreign.contains(&block) && !g.left_alone(block) && !g.rests(block, rest) {
            run = Some((run.map_or(block, |r| r.0), block + 1));
        } else if let Some((from, to)) = run.take() {
            let soft = get_soft(&mut soft_cache, first, last);
            protect(&mut g, from, to, soft);
        }
    }
    if let Some((from, to)) = run {
        let soft = get_soft(&mut soft_cache, first, last);
        protect(&mut g, from, to, soft);
    }
    drop(g);
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Asked, first, last, written.len() as u64);
    Some(written)
}

fn is_view(start: usize, end: usize) -> bool {
    use crate::memcalls::sys::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    static HOLES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let holes = *HOLES.get_or_init(|| std::env::var_os("LEILA_GUARD_HOLES").is_none_or(|v| v != "0"));
    let mut at = start;
    loop {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        if n == 0 {
            return false;
        }
        if info.Type == MEM_MAPPED {
            return true;
        }
        if info.State == MEM_COMMIT || !holes {
            return false;
        }
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if next <= at || next >= end {
            return true;
        }
        at = next;
    }
}

fn protect(g: &mut Guards, from: usize, to: usize, soft: &[(usize, usize)]) {
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Taken, from, to, 0);
    protect_here(g, from, to, soft);
    cover(g, from, to);
}

pub(crate) const MANY_VIEWS: usize = 64;

fn view_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_VIEW_GUARD").is_none_or(|v| v != "0"))
}

#[cfg(feature = "diagnostics")]
pub(crate) static ALIASES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn cover(g: &mut Guards, from: usize, to: usize) -> bool {
    let mut all = true;
    let pages = elsewhere(from * BLOCK, (to - from) * BLOCK);
    if pages.len() > 1 && merge_guards() {
        protect_aliases_merged(g, &pages);
    }
    for (page, others) in pages {
        let block = page / BLOCK;
        if !g.protected.contains(block) {
            continue;
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        g.alias(block);
        let mut covered = true;
        for other in others {
            covered &= protect_alias(g, other / BLOCK);
        }
        if !covered {
            all = false;
            g.clean.remove(block);
        }
    }
    all
}

fn merge_guards() -> bool {
    #[cfg(test)]
    if MERGE_IN_TEST.get() {
        return true;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LEILA_GUARD_MERGE").is_some_and(|v| v == "1");
        if on {
            tracing::info!("guards of neighbouring blocks of one view go in one change of protection (LEILA_GUARD_MERGE=1)");
        }
        on
    })
}

#[cfg(test)]
thread_local! {
    static MERGE_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn protect_aliases_merged(g: &mut Guards, pages: &[(usize, Vec<usize>)]) {
    use crate::memcalls::sys::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let rest = rest();
    let mut todo: Vec<usize> = Vec::new();
    for (page, others) in pages {
        if !g.protected.contains(page / BLOCK) {
            continue;
        }
        g.alias(page / BLOCK);
        for &other in others {
            let block = other / BLOCK;
            g.alias(block);
            if OPENING.any(block, block + 1)
                || g.protected.contains(block)
                || g.left_alone(block)
                || soft_block(block)
                || g.rests(block, rest)
            {
                continue;
            }
            todo.push(block);
        }
    }
    todo.sort_unstable();
    todo.dedup();
    let mut i = 0;
    while i < todo.len() {
        let first = todo[i];
        let span = crate::inplace::view_span(first * BLOCK, true);
        let mut j = i + 1;
        while j < todo.len()
            && todo[j] == todo[j - 1] + 1
            && span.is_some_and(|(base, bytes)| (todo[j] + 1) * BLOCK <= base + bytes)
        {
            j += 1;
        }
        let n = j - i;
        i = j;
        if n < 2 || crate::gpu_owned::any_in(first, first + n) {
            continue;
        }
        (first..first + n).for_each(|block| PROTECTED.set(block));
        let mut old = 0;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let done = unsafe { VirtualProtect((first * BLOCK) as *const _, n * BLOCK, PAGE_READONLY, &mut old) } != 0;
        #[cfg(feature = "diagnostics")]
        {
            tally(5, n as u64);
            tally(8, started.elapsed().as_nanos() as u64);
        }
        if done && matches!(old, PAGE_READWRITE | PAGE_READONLY) {
            g.protected.insert_all(first..first + n);
            crate::memcalls::fix(crate::memcalls::Fix::GuardMergedRuns, 1);
            crate::memcalls::fix(crate::memcalls::Fix::GuardMergedBlocks, n as u64);
            #[cfg(feature = "diagnostics")]
            (first..first + n).for_each(|block| crate::faultbook::note(crate::faultbook::What::Alias, block, 0, 0));
            continue;
        }
        if done {
            unsafe { VirtualProtect((first * BLOCK) as *const _, n * BLOCK, old, &mut old) };
        }
        (first..first + n).for_each(|block| PROTECTED.clear(block));
    }
}

fn protect_alias(g: &mut Guards, block: usize) -> bool {
    use crate::memcalls::sys::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    g.alias(block);
    if OPENING.any(block, block + 1) {
        return false;
    }
    if g.protected.contains(block) {
        return true;
    }
    if g.left_alone(block) {
        return false;
    }
    if soft_block(block) {
        PROTECTED.set(block);
        g.protected.insert(block);
        g.soft.insert(block);
        SOFT_GUARDS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    if g.rests(block, rest()) {
        return false;
    }
    PROTECTED.set(block);
    let mut old = 0;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READONLY, &mut old) } != 0;
    #[cfg(feature = "diagnostics")]
    {
        tally(5, 1);
        tally(8, started.elapsed().as_nanos() as u64);
    }
    if done && matches!(old, PAGE_READWRITE | PAGE_READONLY) {
        g.protected.insert(block);
        #[cfg(feature = "diagnostics")]
        crate::faultbook::note(crate::faultbook::What::Alias, block, 0, 0);
        return true;
    }
    if done {
        unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
    }
    PROTECTED.clear(block);
    false
}

fn protect_here(g: &mut Guards, from: usize, to: usize, soft: &[(usize, usize)]) {
    use crate::memcalls::sys::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let set = |from: usize, to: usize| {
        let mut old = 0;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let mut done = unsafe {
            VirtualProtect(
                (from * BLOCK) as *const _,
                (to - from) * BLOCK,
                PAGE_READONLY,
                &mut old,
            ) != 0
        };
        if done && !matches!(old, PAGE_READWRITE | PAGE_READONLY) {
            unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, old, &mut old) };
            done = false;
        }
        #[cfg(feature = "diagnostics")]
        {
            tally(5, (to - from) as u64);
            tally(8, started.elapsed().as_nanos() as u64);
        }
        done
    };
    let note = |g: &mut Guards, from: usize, to: usize| {
        g.protected.insert_all(from..to);
        g.clean.insert_all(from..to);
    };
    (from..to).for_each(|block| PROTECTED.set(block));
    let any_soft = soft.iter().any(|&(at, n)| at < to * BLOCK && at + n > from * BLOCK);
    let in_books = |block: usize| soft.iter().any(|&(at, n)| at <= block * BLOCK && (block + 1) * BLOCK <= at + n);
    let by_block = |g: &mut Guards, from: usize, to: usize| {
        let mut uncommitted_until = from;
        for block in from..to {
            if in_books(block) {
                note(g, block, block + 1);
                g.soft.insert(block);
                SOFT_GUARDS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            if block >= uncommitted_until && set(block, block + 1) {
                note(g, block, block + 1);
                continue;
            }
            PROTECTED.clear(block);
            if block >= uncommitted_until {
                uncommitted_until = uncommitted_end(block);
                #[cfg(feature = "diagnostics")]
                tally(9, 1);
            }
            if block < uncommitted_until {
                g.absent.insert(block);
                if known_holes() && placeholder(block) {
                    g.held.insert(block);
                }
            }
        }
    };
    if !any_soft && to - from > 1 && merge_guards() {
        let pieces = view_pieces(from, to);
        if pieces.len() > 1 {
            crate::memcalls::fix(crate::memcalls::Fix::GuardRunsCut, 1);
            crate::memcalls::fix(crate::memcalls::Fix::GuardRunsCutPieces, pieces.len() as u64);
            for (a, b, one_view) in pieces {
                if one_view && set(a, b) {
                    note(g, a, b);
                } else {
                    by_block(&mut *g, a, b);
                }
            }
            return;
        }
    }
    if !any_soft && set(from, to) {
        note(g, from, to);
        return;
    }
    by_block(&mut *g, from, to);
}

fn view_pieces(from: usize, to: usize) -> Vec<(usize, usize, bool)> {
    let mut pieces: Vec<(usize, usize, bool)> = Vec::new();
    let mut at = from;
    while at < to {
        let (end, one_view) = match crate::inplace::view_span(at * BLOCK, true) {
            Some((base, bytes)) => ((base + bytes).div_ceil(BLOCK).clamp(at + 1, to), true),
            None => (crate::inplace::view_after(at * BLOCK).map_or(to, |next| (next / BLOCK).clamp(at + 1, to)), false),
        };
        match pieces.last_mut() {
            Some(last) if !one_view && !last.2 && last.1 == at => last.1 = end,
            _ => pieces.push((at, end, one_view)),
        }
        at = end;
    }
    pieces
}

fn uncommitted_end(block: usize) -> usize {
    use crate::memcalls::sys::{
        MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let n = unsafe { VirtualQuery((block * BLOCK) as *const _, &mut info, size_of_val(&info)) };
    if n != 0 && matches!(info.State, MEM_RESERVE | MEM_FREE) {
        (info.BaseAddress as usize).saturating_add(info.RegionSize) / BLOCK
    } else {
        block
    }
}

fn open(g: &mut Guards, start: usize, end: usize) -> usize {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    if first >= last {
        return 0;
    }
    let mut blocks: Vec<usize> = g.protected.range(first..last).collect();
    let here = blocks.len();
    let aliased: Vec<usize> = g.aliased.range(first..last).collect();
    if !aliased.is_empty() {
        let one = open_one_view();
        for block in aliased {
            g.unalias(block);
            for other in crate::inplace::pages_of(block * BLOCK) {
                let other = other / BLOCK;
                if one {
                    g.clean.remove(other);
                    PUBLISHED.clear(other);
                    continue;
                }
                g.unalias(other);
                if !(first..last).contains(&other) && g.protected.contains(other) {
                    blocks.push(other);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[1].fetch_add((blocks.len() - here) as u64, std::sync::atomic::Ordering::Relaxed);
    }
    unguard(g, &blocks);
    here
}

fn unguard(g: &mut Guards, blocks: &[usize]) {
    use crate::memcalls::sys::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let mut need_vp: Vec<usize> = Vec::new();
    for &block in blocks {
        g.protected.remove(block);
        g.clean.remove(block);
        PUBLISHED.clear(block);
        if g.soft.remove(block) {
            PROTECTED.clear(block);
        } else {
            need_vp.push(block);
        }
    }
    for block in need_vp {
        let mut old = 0;
        unsafe {
            if VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) != 0
                && !matches!(old, PAGE_READONLY | PAGE_READWRITE)
            {
                VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old);
            }
        }
        PROTECTED.clear(block);
    }
    #[cfg(feature = "diagnostics")]
    if !blocks.is_empty() {
        tally(8, started.elapsed().as_nanos() as u64);
    }
}

pub fn writing(at: usize, len: usize) {
    if epochs_on() {
        record_write_epoch(at, len);
    }
    let last = at.saturating_add(len).div_ceil(BLOCK);
    if !light() || PROTECTED.any(at / BLOCK, last) {
        let mut g = guards_timed();
        let opened = open(&mut g, at, at.saturating_add(len));
        #[cfg(feature = "diagnostics")]
        {
            tally(6, opened as u64);
            crate::faultbook::note(crate::faultbook::What::Ours, at / BLOCK, last, opened as u64);
        }
        let _ = opened;
    }
    crate::descriptor::host::remapped(at, len);
}

pub fn stream_written(at: usize, len: usize, all_views: bool) {
    if len == 0 {
        return;
    }
    if epochs_on() {
        record_write_epoch(at, len);
    }
    if !light() {
        writing(at, len);
        return;
    }
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    for block in first..last {
        BESIDE.set(block);
        PUBLISHED.clear(block);
        if !all_views {
            for other in crate::inplace::pages_of(block * BLOCK) {
                let b = other / BLOCK;
                BESIDE.set(b);
                PUBLISHED.clear(b);
            }
        }
    }
    crate::descriptor::host::remapped(at, len);
}

pub struct KernelWrite(usize, usize);

pub fn kernel_writing(at: usize, len: usize) -> KernelWrite {
    crate::gpu_owned::ensure_cpu_accessible(at, len);
    materialize(at, len);
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    {
        let mut g = guards_timed();
        open(&mut g, at, at.saturating_add(len));
        if len != 0 {
            let absent: Vec<usize> = g.absent.range(first..last).collect();
            for block in absent {
                g.absent.remove(block);
                if g.held.remove(block) {
                    PUBLISHED.clear(block);
                }
            }
            g.kernel.push((first, last));
        }
    }
    crate::descriptor::host::remapped(at, len);
    KernelWrite(first, if len == 0 { first } else { last })
}

impl Drop for KernelWrite {
    fn drop(&mut self) {
        if self.0 == self.1 {
            return;
        }
        let mut g = guards();
        if let Some(i) = g.kernel.iter().position(|&r| r == (self.0, self.1)) {
            g.kernel.swap_remove(i);
        }
        drop(g);
        if epochs_on() {
            record_write_epoch(self.0 * BLOCK, (self.1 - self.0) * BLOCK);
        }
    }
}

pub(crate) fn page_writes() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LEILA_PAGE_WRITES").as_deref().map(str::trim) {
        Ok("0") => 0,
        Ok("1") => 3,
        Ok("slots") => 2,
        Ok("all") => 7,
        _ => 1,
    })
}

pub(crate) static WRITTEN: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

pub fn title_memory_written(at: usize, len: usize, pages: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    if len == 0 {
        return;
    }
    if epochs_on() {
        record_write_epoch(at, len);
    }
    let mode = page_writes();
    let end = at.saturating_add(len);
    if pages {
        WRITTEN[0].fetch_add(1, Relaxed);
        WRITTEN[1].fetch_add(len as u64, Relaxed);
    } else {
        WRITTEN[3].fetch_add(1, Relaxed);
        if mode & 4 == 0 {
            return;
        }
    }
    {
        let mut g = guards();
        let guarded = g.protected.range(at / BLOCK..end.div_ceil(BLOCK)).count() as u64;
        if pages {
            WRITTEN[2].fetch_add(guarded, Relaxed);
        }
        if mode & 1 != 0 && guarded != 0 {
            open(&mut g, at, end);
        }
    }
    crate::descriptor::host::page_written(at, len);
}

pub(crate) fn views_mapped(section: usize, offset: u64, len: usize) {
    if !view_guard() {
        return;
    }
    let ranges = crate::inplace::views_of_section(section, offset, len);
    if !ranges.iter().any(|&(at, n)| PROTECTED.any(at / BLOCK, (at + n).div_ceil(BLOCK))) {
        return;
    }
    let mut g = guards();
    let blocks: Vec<usize> =
        ranges.iter().flat_map(|&(at, n)| g.protected.range(at / BLOCK..(at + n).div_ceil(BLOCK)).collect::<Vec<_>>()).collect();
    #[cfg(feature = "diagnostics")]
    ALIASES[2].fetch_add(blocks.len() as u64, std::sync::atomic::Ordering::Relaxed);
    unguard(&mut g, &blocks);
}

pub fn title_memory_splitting(at: usize, len: usize) {
    let others: Vec<usize> = elsewhere(at, len).into_iter().flat_map(|(_, others)| others).collect();
    if others.is_empty() {
        return;
    }
    let mut g = guards();
    for &other in &others {
        g.clean.remove(other / BLOCK);
        PUBLISHED.clear(other / BLOCK);
    }
    open(&mut g, at, at.saturating_add(len));
    for other in others {
        open(&mut g, other, other + BLOCK);
        if CHANGING.get().0 {
            CHANGING.set((true, true));
            g.changing.push((other / BLOCK, other / BLOCK + 1));
        }
    }
}

static MAPPING: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[path = "rangelock.rs"]
pub(crate) mod rangelock;

static RANGES: rangelock::RangeLock = rangelock::RangeLock::new();

pub(crate) fn range_lock() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    match RANGE_LOCK.load(Relaxed) {
        0 => {
            let on = std::env::var_os("LEILA_RANGE_LOCK").is_some_and(|v| v == "1");
            match RANGE_LOCK.compare_exchange(0, if on { 2 } else { 1 }, Relaxed, Relaxed) {
                Ok(_) => on,
                Err(set) => set == 2,
            }
        }
        v => v == 2,
    }
}

static RANGE_LOCK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn title_memory_by_range() -> bool {
    range_lock()
}

#[doc(hidden)]
pub fn set_range_lock(on: bool) {
    RANGE_LOCK.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
}

pub struct Remapping(
    #[allow(dead_code)] std::sync::RwLockWriteGuard<'static, ()>,
    #[allow(dead_code)] rangelock::RangeWrite<'static>,
);

impl Drop for Remapping {
    fn drop(&mut self) {
        if CHANGING.replace((false, false)).1 {
            guards().changing.clear();
        }
        CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    static CHANGING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

pub(crate) fn changes() -> u64 {
    CHANGES.load(std::sync::atomic::Ordering::SeqCst)
}

pub(crate) fn again_after_change(since: u64, mut f: impl FnMut() -> bool) -> bool {
    let mut since = since;
    for _ in 0..4 {
        let now = change_done();
        if now == since {
            return false;
        }
        since = now;
        if f() {
            return true;
        }
    }
    false
}

pub(crate) fn change_over() {
    let now = changes();
    if now.is_multiple_of(2) {
        return;
    }
    let started = std::time::Instant::now();
    while changes() == now && started.elapsed().as_millis() < 2 {
        for _ in 0..50 {
            std::hint::spin_loop();
        }
    }
}

fn change_done() -> u64 {
    let mut tries = 0;
    let mut started = None;
    loop {
        let now = changes();
        if now.is_multiple_of(2) {
            return now;
        }
        tries += 1;
        if tries < 100 {
            std::hint::spin_loop();
            continue;
        }
        if started.get_or_insert_with(std::time::Instant::now).elapsed().as_secs() >= 1 {
            return now;
        }
        unsafe { windows_sys::Win32::System::Threading::Sleep(u32::from(tries > 200)) };
    }
}

static MET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn came_back(at: usize, write: bool) -> bool {
    let there = || {
        if !write {
            return readable_view(at);
        }
        open(&mut guards(), at, at + 1) != 0 || writable(at)
    };
    let before = changes();
    if there() || again_after_change(before, there) {
        MET.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    false
}

fn readable_view(at: usize) -> bool {
    use crate::memcalls::sys::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE, VirtualQuery,
    };
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0
        && info.State == MEM_COMMIT
        && info.Type == MEM_MAPPED
        && matches!(info.Protect, PAGE_READONLY | PAGE_READWRITE)
}

pub(crate) fn lost(what: &'static str, at: usize, len: usize) {
    static LOST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = LOST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        let there = writable(at);
        tracing::warn!(n, what, at = format_args!("{at:#x}"), len, there, "title memory not written");
    }
}

pub fn title_memory_remapping() -> Remapping {
    title_memory_remapping_of(&[rangelock::ALL])
}

pub fn title_memory_remapping_of(ranges: &[(usize, usize)]) -> Remapping {
    install();
    let met = MET.load(std::sync::atomic::Ordering::Relaxed);
    if met != 0 {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if met >= 2 * SAID.load(std::sync::atomic::Ordering::Relaxed) {
            SAID.store(met, std::sync::atomic::Ordering::Relaxed);
            tracing::info!(met, "accesses of title threads that waited for a change of mapping");
        }
    }
    let changing = MAPPING.write().unwrap_or_else(|e| e.into_inner());
    let ranges: Vec<rangelock::Range> = ranges.iter().map(|&(at, len)| rangelock::range(at, len)).collect();
    let alone = RANGES.write(&ranges);
    CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    CHANGING.set((true, false));
    Remapping(changing, alone)
}

pub struct Reading(#[allow(dead_code)] Held);

enum Held {
    All(#[allow(dead_code)] std::sync::RwLockReadGuard<'static, ()>),
    Range(#[allow(dead_code)] rangelock::RangeRead<'static>),
}

pub fn title_memory_reading() -> Reading {
    if range_lock() {
        return Reading(Held::Range(RANGES.read(rangelock::ALL)));
    }
    Reading(Held::All(MAPPING.read().unwrap_or_else(|e| e.into_inner())))
}

pub fn title_memory_reading_of(at: usize, len: usize) -> Reading {
    if range_lock() {
        return Reading(Held::Range(RANGES.read(rangelock::range(at, len))));
    }
    title_memory_reading()
}

pub fn title_memory_reading_now() -> Option<Reading> {
    if range_lock() {
        return RANGES.try_read(rangelock::ALL).map(|r| Reading(Held::Range(r)));
    }
    match MAPPING.try_read() {
        Ok(guard) => Some(Reading(Held::All(guard))),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(Reading(Held::All(e.into_inner()))),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

pub fn title_memory_reading_of_now(at: usize, len: usize) -> Option<Reading> {
    if range_lock() {
        return RANGES.try_read(rangelock::range(at, len)).map(|r| Reading(Held::Range(r)));
    }
    title_memory_reading_now()
}

pub fn title_memory_remapped(at: usize, len: usize) {
    crate::gpu_owned::ensure_cpu_accessible(at, len);
    res_invalidate(at, len);
    if epochs_on() && len != 0 {
        record_write_epoch(at, len);
    }
    crate::texback::remapped(at, len);
    crate::readwatch::remapped(at, len);
    open(&mut title_memory_changed(at, len), at, at.saturating_add(len));
}

pub fn title_memory_notes_gathered<R>(f: impl FnOnce() -> R) -> R {
    crate::descriptor::host::remapped_gathered(f)
}

pub fn title_memory_unmapping(at: usize, len: usize) {
    crate::gpu_owned::drop_range(at, len);
    res_invalidate(at, len);
    if epochs_on() && len != 0 {
        record_write_epoch(at, len);
    }
    crate::texback::remapped(at, len);
    crate::readwatch::remapped(at, len);
    #[cfg(windows)]
    crate::hwrt::title_memory_freed(at, len);
    let mut g = title_memory_changed(at, len);
    if CHANGING.get().0 && len != 0 {
        CHANGING.set((true, true));
        let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
        match g.changing.last_mut() {
            Some(before) if before.1 == first => before.1 = last,
            _ => g.changing.push((first, last)),
        }
    }
    let blocks: Vec<usize> = g.protected.range(at / BLOCK..at.saturating_add(len).div_ceil(BLOCK)).collect();
    for block in blocks {
        g.protected.remove(block);
        g.clean.remove(block);
        g.soft.remove(block);
        PUBLISHED.clear(block);
        PROTECTED.clear(block);
    }
}

pub fn title_memory_freed(at: usize, len: usize) {
    if crate::gpu_owned::has_any() {
        let freed = if len != 0 { len } else { allocation_end(at, at).saturating_sub(at) };
        crate::gpu_owned::drop_range(at, freed);
    }
    res_invalidate(at, len);
    if epochs_on() {
        if len != 0 {
            record_write_epoch(at, len);
        } else {
            let _ = begin_write_epoch();
        }
    }
    let ro_len = if len != 0 {
        len
    } else if crate::shadow::has_gpu_readonly_from(at) {
        allocation_end(at, at).saturating_sub(at)
    } else {
        0
    };
    #[cfg(feature = "diagnostics")]
    crate::backing::freed(at, len);
    crate::shadow::write_combined_freed(at, len);
    crate::shadow::protection_freed(at, len);
    crate::shadow::gpu_readonly_freed(at, ro_len);
    let (need_inplace, need_texture) = (crate::inplace::holds_any(), crate::texture::has_host_written_ranges());
    if need_inplace || need_texture {
        let bytes = if len != 0 { len } else { allocation_end(at, at).saturating_sub(at) };
        if bytes != 0 {
            if need_texture {
                crate::texture::remapped(at, bytes);
            }
            if need_inplace {
                crate::inplace::title_memory_freeing(at, bytes);
            }
        }
    }
    placeholders_freed(at, len);
    let mut g = guards();
    let first = at / BLOCK;
    let noted = [g.protected.range(first..).next(), g.absent.range(first..).next(), g.foreign.range(first..).next().copied()];
    let Some(noted) = noted.into_iter().flatten().min() else {
        return;
    };
    let end = if len != 0 {
        at.saturating_add(len).div_ceil(BLOCK)
    } else {
        allocation_end(at, noted * BLOCK).div_ceil(BLOCK)
    };
    if noted >= end {
        return;
    }
    let absent: Vec<usize> = g.absent.range(first..end).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            PUBLISHED.clear(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(first..end).copied().collect();
    for block in foreign {
        g.foreign.remove(&block);
    }
    open(&mut g, at, end * BLOCK);
}

fn allocation_end(at: usize, inside: usize) -> usize {
    allocation_end_upto(at, inside, usize::MAX)
}

thread_local! {
    static PROBE_QUERIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(crate) fn res_bounded() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_RES_BOUNDED").is_some_and(|v| v == "1"))
}

fn allocation_end_upto(at: usize, inside: usize, upto: usize) -> usize {
    use crate::memcalls::sys::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let ask = |address: usize| {
        PROBE_QUERIES.with(|q| q.set(q.get() + 1));
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
        (n != 0 && info.AllocationBase as usize == at)
            .then(|| (info.BaseAddress as usize).saturating_add(info.RegionSize))
    };
    let mut end = at;
    let mut next = ask(inside.max(at));
    while let Some(to) = next {
        end = to;
        if end >= upto {
            break;
        }
        next = ask(to);
    }
    end
}

fn title_memory_changed(at: usize, len: usize) -> std::sync::MutexGuard<'static, Guards> {
    crate::texture::remapped(at, len);
    crate::descriptor::host::remapped(at, len);
    crate::inplace::views_gone(at, len);
    crate::inplace::title_memory_freeing(at, len);
    let mut g = guards();
    let range = at / BLOCK..at.saturating_add(len).div_ceil(BLOCK);
    BESIDE.clear_all(range.start, range.end);
    let absent: Vec<usize> = g.absent.range(range.clone()).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            PUBLISHED.clear(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(range.clone()).copied().collect();
    for block in foreign {
        g.foreign.remove(&block);
    }
    let aliased: Vec<usize> = g.aliased.range(range.clone()).collect();
    for block in aliased {
        g.unalias(block);
    }
    if hot().is_some() || cfg!(test) {
        g.opened.retain(|block, (_, hot)| hot.is_zero() || !range.contains(block));
    }
    if !g.streak.is_empty() {
        if range.len() <= 1024 {
            for block in range.clone() {
                g.streak.remove(&block);
            }
        } else {
            g.streak.retain(|block, _| !range.contains(block));
        }
    }
    g
}

static LAZY_VIEWS: std::sync::OnceLock<fn(usize, usize) -> bool> = std::sync::OnceLock::new();

pub fn use_lazy_views(materialize: fn(usize, usize) -> bool) {
    let _ = LAZY_VIEWS.set(materialize);
}

pub(crate) fn materialize(at: usize, len: usize) -> bool {
    match soft() {
        Some(soft) => (soft.materialize)(at, len.max(1)),
        None => LAZY_VIEWS.get().is_some_and(|f| f(at, len.max(1))),
    }
}

pub struct SoftViews {
    pub materialize: fn(usize, usize) -> bool,
    pub fault: fn(usize, usize) -> bool,
    pub read: fn(usize, *mut u8, usize) -> (bool, usize),
    pub runs: fn(usize, usize) -> Vec<(usize, usize)>,
}

static SOFT_VIEWS: std::sync::OnceLock<SoftViews> = std::sync::OnceLock::new();

pub fn use_soft_views(hooks: SoftViews) {
    let _ = SOFT_VIEWS.set(hooks);
}

pub(crate) fn soft() -> Option<&'static SoftViews> {
    SOFT_VIEWS.get()
}

pub(crate) fn soft_runs(at: usize, len: usize) -> Vec<(usize, usize)> {
    match soft() {
        Some(soft) if len != 0 => (soft.runs)(at, len),
        _ => Vec::new(),
    }
}

fn soft_block(block: usize) -> bool {
    soft_runs(block * BLOCK, BLOCK) == [(block * BLOCK, BLOCK)]
}

static SOFT_GUARDS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

pub fn soft_view_guards() -> [u64; 2] {
    [0, 1].map(|i| SOFT_GUARDS[i].load(std::sync::atomic::Ordering::Relaxed))
}

pub fn title_memory_card_owned(at: usize, len: usize) -> bool {
    crate::gpu_owned::any_in_range(at, at.saturating_add(len))
}

pub fn title_memory_made_real(at: usize, len: usize) {
    res_invalidate(at, len);
    if len == 0 {
        return;
    }
    crate::gpu_owned::ensure_cpu_accessible(at, len);
    let mut g = guards();
    open(&mut g, at, at.saturating_add(len));
}

pub(crate) fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_write(info: *mut EXCEPTION_POINTERS) -> i32 {
        let _fault = crate::timeline::span("a fault looked at");
        let r = unsafe { &*(*info).ExceptionRecord };
        const READ: usize = 0;
        const WRITE: usize = 1;
        let ours = crate::safecopy::failing_exit(r.ExceptionAddress as usize);
        let context = unsafe { (*info).ContextRecord };
        let fail = move |exit: usize| {
            unsafe { (*context).Rip = exit as u64 };
            EXCEPTION_CONTINUE_EXECUTION
        };
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            && r.NumberParameters >= 2
            && match soft() {
                Some(soft) => (soft.fault)(r.ExceptionInformation[1], r.ExceptionAddress as usize),
                None => materialize(r.ExceptionInformation[1], 1),
            }
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || r.NumberParameters < 2
            || r.ExceptionInformation[0] != WRITE
        {
            return match ours {
                Some(exit) => fail(exit),
                None if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
                    && r.NumberParameters >= 2
                    && r.ExceptionInformation[0] == READ
                    && came_back(r.ExceptionInformation[1], false) =>
                {
                    EXCEPTION_CONTINUE_EXECUTION
                }
                None => EXCEPTION_CONTINUE_SEARCH,
            };
        }
        let at = r.ExceptionInformation[1];
        let block = at / BLOCK;
        if PROTECTED.any(block, block + 1) {
            crate::heap_hooks::guard_fault(at, r.ExceptionAddress as usize, context);
        }
        if ours.is_none()
            && PROTECTED.any(block, block + 1)
            && crate::titlewrite::store(unsafe { &mut *context }, at)
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        if unlocked() && PROTECTED.any(block, block + 1) {
            if open_unlocked(block) {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                    crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
                }
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            if fault_asks() {
                let began = std::time::Instant::now();
                while OPENING.any(block, block + 1) && began.elapsed().as_micros() < 100 {
                    if writable(at) {
                        #[cfg(feature = "diagnostics")]
                        crate::faultbook::note(
                            crate::faultbook::What::Open,
                            block,
                            began.elapsed().as_nanos() as usize,
                            0,
                        );
                        return EXCEPTION_CONTINUE_EXECUTION;
                    }
                    for _ in 0..64 {
                        std::hint::spin_loop();
                    }
                }
            } else {
                #[cfg(feature = "diagnostics")]
                let began = std::time::Instant::now();
                const MOST: u32 = 8;
                if matches!(
                    wait_open_done(
                        || OPENING.any(block, block + 1),
                        || OPEN_DONE.any(block, block + 1),
                    ),
                    OpenWait::Done
                ) && ours.is_none()
                    && again(at, MOST)
                {
                    #[cfg(feature = "diagnostics")]
                    crate::faultbook::note(
                        crate::faultbook::What::Open,
                        block,
                        began.elapsed().as_nanos() as usize,
                        0,
                    );
                    return EXCEPTION_CONTINUE_EXECUTION;
                }
            }
            #[cfg(feature = "diagnostics")]
            FAULTS[5].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        for n in 0..3 {
            if !PROTECTED.any(block, block + 1)
                && ((n == 0 && ours.is_none() && !fault_asks() && again(at, 1)) || writable(at))
            {
                #[cfg(feature = "diagnostics")]
                crate::faultbook::note(crate::faultbook::What::Open, block, 0, 0);
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            #[cfg(feature = "diagnostics")]
            let began = std::time::Instant::now();
            let mut g = guards();
            #[cfg(feature = "diagnostics")]
            let waited = began.elapsed();
            let opened = open(&mut g, at, at + 1);
            if opened != 0 {
                g.opened(block);
                drop(g);
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                    let ns = waited.as_nanos().min(u128::from(u32::MAX)) as usize;
                    let held = (began.elapsed() - waited).as_nanos() as u64;
                    FAULTS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    FAULTS[1].fetch_add(ns as u64, std::sync::atomic::Ordering::Relaxed);
                    FAULTS[2].fetch_add(held, std::sync::atomic::Ordering::Relaxed);
                    crate::faultbook::note(crate::faultbook::What::Fault, block, opened << 32 | ns, held);
                    crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
                }
                return EXCEPTION_CONTINUE_EXECUTION;
            }
        }
        if writable(at) {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        match ours {
            Some(exit) => fail(exit),
            None if came_back(at, true) => EXCEPTION_CONTINUE_EXECUTION,
            None => EXCEPTION_CONTINUE_SEARCH,
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_write));
    });
}

fn writable(at: usize) -> bool {
    use crate::memcalls::sys::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
    };
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0 && info.State == MEM_COMMIT && info.Protect == PAGE_READWRITE
}

#[cfg(test)]
pub(crate) mod test_books {
    pub(crate) static IN_BOOKS: std::sync::Mutex<Vec<(usize, usize, usize)>> = std::sync::Mutex::new(Vec::new());

    pub(crate) fn books() {
        super::use_soft_views(super::SoftViews {
            materialize: |_, _| false,
            fault: |_, _| false,
            read: |at, to, len| {
                let views = IN_BOOKS.lock().unwrap_or_else(|e| e.into_inner());
                let readable = |view: &&(usize, usize, usize)| view.2 != 0 && (view.0..view.0 + view.1).contains(&at);
                if let Some(&(base, bytes, pages)) = views.iter().find(readable) {
                    let n = (base + bytes - at).min(len);
                    unsafe { std::ptr::copy_nonoverlapping((pages + (at - base)) as *const u8, to, n) };
                    return (true, n);
                }
                let next = views.iter().filter(|view| view.2 != 0).map(|view| view.0).filter(|&base| base > at).min();
                (false, next.map_or(len, |next| (next - at).min(len)))
            },
            runs: |at, len| {
                let views = IN_BOOKS.lock().unwrap_or_else(|e| e.into_inner());
                let mut runs: Vec<(usize, usize)> = views
                    .iter()
                    .map(|&(base, bytes, _)| (base.max(at), (base + bytes).min(at + len)))
                    .filter(|&(from, to)| from < to)
                    .map(|(from, to)| (from, to - from))
                    .collect();
                runs.sort_unstable();
                runs
            },
        });
    }
}

#[cfg(test)]
mod parts_tests {
    use super::*;

    #[test]
    fn part_runs_cover_exactly_the_written_parts() {
        for mask in 0..=u16::MAX {
            let mut reconstructed = 0u16;
            let mut previous_end = None;
            for (first, end) in part_runs(mask) {
                assert!(first < end && end <= PARTS);
                assert!(previous_end.is_none_or(|previous| previous < first));
                for part in first..end {
                    reconstructed |= 1 << part;
                }
                previous_end = Some(end);
            }
            assert_eq!(reconstructed, mask);
        }
    }

    #[test]
    fn the_parts_of_a_page_written_since_it_was_taken() {
        let mut j = Journal {
            written: BTreeMap::new(),
            parts: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
            ahead: Vec::new(),
            ahead_asked: 0,
            kept: false,
            sync_epochs: false,
        };
        assert_eq!(j.parts_since(7, 0), WHOLE);
        assert_eq!(j.note(7, WHOLE, 3), 0);
        assert_eq!(j.note(7, 0b10_0001, 4), 3);
        assert_eq!(j.note(7, 0b10_0000, 6), 4);
        assert_eq!(j.parts_since(7, 2), WHOLE);
        assert_eq!(j.parts_since(7, 3), 0b10_0001);
        assert_eq!(j.parts_since(7, 4), 0b10_0000);
        assert_eq!(j.parts_since(7, 5), 0b10_0000);
        assert_eq!(j.parts_since(7, 6), 0);
        assert_eq!(j.note(7, WHOLE, 8), 6);
        assert_eq!(j.parts_since(7, 7), WHOLE);
        assert_eq!(j.note(9, 0b100, 9), 0);
        assert_eq!(j.parts_since(9, 5), 0b100);
    }

    #[test]
    fn page_epochs_checks_single_and_multi_page_ranges() {
        use std::sync::atomic::AtomicU64;
        let table = PageEpochs::new();
        let taken = [AtomicU64::new(5), AtomicU64::new(5), AtomicU64::new(5), AtomicU64::new(5)];
        assert!(table.all_within(100, 101, &taken[..1], 0));
        assert!(table.all_within(100, 104, &taken, 0));
        let untaken = [AtomicU64::new(0)];
        assert!(!table.all_within(100, 101, &untaken, 0));
        assert!(table.all_within(100, 101, &untaken, 5));
        table.set(102, 6);
        assert!(table.all_within(100, 102, &taken[..2], 0));
        assert!(!table.all_within(102, 103, &taken[2..3], 0));
        assert!(!table.all_within(100, 104, &taken, 0));
        assert!(table.all_within(100, 104, &taken, 6));
        let high = (1usize << 16) + 1025;
        table.set(high, 12);
        let one = [AtomicU64::new(11)];
        assert!(!table.all_within(high, high + 1, &one, 0));
        assert!(table.all_within(high, high + 1, &one, 12));
    }

    #[test]
    fn page_epochs_collect_only_writes_after_the_cutoff() {
        let table = PageEpochs::new();
        let boundary = PageEpochs::L1_LEN * PageEpochs::L2_LEN;
        table.set(boundary - 2, 4);
        table.set(boundary - 1, 5);
        table.set(boundary + 1, 7);
        table.set(boundary + 2, 6);
        assert_eq!(table.collect_after(boundary - 2, boundary + 3, 5), [(boundary + 1, 7), (boundary + 2, 6)]);
        assert_eq!(table.collect_after(boundary + 1, boundary + 2, 5), [(boundary + 1, 7)]);
        let clean = table.collect_after(boundary - 2, boundary + 1, 5);
        assert!(clean.is_empty());
        assert_eq!(clean.capacity(), 0);
        assert_eq!(table.collect_after(boundary - 1, boundary, 5).capacity(), 0);
        assert_eq!(table.collect_range(boundary - 2, boundary), [(boundary - 2, 4), (boundary - 1, 5)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memcalls::sys::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };
    const MEM_WRITE_WATCH: u32 = 0x20_0000;

    #[test]
    fn ranges_asked_ahead_join_within_the_gap_alone() {
        let mib = (1 << 20) / PAGE;
        let pieces = [(0, 1), (1 + mib, 2 + mib), (4 + mib, 5 + mib)];
        assert_eq!(ahead_runs(&pieces, AHEAD_GAP), [(0, 3, 0, 5 + mib)]);
        assert_eq!(ahead_runs(&pieces, gap_pages(512)), [(0, 1, 0, 1), (1, 3, 1 + mib, 5 + mib)]);
        assert_eq!((gap_pages(8192), gap_pages(512), gap_pages(0), gap_pages(usize::MAX)), (AHEAD_GAP, mib / 2, 0, usize::MAX / PAGE));
        assert_eq!(ahead_runs(&[(0, 2), (2, 3)], 0), [(0, 2, 0, 3)]);
        assert_eq!(ahead_runs(&[(0, AHEAD_MAX), (AHEAD_MAX, AHEAD_MAX + 1)], 8 * mib).len(), 2);
        assert!(ahead_runs(&[], 8 * mib).is_empty());
    }

    #[test]
    fn written_pages_are_reported_to_every_asker() {
        let _one = crate::watch::one_view_test();
        let p = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4 * PAGE,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        } as usize;
        assert_ne!(p, 0);
        let (start, end) = (p, p + 4 * PAGE);
        let (none, before) = writes(start, end, false).expect("watched");
        assert!(before.iter().all(|&(_, w)| w < none), "{before:?}");
        unsafe { ((p + PAGE + 8) as *mut u8).write(1) };
        let (now, after) = writes(start, end, false).expect("watched");
        let new = |w: Vec<(usize, u64)>| w.into_iter().filter(|w| w.1 > none).collect::<Vec<_>>();
        assert_eq!(new(after), [(p / PAGE + 1, now)]);
        let (later, again) = writes(p + PAGE, p + 2 * PAGE, false).expect("watched");
        assert!(later > now);
        assert_eq!(new(again), [(p / PAGE + 1, now)]);
        assert_eq!(writes_since(start, end, false, none).map(|(_, changed)| changed), Some(true));
        assert_eq!(writes_since(start, end, false, now).map(|(_, changed)| changed), Some(false));
        assert_eq!(writes_since(start, p + PAGE, false, none).map(|(_, changed)| changed), Some(false));
        unsafe { ((p + 2 * PAGE + 8) as *mut u8).write(2) };
        let (summary, changed) = writes_since(start, end, false, later).expect("watched");
        assert!(changed);
        let (_, after_summary) = writes(start, end, false).expect("watched");
        assert_eq!(after_summary.into_iter().filter(|&(_, w)| w > later).collect::<Vec<_>>(), [(p / PAGE + 2, summary)]);
        let mut plain = vec![0u8; PAGE];
        assert!(
            writes(
                plain.as_mut_ptr() as usize,
                plain.as_ptr() as usize + PAGE,
                true
            )
            .is_none()
        );
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn kernel_reads_into_guarded_blocks_after_opening() {
        let _one = crate::watch::one_view_test();
        use std::io::{Read, Seek, Write};
        use crate::memcalls::sys::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
        };
        let view = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK).Value as usize
        };
        assert_ne!(view, 0);
        assert!(guard(view, view + 2 * BLOCK).is_some());
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"from the disk").unwrap();
        let read = |file: &mut std::fs::File| {
            file.rewind().unwrap();
            let into = unsafe { std::slice::from_raw_parts_mut((view + 100) as *mut u8, 13) };
            file.read(into).is_ok_and(|n| n == 13)
        };
        assert!(
            !read(&mut file),
            "the kernel does not fault into our handler"
        );
        writing(view + 100, 13);
        assert!(read(&mut file));
        let landed = unsafe { std::slice::from_raw_parts((view + 100) as *const u8, 13) };
        assert_eq!(landed, b"from the disk");
        assert_eq!(
            guard(view, view + 2 * BLOCK),
            Some((view / PAGE..view / PAGE + 1).collect())
        );
        title_memory_unmapping(view, 2 * BLOCK);
        unsafe {
            UnmapViewOfFile(
                crate::memcalls::sys::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view as *mut _,
                },
            )
        };
    }

    fn placeholder(blocks: usize) -> usize {
        use crate::memcalls::sys::{
            MEM_PRESERVE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                blocks * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            for block in 0..blocks - 1 {
                assert_ne!(
                    VirtualFree((p + block * BLOCK) as *mut _, BLOCK, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER),
                    0
                );
            }
            p
        }
    }

    fn private_at(at: usize, protect: u32) {
        use crate::memcalls::sys::{MEM_REPLACE_PLACEHOLDER, VirtualAlloc2};
        let got = unsafe {
            VirtualAlloc2(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                at as *const _,
                BLOCK,
                MEM_RESERVE | MEM_COMMIT | MEM_REPLACE_PLACEHOLDER,
                protect,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(got as usize, at);
    }

    fn protection(at: usize) -> u32 {
        use crate::memcalls::sys::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        unsafe {
            let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            VirtualQuery(at as *const _, &mut info, size_of_val(&info));
            info.Protect
        }
    }

    #[test]
    fn a_refresh_leaves_open_what_the_kernel_is_writing() {
        let _one = crate::watch::one_view_test();
        use std::io::{Read, Seek, Write};
        use crate::memcalls::sys::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
        let view = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK)
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        let pages = |block: usize| at / PAGE + block..at / PAGE + block + 1;
        assert!(writes(at, at + 2 * BLOCK, true).is_some());
        assert!(published(at, at + 2 * BLOCK) || !light());
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"from the disk").unwrap();
        file.rewind().unwrap();
        let writing = kernel_writing(at + 100, 13);
        for _ in 0..2 {
            assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
            let (now, found) = writes(at, at + BLOCK, true).expect("a view");
            assert!(found.contains(&(at / PAGE, now)));
            assert!(writable(at) && !writable(at + BLOCK));
            assert!(!published(at, at + BLOCK));
        }
        let into = unsafe { std::slice::from_raw_parts_mut((at + 100) as *mut u8, 13) };
        assert_eq!(file.read(into).expect("the kernel's write lands"), 13);
        assert_eq!(into, b"from the disk");
        drop(writing);
        assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
        assert!(!writable(at));
        assert_eq!(guard(at, at + 2 * BLOCK), Some(Vec::new()));
        title_memory_unmapping(at, 2 * BLOCK);
        unsafe { UnmapViewOfFile(view) };
    }

    #[test]
    fn what_is_left_alone_is_no_known_hole() {
        let _one = crate::watch::one_view_test();
        let p = placeholder(3);
        let known = |block: usize| published(p + block * BLOCK, p + (block + 1) * BLOCK);
        let ask = || writes(p, p + 3 * BLOCK, true).expect("as a view");
        ask();
        let holes = known_holes();
        assert!((0..3).all(known) == holes);
        let writing = kernel_writing(p + BLOCK + 5, 100);
        for _ in 0..2 {
            assert!(known(0) == holes && !known(1) && known(2) == holes);
            let (now, written) = ask();
            assert!(written.contains(&(p / PAGE + 1, now)));
            assert!(written.iter().all(|w| w.0 == p / PAGE + 1 || w.1 < now));
        }
        assert!(!guards().held.contains(p / BLOCK + 1));
        drop(writing);
        ask();
        assert!((0..3).all(known) == holes);
        {
            let _changing = title_memory_remapping();
            title_memory_unmapping(p, BLOCK);
            ask();
            assert!(!known(0) && !guards().held.contains(p / BLOCK));
        }
        ask();
        assert!((0..3).all(known) == holes);
        title_memory_freed(p, BLOCK);
        assert!(!known(0) && !guards().held.contains(p / BLOCK));
        title_memory_unmapping(p, 3 * BLOCK);
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    #[test]
    fn nothing_is_guarded_between_our_forgetting_it_and_its_unmapping() {
        let _one = crate::watch::one_view_test();
        use crate::memcalls::sys::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
        let view = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, BLOCK as u32, std::ptr::null());
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, BLOCK)
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        assert!(writes(at, at + BLOCK, true).is_some());
        let changing = title_memory_remapping();
        title_memory_unmapping(at, BLOCK);
        assert!(writes(at, at + BLOCK, true).is_some());
        {
            let g = guards();
            assert!(!g.protected.contains(at / BLOCK) && !g.clean.contains(at / BLOCK));
        }
        assert!(!published(at, at + BLOCK));
        unsafe { UnmapViewOfFile(view) };
        drop(changing);
        assert!(!guards().left_alone(at / BLOCK));
    }

    #[test]
    fn other_memory_at_a_guarded_address_keeps_its_protection() {
        let _one = crate::watch::one_view_test();
        use crate::memcalls::sys::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER, MapViewOfFile3, PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE, UnmapViewOfFile2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let p = placeholder(3);
        let view = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, BLOCK as u32, std::ptr::null());
            assert!(!section.is_null());
            MapViewOfFile3(
                section,
                GetCurrentProcess(),
                p as *const _,
                0,
                BLOCK,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(view.Value as usize, p);
        assert_eq!(guard(p, p + 3 * BLOCK).map(|w| w.len()), Some(3));
        assert_ne!(unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) }, 0);
        private_at(p, PAGE_EXECUTE_READ);
        private_at(p + BLOCK, PAGE_READWRITE);
        private_at(p + 2 * BLOCK, PAGE_EXECUTE_READWRITE);
        title_memory_allocated(p + BLOCK, 2 * BLOCK);
        let as_made = || {
            assert_eq!(protection(p), PAGE_EXECUTE_READ);
            assert_eq!(protection(p + BLOCK), PAGE_READWRITE);
            assert_eq!(protection(p + 2 * BLOCK), PAGE_EXECUTE_READWRITE);
        };
        let holes = [p / PAGE + 1, p / PAGE + 2];
        for _ in 0..2 {
            let written = guard(p, p + 3 * BLOCK).expect("as a view");
            assert!(holes.iter().all(|page| written.contains(page)), "copied every time");
            as_made();
            let g = guards();
            assert!(holes.iter().all(|&block| !g.held.contains(block) && !g.absent.contains(block)));
        }
        writing(p, BLOCK);
        as_made();
        title_memory_unmapping(p, 3 * BLOCK);
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    #[test]
    fn freed_memory_leaves_no_notes() {
        let _one = crate::watch::one_view_test();
        let p = placeholder(3);
        let noted = |block: usize| {
            let g = guards();
            let block = p / BLOCK + block;
            g.protected.contains(block) || g.clean.contains(block) || g.absent.contains(block)
        };
        assert!(guard(p, p + 3 * BLOCK).is_some());
        assert!(noted(0) && noted(1) && noted(2));
        title_memory_freed(p + BLOCK, 0);
        assert!(noted(0) && !noted(1) && noted(2));
        title_memory_freed(p, BLOCK);
        assert!(!noted(0) && noted(2));
        title_memory_freed(p + BLOCK, 0);
        assert!(noted(2));
        title_memory_freed(p + 2 * BLOCK, 0);
        assert!(!noted(2));
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    #[test]
    fn the_rest_of_the_one_asking_has_a_number_of_its_own() {
        let _one = crate::watch::one_view_test();
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        let ranges = [(p, p + 4 * PAGE)];
        ask_ahead(&ranges);
        let (copied, _) = writes(p, p + 4 * PAGE, false).expect("watched");
        unsafe { ((p + PAGE) as *mut u8).write_volatile(1) };
        ask_rest(&ranges);
        let last = journal().written.get(&(p / PAGE + 1)).copied();
        ask_once_end();
        assert!(last.is_some_and(|last| last > copied), "{last:?} is not after {copied}");
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn ask_rest_falls_back_per_piece_when_touching_unwatched_neighbour() {
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        let q = unsafe {
            VirtualAlloc((p + 2 * PAGE) as *mut _, 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        } as usize;
        let _ = writes(p, p + 2 * PAGE, false).expect("watched");
        unsafe { ((p + PAGE) as *mut u8).write_volatile(7) };
        let ranges = [(p, p + 2 * PAGE), (p + 2 * PAGE, p + 4 * PAGE)];
        ask_once_end();
        ask_rest(&ranges);
        let got = asked(p, p + 2 * PAGE);
        let unwatched = asked(p + 2 * PAGE, p + 4 * PAGE);
        ask_once_end();
        assert!(got.is_some(), "watched piece touching unwatched neighbour was not cached");
        assert!(
            got.unwrap().1.iter().any(|&(page, _)| page == p / PAGE + 1),
            "write to watched piece was not recorded"
        );
        assert!(unwatched.is_none());
        unsafe {
            if q != 0 {
                VirtualFree(q as *mut _, 0, MEM_RELEASE);
            }
            VirtualFree(p as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn single_pass_ask_once_caches_mixed_clustered_lone_and_unwatched_ranges() {
        let _one = crate::watch::one_view_test();
        let a = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        let b = unsafe {
            VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        let unwatched = unsafe {
            VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        } as usize;
        assert!(a != 0 && b != 0 && unwatched != 0);
        let _ = writes(a, a + 4 * PAGE, false).expect("watched a");
        let _ = writes(b, b + 2 * PAGE, false).expect("watched b");
        unsafe {
            ((a + 2 * PAGE) as *mut u8).write_volatile(3);
            ((b + PAGE) as *mut u8).write_volatile(5);
        }
        let ranges = [
            (a, a + PAGE),
            (a + 2 * PAGE, a + 3 * PAGE),
            (b, b + 2 * PAGE),
            (unwatched, unwatched + 2 * PAGE),
        ];
        ask_once(&ranges);
        assert!(is_kept());
        let got_a = asked(a + 2 * PAGE, a + 3 * PAGE).expect("a cached");
        let got_b = asked(b, b + 2 * PAGE).expect("b cached");
        assert!(got_a.1.iter().any(|&(page, _)| page == a / PAGE + 2));
        assert!(got_b.1.iter().any(|&(page, _)| page == b / PAGE + 1));
        assert!(asked(unwatched, unwatched + 2 * PAGE).is_none());
        ask_once_end();
        assert!(!is_kept());
        unsafe {
            VirtualFree(unwatched as *mut _, 0, MEM_RELEASE);
            VirtualFree(b as *mut _, 0, MEM_RELEASE);
            VirtualFree(a as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn a_write_between_submission_ranges_is_still_seen_when_read() {
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 32 * PAGE;
        let at = unsafe { VirtualAlloc(std::ptr::null_mut(), SIZE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        let middle = at + SIZE / 2;
        unsafe { (middle as *mut u8).write_volatile(1) };
        ask_once(&[(at, at + PAGE), (at + SIZE - PAGE, at + SIZE)]);
        if once() {
            assert_eq!(asked(middle, middle + PAGE).is_some(), once_gap() >= SIZE / PAGE - 2);
        }
        let (_, dirty) = writes(middle, middle + PAGE, false).expect("write-watched memory");
        assert!(dirty.iter().any(|&(page, _)| page == middle / PAGE));
        ask_once_end();
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn ahead_contains_matches_linear_over_binary_threshold() {
        let raw: Vec<(usize, usize)> = (0..12).map(|i| (i * 10 + 1, i * 10 + 6)).collect();
        let ahead = merged(raw);
        assert!(ahead.len() > 8);
        for &(a, b) in &ahead {
            assert!(ahead_contains(&ahead, a, b));
            assert!(ahead_contains(&ahead, a + 1, b - 1));
            assert!(ahead_contains(&ahead, a, a));
            assert!(ahead_contains(&ahead, b, b));
            assert!(!ahead_contains(&ahead, a - 1, b));
            assert!(!ahead_contains(&ahead, a, b + 1));
            assert!(!ahead_contains(&ahead, b + 1, b + 1));
        }
        assert!(!ahead_contains(&ahead, 0, 0));
        assert!(!ahead_contains(&ahead, 1, 16));
    }

    #[test]
    fn an_asking_begun_first_is_made_and_more_is_asked_for() {
        let fresh = || {
            let p = unsafe {
                VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
            } as usize;
            assert_ne!(p, 0);
            p
        };
        let (p, q) = (fresh(), fresh());
        unsafe { ((p + PAGE) as *mut u8).write_volatile(1) };
        ask_first(vec![(p, p + 4 * PAGE)]).wait();
        assert!(journal().written.contains_key(&(p / PAGE + 1)), "the first asking did not note the page written");
        unsafe { ((q + 2 * PAGE) as *mut u8).write_volatile(1) };
        assert!(ask_more(&[(p, p + 4 * PAGE), (q, q + 4 * PAGE)]), "a range nobody held was not asked about");
        assert!(journal().written.contains_key(&(q / PAGE + 2)), "the asking for more did not note the page written");
        ask_once_end();
        ask_first(Vec::new()).wait();
        ask_once_end();
        unsafe {
            VirtualFree(p as *mut _, 0, MEM_RELEASE);
            VirtualFree(q as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn a_block_guarded_before_we_were_told_of_its_view_can_be_written() {
        let _one = crate::watch::one_view_test();
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use crate::memcalls::sys::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
        };
        let view = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK);
            CloseHandle(section);
            view
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        assert!(guard(at, at + 2 * BLOCK).is_some());
        assert!(!writable(at) && !writable(at + BLOCK));
        title_memory_remapped(at, 2 * BLOCK);
        assert!(writable(at) && writable(at + BLOCK));
        unsafe { ((at + 8) as *mut u8).write_volatile(1) };
        assert_eq!(
            guard(at, at + 2 * BLOCK),
            Some((at / PAGE..at / PAGE + 2).collect())
        );
        assert!(!writable(at));
        title_memory_unmapping(at, 2 * BLOCK);
        unsafe { UnmapViewOfFile(view) };
    }

    #[test]
    fn writes_in_partly_committed_view_blocks_are_reported() {
        let _one = crate::watch::one_view_test();
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use crate::memcalls::sys::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            SEC_RESERVE, UnmapViewOfFile,
        };

        const SIZE: usize = 3 * BLOCK;
        struct View(MEMORY_MAPPED_VIEW_ADDRESS);
        impl Drop for View {
            fn drop(&mut self) {
                title_memory_unmapping(self.0.Value as usize, SIZE);
                unsafe { UnmapViewOfFile(self.0) };
            }
        }
        let view = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                SIZE as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE);
            CloseHandle(section);
            assert!(!view.Value.is_null());
            View(view)
        };
        let start = view.0.Value as usize;
        let commit = |at: usize, len| {
            let committed = unsafe { VirtualAlloc(at as _, len, MEM_COMMIT, PAGE_READWRITE) };
            assert_eq!(committed as usize, at);
        };
        let early = start + BLOCK + 3 * KERNEL_PAGE;
        let late = start + 2 * BLOCK + 3 * KERNEL_PAGE;
        commit(start, BLOCK);
        commit(early, KERNEL_PAGE);
        let refresh = || guard(start, start + SIZE).unwrap();
        assert_eq!(refresh(), [start / PAGE, early / PAGE, late / PAGE]);
        assert!(!refresh().contains(&(late / PAGE)));

        commit(late, KERNEL_PAGE);
        for at in [early, late] {
            assert!(writable(at));
            unsafe { (at as *mut u8).write_volatile(1) };
        }
        assert_eq!(refresh(), [early / PAGE, late / PAGE]);
    }

    #[test]
    fn guarded_view_memory_asked_unguarded_asks_no_kernel() {
        let _one = crate::watch::one_view_test();
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use crate::memcalls::sys::{CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile};

        const SIZE: usize = 2 * BLOCK;
        struct View(MEMORY_MAPPED_VIEW_ADDRESS);
        impl Drop for View {
            fn drop(&mut self) {
                title_memory_unmapping(self.0.Value as usize, SIZE);
                unsafe { UnmapViewOfFile(self.0) };
            }
        }
        let view = unsafe {
            let section = CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, SIZE as u32, std::ptr::null());
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE);
            CloseHandle(section);
            assert!(!view.Value.is_null());
            View(view)
        };
        let start = view.0.Value as usize;
        assert!(writes(start, start + SIZE, true).is_some());
        assert!(guarded(start, start + SIZE));
        #[cfg(feature = "diagnostics")]
        let refused = ASKS[10].load(std::sync::atomic::Ordering::Relaxed);
        assert!(writes(start, start + SIZE, false).is_none(), "not write-watched");
        #[cfg(feature = "diagnostics")]
        assert_eq!(ASKS[10].load(std::sync::atomic::Ordering::Relaxed), refused, "no refused kernel asking");
        assert!(writes(start, start + SIZE, true).is_some(), "guarded, as before");
    }

    #[test]
    fn a_range_that_begins_in_an_unmapped_block_is_guarded() {
        let _one = crate::watch::one_view_test();
        use crate::memcalls::sys::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
            MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile2,
            VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let (p, section) = unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                3 * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (3 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            (p, section)
        };
        let map = |block: usize| {
            let view = unsafe {
                VirtualFree(
                    (p + block * BLOCK) as *mut _,
                    BLOCK,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                );
                MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    (p + block * BLOCK) as *const _,
                    (block * BLOCK) as u64,
                    BLOCK,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            assert_eq!(view.Value as usize, p + block * BLOCK);
            view
        };
        let pages = |block: usize| (p + block * BLOCK) / PAGE..(p + (block + 1) * BLOCK) / PAGE;
        let all: Vec<usize> = (0..3).flat_map(pages).collect();
        assert!(is_view(p, p + 3 * BLOCK));
        let middle = map(1);
        title_memory_remapped(p + BLOCK, BLOCK);
        assert!(is_view(p, p + 3 * BLOCK));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(all));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()), "nothing written since");
        unsafe { ((p + BLOCK + 8) as *mut u8).write_volatile(1) };
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(1).collect()));
        let first = map(0);
        title_memory_remapped(p, BLOCK);
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(0).collect()));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()));
        let mut local = [0u8; 16];
        let at = local.as_mut_ptr() as usize;
        assert!(!is_view(at, at + local.len()));
        title_memory_unmapping(p, 3 * BLOCK);
        unsafe {
            UnmapViewOfFile2(GetCurrentProcess(), first, MEM_PRESERVE_PLACEHOLDER);
            UnmapViewOfFile2(GetCurrentProcess(), middle, MEM_PRESERVE_PLACEHOLDER);
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    #[test]
    fn unmapped_blocks_are_reported_once_until_mapped() {
        let _one = crate::watch::one_view_test();
        use crate::memcalls::sys::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
            MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile2,
            VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let (p, section) = unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                3 * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            (p, section)
        };
        let map = |block: usize| {
            let view = unsafe {
                VirtualFree(
                    (p + block * BLOCK) as *mut _,
                    BLOCK,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                );
                MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    (p + block * BLOCK) as *const _,
                    (block * BLOCK) as u64,
                    BLOCK,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            assert_eq!(view.Value as usize, p + block * BLOCK);
            view
        };
        let first = map(0);
        let pages = |block: usize| (p + block * BLOCK) / PAGE..(p + (block + 1) * BLOCK) / PAGE;
        let all: Vec<usize> = (0..3).flat_map(pages).collect();
        assert_eq!(guard(p, p + 3 * BLOCK), Some(all));
        assert_eq!(
            guard(p, p + 3 * BLOCK),
            Some(Vec::new()),
            "nothing written since"
        );
        let second = map(1);
        title_memory_remapped(p + BLOCK, BLOCK);
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(1).collect()));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()));
        title_memory_unmapping(p, 3 * BLOCK);
        unsafe {
            UnmapViewOfFile2(GetCurrentProcess(), first, MEM_PRESERVE_PLACEHOLDER);
            UnmapViewOfFile2(GetCurrentProcess(), second, MEM_PRESERVE_PLACEHOLDER);
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    fn two_views(bytes: usize) -> (usize, usize, usize) {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use crate::memcalls::sys::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile,
        };
        unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                bytes as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let one = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
            let two = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
            assert_ne!(one, 0);
            assert_ne!(two, 0);
            crate::inplace::title_memory_view(one, bytes, section as usize, 0);
            crate::inplace::title_memory_view(two, bytes, section as usize, 0);
            (section as usize, one, two)
        }
    }

    fn drop_views(section: usize, views: &[usize], bytes: usize) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use crate::memcalls::sys::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        for &view in views {
            title_memory_remapped(view, bytes);
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view as *mut _,
                })
            };
        }
        unsafe { CloseHandle(section as *mut std::ffi::c_void) };
    }

    #[test]
    fn a_write_through_another_view_is_reported_at_the_guarded_one() {
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        unsafe { ((other + BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        drop_views(section, &[guarded, other], SIZE);
    }

    #[test]
    fn a_view_mapped_beside_a_guarded_one_makes_it_check_again() {
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        title_memory_remapped(other, SIZE);
        crate::inplace::title_memory_view(other, SIZE, section, 0);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        drop_views(section, &[guarded, other], SIZE);
    }

    use super::test_books::{IN_BOOKS, books};

    #[test]
    fn a_view_in_the_books_alone_is_guarded_there() {
        let _one = crate::watch::one_view_test();
        use crate::memcalls::sys::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS,
            MapViewOfFile, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const SIZE: usize = 2 * BLOCK;
        books();
        let (soft, section, real) = unsafe {
            let soft = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                SIZE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(soft, 0);
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, SIZE as u32, std::ptr::null());
            assert!(!section.is_null());
            let real = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE).Value as usize;
            assert_ne!(real, 0);
            (soft, section, real)
        };
        IN_BOOKS.lock().unwrap().push((soft, SIZE, 0));
        title_memory_remapped(soft, SIZE);
        crate::inplace::title_memory_view(soft, SIZE, section as usize, 0);
        title_memory_remapped(real, SIZE);
        crate::inplace::title_memory_view(real, SIZE, section as usize, 0);
        let blocks = |at: usize| vec![at / BLOCK, at / BLOCK + 1];
        let block = |at: usize, k: usize| vec![at / BLOCK + k];
        let none = Some(Vec::new());
        assert_eq!(guard(soft, soft + SIZE), Some(blocks(soft)));
        assert_eq!(guard(soft, soft + SIZE), none);
        assert!(guards().absent.range(soft / BLOCK..soft / BLOCK + 2).next().is_none(), "there, as far as the title goes");
        assert_eq!(guard(real, real + SIZE), Some(blocks(real)));
        assert_eq!(guard(real, real + SIZE), none);
        assert_eq!(guard(soft, soft + SIZE), none);
        assert!(!writable(real));
        unsafe { ((real + BLOCK + 8) as *mut u8).write_volatile(1) };
        assert_eq!(guard(soft, soft + SIZE), Some(block(soft, 1)));
        assert_eq!(guard(real, real + SIZE), Some(block(real, 1)));
        assert_eq!(guard(soft, soft + SIZE), none);
        assert_eq!(guard(real, real + SIZE), none);
        writing(soft, BLOCK);
        assert_eq!(guard(real, real + SIZE), Some(block(real, 0)));
        assert_eq!(guard(soft, soft + SIZE), Some(block(soft, 0)));
        assert_eq!(guard(real, real + SIZE), none);
        assert_eq!(guard(soft, soft + SIZE), none);
        let view = unsafe {
            MapViewOfFile3(section, GetCurrentProcess(), soft as *const _, 0, SIZE, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, std::ptr::null_mut(), 0)
        };
        assert_eq!(view.Value as usize, soft);
        IN_BOOKS.lock().unwrap().retain(|view| view.0 != soft);
        title_memory_made_real(soft, SIZE);
        assert!(writable(soft));
        assert_eq!(guard(real, real + SIZE), Some(blocks(real)));
        assert_eq!(guard(soft, soft + SIZE), Some(blocks(soft)));
        assert_eq!(guard(real, real + SIZE), none);
        assert!(!writable(soft));
        unsafe { ((soft + 8) as *mut u8).write_volatile(2) };
        assert_eq!(guard(real, real + SIZE), Some(block(real, 0)));
        assert_eq!(guard(soft, soft + SIZE), Some(block(soft, 0)));
        assert_eq!(unsafe { ((real + 8) as *const u8).read_volatile() }, 2);
        for at in [soft, real] {
            title_memory_remapped(at, SIZE);
            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut _ }) };
        }
        unsafe { windows_sys::Win32::Foundation::CloseHandle(section) };
    }

    #[test]
    fn a_write_told_at_one_view_is_reported_at_the_others() {
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        writing(other + BLOCK, BLOCK);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        writing(other + BLOCK / 2, BLOCK);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        drop_views(section, &[guarded, other], SIZE);
    }

    #[test]
    fn a_write_is_reported_at_every_checked_view() {
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let pages = |view: usize, block: usize| (view + block * BLOCK) / PAGE;
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 0), pages(one, 1)]));
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 0), pages(two, 1)]), "the second view's first check");
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()), "nothing written yet");
        assert_eq!(guard(two, two + SIZE), Some(Vec::new()), "nothing written yet");
        unsafe { ((two + BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 1)]));
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 1)]), "written through this view, checked second");
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 0)]));
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 0)]), "written through this view, checked second");
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        assert_eq!(guard(two, two + SIZE), Some(Vec::new()));
        drop_views(section, &[one, two], SIZE);
    }

    #[test]
    fn a_write_opens_the_view_it_goes_through() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        let page = |view: usize| view / PAGE;
        for view in [one, two] {
            assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
        }
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert!(writable(two) && !writable(one));
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert!(writable(two) && writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]), "not clean, though never opened");
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert!(!writable(one));
        writing(one, 8);
        assert!(writable(one));
        drop_views(section, &[one, two], BLOCK);
    }

    #[test]
    fn a_block_just_written_rests() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        let page = one / PAGE;
        let rests = |rests: bool| REST_IN_TEST.set(std::time::Duration::from_secs(if rests { 3600 } else { 0 }));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        rests(true);
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()), "nothing written: as it was");
        unsafe { ((two + 8) as *mut u8).write(1) };
        for _ in 0..3 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
            assert!(writable(two), "no fault for the next write");
            assert!(writes(two, two + BLOCK, true).is_some() && !published(two, two + BLOCK) && !published(one, one + BLOCK));
            unsafe { ((two + 8) as *mut u8).write(1) };
        }
        rests(false);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    #[test]
    fn a_block_written_again_and_again_rests_longer() {
        let _one = crate::watch::one_view_test();
        const KEEP: std::time::Duration = std::time::Duration::from_millis(300);
        let (section, one, two) = two_views(BLOCK);
        let page = |view: usize| view / PAGE;
        HOT_IN_TEST.set(KEEP);
        for view in [one, two, one, two] {
            assert!(writes(view, view + BLOCK, true).is_some());
        }
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        guards().opened.remove(&(two / BLOCK));
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert!(!writable(two));
        unsafe { ((two + 8) as *mut u8).write(2) };
        for _ in 0..3 {
            assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
            assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]), "the other view is not clean while it rests");
            assert!(writable(two) && !writable(one), "no fault for the next write");
            unsafe { ((two + 8) as *mut u8).write(3) };
        }
        std::thread::sleep(KEEP + std::time::Duration::from_millis(50));
        HOT_IN_TEST.set(std::time::Duration::ZERO);
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    #[test]
    fn a_block_written_frame_after_frame_is_kept_open() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        let page = |view: usize| view / PAGE;
        STREAK_IN_TEST.set(Some((3, 4)));
        let mut frame = 1_000_000;
        FRAME_IN_TEST.set(Some(frame));
        for view in [one, two, one, two] {
            assert!(writes(view, view + BLOCK, true).is_some());
        }
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        guards().opened.remove(&(two / BLOCK));
        guards().streak.remove(&(two / BLOCK));
        let write = |n: u8| unsafe { ((two + 8) as *mut u8).write(n) };
        for _ in 0..2 {
            write(1);
            assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
            assert!(!writable(two));
            frame += 1;
            FRAME_IN_TEST.set(Some(frame));
        }
        write(2);
        let until = frame + 4;
        while frame < until {
            assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]), "frame {frame}");
            assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]), "the other view is not clean while it is kept");
            assert!(writable(two) && !writable(one), "no fault for the next write");
            write(3);
            frame += 1;
            FRAME_IN_TEST.set(Some(frame));
        }
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        write(4);
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert!(writable(two));
        frame += 100;
        FRAME_IN_TEST.set(Some(frame));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert!(!writable(two));
        write(5);
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert!(!writable(two), "one fault after a pause: guarded again");
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        STREAK_IN_TEST.set(None);
        FRAME_IN_TEST.set(None);
        drop_views(section, &[one, two], BLOCK);
    }

    #[test]
    fn other_views_side_by_side_are_guarded_in_one_call() {
        use crate::memcalls::{Fix, fixed};
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 3 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |at: usize, block: usize| (at + block * BLOCK) / PAGE;
        MERGE_IN_TEST.set(true);
        let (runs, blocks) = (fixed(Fix::GuardMergedRuns), fixed(Fix::GuardMergedBlocks));
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(guarded, 0), pages(guarded, 1), pages(guarded, 2)]));
        assert!(fixed(Fix::GuardMergedRuns) > runs && fixed(Fix::GuardMergedBlocks) >= blocks + 3, "one call for the three");
        for k in 0..3 {
            assert!(!writable(other + k * BLOCK), "block {k} of the other view");
            assert!(guards().protected.contains(other / BLOCK + k));
        }
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        unsafe { ((other + 2 * BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(guarded, 2)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        MERGE_IN_TEST.set(false);
        drop_views(section, &[guarded, other], SIZE);
    }

    #[test]
    fn a_run_over_two_views_is_guarded_a_view_at_a_time() {
        use crate::memcalls::sys::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS,
            MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile, VirtualAlloc2,
        };
        use crate::memcalls::{Fix, fixed};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let _one = crate::watch::one_view_test();
        const HALF: usize = 2 * BLOCK;
        let (section, at) = unsafe {
            let at = VirtualAlloc2(GetCurrentProcess(), std::ptr::null(), 2 * HALF, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, std::ptr::null_mut(), 0)
                as usize;
            assert_ne!(at, 0);
            assert_ne!(VirtualFree(at as *mut _, HALF, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER), 0);
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (2 * HALF) as u32, std::ptr::null());
            assert!(!section.is_null());
            for (k, offset) in [(0, 0u64), (1, HALF as u64)] {
                let view = MapViewOfFile3(section, GetCurrentProcess(), (at + k * HALF) as *const _, offset, HALF, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, std::ptr::null_mut(), 0);
                assert_eq!(view.Value as usize, at + k * HALF);
            }
            (section, at)
        };
        for k in 0..2 {
            title_memory_remapped(at + k * HALF, HALF);
            crate::inplace::title_memory_view(at + k * HALF, HALF, section as usize, (k * HALF) as u64);
        }
        assert_eq!(view_pieces(at / BLOCK, at / BLOCK + 4), [(at / BLOCK, at / BLOCK + 2, true), (at / BLOCK + 2, at / BLOCK + 4, true)]);
        MERGE_IN_TEST.set(true);
        let (cut, pieces) = (fixed(Fix::GuardRunsCut), fixed(Fix::GuardRunsCutPieces));
        let pages: Vec<usize> = (0..4).map(|k| (at + k * BLOCK) / PAGE).collect();
        assert_eq!(guard(at, at + 2 * HALF), Some(pages.clone()));
        assert!(fixed(Fix::GuardRunsCut) > cut && fixed(Fix::GuardRunsCutPieces) >= pieces + 2);
        for k in 0..4 {
            assert!(!writable(at + k * BLOCK), "block {k}");
        }
        assert_eq!(guard(at, at + 2 * HALF), Some(Vec::new()));
        unsafe { ((at + 3 * BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(at, at + 2 * HALF), Some(vec![pages[3]]));
        MERGE_IN_TEST.set(false);
        for k in 0..2 {
            title_memory_remapped(at + k * HALF, HALF);
            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: (at + k * HALF) as *mut _ }) };
        }
        unsafe { windows_sys::Win32::Foundation::CloseHandle(section) };
    }

    #[test]
    fn a_fault_opens_the_blocks_written_with_it_last_time() {
        use crate::memcalls::sys::{CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile};
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 4 * BLOCK;
        let (section, view) = unsafe {
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, SIZE as u32, std::ptr::null());
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE).Value as usize;
            assert_ne!(view, 0);
            (section, view)
        };
        crate::inplace::title_memory_view(view, SIZE, section as usize, 0);
        let first = view / BLOCK;
        let page = |k: usize| (view + k * BLOCK) / PAGE;
        let write = |k: usize| unsafe { ((view + k * BLOCK + 8) as *mut u8).write(k as u8) };
        let take = || {
            let written = guard(view, view + SIZE);
            publish_range(first, first + 4);
            written
        };
        UNLOCKED_IN_TEST.set(true);
        WIDEN_IN_TEST.set(3);
        let mut frame = 2_000_001;
        FRAME_IN_TEST.set(Some(frame));
        assert_eq!(take(), Some((0..4).map(page).collect()));
        assert_eq!(take(), Some(Vec::new()));
        write(0);
        write(1);
        assert_eq!(take(), Some(vec![page(0), page(1)]));
        assert!(!writable(view) && !writable(view + BLOCK));
        frame += 1;
        FRAME_IN_TEST.set(Some(frame));
        write(0);
        assert!(writable(view + BLOCK), "opened with block 0");
        assert!(!writable(view + 2 * BLOCK), "not written with it");
        write(1);
        assert_eq!(take(), Some(vec![page(0), page(1)]));
        assert!(!writable(view) && !writable(view + BLOCK));
        frame = (frame / 8 + 1) * 8;
        FRAME_IN_TEST.set(Some(frame));
        write(0);
        assert!(!writable(view + BLOCK), "not widened in a frame that looks again");
        assert_eq!(take(), Some(vec![page(0)]));
        UNLOCKED_IN_TEST.set(false);
        WIDEN_IN_TEST.set(0);
        FRAME_IN_TEST.set(None);
        title_memory_remapped(view, SIZE);
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ });
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    #[test]
    fn what_the_title_puts_in_beside_a_guard_is_told() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        crate::title_memory_section(section, BLOCK as u64, true);
        let page = |view: usize| view / PAGE;
        for view in [one, two] {
            assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
        }
        assert!(writes(one, one + BLOCK, true).is_some() && writes(two, two + BLOCK, true).is_some());
        put_count(one / BLOCK).store(0, std::sync::atomic::Ordering::Relaxed);
        let put = |byte: u8| loop {
            let done = put_beside(one / BLOCK, 1, |delta| unsafe { ((one + 100).wrapping_add(delta) as *mut u8).write(byte) });
            if done != Beside::Cannot {
                return done;
            }
        };
        for round in 1..4 {
            assert_eq!(put(round), Beside::Done);
            assert_eq!(unsafe { ((two + 100) as *const u8).read_volatile() }, round);
            assert!(!writable(one) && !writable(two) && !published(one, one + BLOCK) && !published(two, two + BLOCK));
            for view in [two, one] {
                assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
                assert_eq!(guard(view, view + BLOCK), Some(Vec::new()));
            }
        }
        for _ in 0..crate::titlewrite::MOST {
            assert_eq!(put(9), Beside::Done);
        }
        assert_eq!(put(9), Beside::Full);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(put(9), Beside::Done);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(put_beside(one / BLOCK, 1, |_| panic!("it is not guarded")), Beside::Cannot);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
        crate::title_memory_section_gone(section);
    }

    #[test]
    fn stores_and_copies_of_the_title_leave_the_guard() {
        let _one = crate::watch::one_view_test();
        use std::sync::atomic::{AtomicU32, Ordering};
        unsafe extern "system-unwind" fn real(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
            unsafe { std::ptr::copy(from, to, n) };
            to
        }
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        crate::title_memory_section(section, SIZE as u64, true);
        let pages = |view: usize| vec![view / PAGE, view / PAGE + 1];
        assert_eq!(guard(one, one + SIZE), Some(pages(one)));
        assert_eq!(guard(two, two + SIZE), Some(pages(two)));
        let copy = crate::titlewrite::import("memcpy", real as *const () as usize);
        crate::titlewrite::ON_IN_TEST.set(true);
        let copy = if copy == real as *const () as usize {
            crate::titlewrite::copy_for_test(real as *const () as usize)
        } else {
            copy
        };
        let copy: unsafe extern "system-unwind" fn(*mut u8, *const u8, usize) -> *mut u8 = unsafe { std::mem::transmute(copy) };
        let mut kept = 0;
        let quiet = || {
            while title_memory_reading_now().is_none() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        for round in 1..200u32 {
            quiet();
            unsafe { ((one + 64) as *mut u32).write_volatile(round) };
            let was = unsafe { AtomicU32::from_ptr((two + 64) as *mut u32) }.fetch_sub(1, Ordering::SeqCst);
            assert_eq!((was, unsafe { ((one + 64) as *const u32).read_volatile() }), (round, round - 1));
            let bytes = vec![round as u8; 3000 + round as usize];
            assert_eq!(unsafe { copy((one + BLOCK - 1000) as *mut u8, bytes.as_ptr(), bytes.len()) } as usize, one + BLOCK - 1000);
            let there = unsafe { std::slice::from_raw_parts((two + BLOCK - 1000) as *const u8, bytes.len()) };
            assert!(there == bytes && unsafe { ((two + BLOCK + 2000 + round as usize) as *const u8).read_volatile() } != round as u8);
            kept += usize::from(!writable(one) && !writable(two));
            for view in [one, two] {
                assert_eq!(guard(view, view + SIZE), Some(pages(view)), "round {round}");
                assert_eq!(guard(view, view + SIZE), Some(Vec::new()), "round {round}");
            }
        }
        assert!(kept > 10, "the guard stayed {kept} times: {:?}", crate::titlewrite::DONE);
        for k in 0..10 {
            unsafe { ((one + 64) as *mut u32).write_volatile(198) };
            let same = unsafe { std::slice::from_raw_parts((one + BLOCK - 900) as *const u8, 1500) }.to_vec();
            unsafe { copy((one + BLOCK - 900) as *mut u8, same.as_ptr(), same.len()) };
            assert!(!writable(one) && !writable(two), "{k}");
        }
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        quiet();
        for k in 0..20 {
            unsafe { ((one + 128 + k * 4) as *mut u32).write_volatile(7) };
        }
        assert!(writable(one));
        crate::titlewrite::ON_IN_TEST.set(false);
        drop_views(section, &[one, two], SIZE);
        crate::title_memory_section_gone(section);
    }

    #[test]
    fn memory_its_owner_tells_of_is_answered_without_the_kernel() {
        let start = 0x7e00_0000_0000usize;
        let len = 4 * PAGE;
        assert!(own(start, len));
        let (first, pages) = writes(start, start + len, false).expect("answered from the journal");
        assert!(pages.is_empty());
        assert!(asked(start + PAGE, start + 2 * PAGE).is_some());
        let at_first = [first; 4].map(std::sync::atomic::AtomicU64::new);
        assert!(nothing_new_single(start, start + len, start / PAGE, &at_first, 0));

        owner_wrote(start + PAGE + 0x1100, 0x1000);
        let (second, pages) = writes(start, start + len, false).expect("answered from the journal");
        assert_eq!(pages.len(), 1);
        let (page, write) = pages[0];
        assert_eq!(page, start / PAGE + 1);
        assert!(first < write && write < second);
        assert_eq!(parts_written(&[(page, first)]), [0b110]);
        assert!(!nothing_new_single(start, start + len, start / PAGE, &at_first, 0));
        let at_second = [second; 4].map(std::sync::atomic::AtomicU64::new);
        assert!(nothing_new_single(start, start + len, start / PAGE, &at_second, 0));

        owner_wrote(start + 3 * PAGE - 4, 8);
        let (_, pages) = writes(start, start + len, false).expect("answered from the journal");
        assert_eq!(pages.iter().map(|p| p.0 - start / PAGE).collect::<Vec<_>>(), [1, 2, 3]);
        assert!(!owned(start / PAGE + 3, start / PAGE + 5));

        disown(start);
        assert!(!owned(start / PAGE, start / PAGE + 1));
    }

    #[test]
    fn what_is_taken_again_is_what_was_written() {
        let _one = crate::watch::one_view_test();
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        let write = |at: usize| {
            unsafe { ((p + at) as *mut u8).write_volatile(1) }
        };
        let tracked = track(p, 4 * PAGE, false).expect("watched");
        (0..4).for_each(|page| write(page * PAGE + 5));
        assert_eq!(tracked.take(p, p + 4 * PAGE), [(p, p + 4 * PAGE)], "never taken");
        assert!(tracked.take(p, p + 4 * PAGE).is_empty());
        write(PAGE + 5000);
        write(PAGE + 8192);
        write(PAGE + 65535);
        write(2 * PAGE);
        assert_eq!(
            tracked.take(p, p + 4 * PAGE),
            [(p + PAGE + 4096, p + PAGE + 3 * 4096), (p + 2 * PAGE - 4096, p + 2 * PAGE + 4096)]
        );
        write(2 * PAGE + 70);
        assert!(writes(p, p + 4 * PAGE, false).is_some());
        write(2 * PAGE + 9000);
        assert_eq!(tracked.take(p, p + 4 * PAGE), [(p + 2 * PAGE, p + 2 * PAGE + 4096), (p + 2 * PAGE + 8192, p + 2 * PAGE + 12288)]);
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn landed_pages_are_known_by_their_frame() {
        static LANDED: Landed = Landed([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Landed::PIECES]);
        let landed = &LANDED;
        for page in [0, 5, Landed::PAGES - 1, Landed::PAGES, 7 * Landed::PAGES + 3] {
            assert!(!landed.since(page, 0, 100));
            landed.note(page, 100);
            assert!(landed.since(page, 100, 100) && landed.since(page, 0, 100) && landed.since(page, 90, 110));
            assert!(!landed.since(page, 101, 110));
            landed.note(page, 0x1_0000_0005);
            assert!(landed.since(page, 0x1_0000_0000, 0x1_0000_0007) && !landed.since(page, 0x1_0000_0006, 0x1_0000_0007));
            assert!(!landed.since(page + 1, 0, 0x1_0000_0007));
        }
        landed.note(usize::MAX / 4096, 1);
        assert!(!landed.since(usize::MAX / 4096, 0, 1));
    }

    #[test]
    fn blocks_are_a_set() {
        let (mut set, mut other) = (Blocks::new(), BTreeSet::new());
        let mut seed = 1u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for round in 0..40_000 {
            let block = [0, 63, Blocks::IN_PIECE, 3 * Blocks::IN_PIECE - 70][next(4)] + next(140);
            if next(3) == 0 {
                assert_eq!(set.remove(block), other.remove(&block));
            } else {
                assert_eq!(set.insert(block), other.insert(block));
            }
            assert_eq!(set.contains(block), other.contains(&block));
            if round % 64 == 0 {
                let a = [0, 63, Blocks::IN_PIECE, 3 * Blocks::IN_PIECE - 70][next(4)] + next(140);
                let b = a + [next(10), next(300), 2 * Blocks::IN_PIECE + next(100)][next(3)];
                assert!(set.range(a..b).eq(other.range(a..b).copied()), "{a}..{b}");
                assert!(set.range(a..).eq(other.range(a..).copied()) && set.range(..).eq(other.iter().copied()));
                assert!(set.range(a..=b).eq(other.range(a..=b).copied()));
                assert_eq!(set.len(), other.len());
            }
        }
        assert_eq!(set.range(5..usize::MAX).next(), other.range(5..).next().copied());
    }

    #[test]
    fn bits_go_at_every_view() {
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let ask = |at: usize| writes(at, at + SIZE, true).expect("a view");
        for at in [one, two, one, two] {
            ask(at);
        }
        assert!(published(one, one + SIZE) && published(two, two + SIZE));
        let (before, _) = ask(two);
        unsafe { ((one + BLOCK + 8) as *mut u8).write(1) };
        assert!(published(one, one + BLOCK) && published(two, two + BLOCK), "the other block is as it was");
        assert!(!published(one + BLOCK, one + SIZE) && !published(two + BLOCK, two + SIZE));
        let told = |at: usize| ask(at).1.iter().find(|w| w.0 == (at + BLOCK) / PAGE).map_or(0, |w| w.1);
        assert!(told(two) > before && told(one) > before);
        drop_views(section, &[one, two], SIZE);
    }

    #[test]
    fn what_the_kernel_writes_through_is_not_guarded_for_another_view() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        let page = one / PAGE;
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        let writing = kernel_writing(two, 100);
        for _ in 0..3 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![page]), "the kernel may be writing it");
            assert!(writable(two));
        }
        assert!(!written_since_taken(one, 8), "by whom is not known");
        drop(writing);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert!(!writable(two));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        drop_views(section, &[one, two], BLOCK);
    }

    #[test]
    fn what_is_put_in_beside_the_guards_is_told_at_every_view() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        writes(two, two + BLOCK, true).expect("a view");
        let (before, _) = writes(two, two + BLOCK, true).expect("a view");
        assert!(published(two, two + BLOCK));
        landed_beside(&[one / 4096 + 3], &[(one + 3 * 4096, 16)]);
        let (_, told) = writes(two, two + BLOCK, true).expect("a view");
        assert!(told.iter().any(|w| w.0 == two / PAGE && w.1 > before), "{told:?} after {before}");
        assert!(landed_lately(two + 3 * 4096, 16, 1) && !landed_lately(two + 4 * 4096, 16, 1));
        drop_views(section, &[one, two], BLOCK);
    }

    #[test]
    fn a_view_being_split_leaves_its_pages_unguarded_elsewhere() {
        let _one = crate::watch::one_view_test();
        const SIZE: usize = 3 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let pages: Vec<usize> = (0..3).map(|k| one / PAGE + k).collect();
        assert_eq!(guard(one, one + SIZE), Some(pages.clone()));
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        let changing = title_memory_remapping();
        title_memory_splitting(two, SIZE);
        title_memory_unmapping(two, SIZE);
        for _ in 0..2 {
            assert_eq!(guard(one, one + SIZE), Some(pages.clone()), "written through the part that stays");
        }
        for k in [0, 2] {
            title_memory_remapped(two + k * BLOCK, BLOCK);
            crate::inplace::title_memory_view(two + k * BLOCK, BLOCK, section, (k * BLOCK) as u64);
        }
        drop(changing);
        assert_eq!(guard(one, one + SIZE), Some(pages));
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        assert!(!writable(two) && writable(two + BLOCK) && !writable(two + 2 * BLOCK));
        drop_views(section, &[one, two], SIZE);
    }

    #[test]
    fn a_page_of_many_views_is_guarded_one_view_at_a_time() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        let filler = one + (1 << 45);
        for n in 0..MANY_VIEWS {
            crate::inplace::title_memory_view(filler + n * BLOCK, BLOCK, section, 0);
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![one / PAGE]));
        assert!(writable(two), "another view of it is left alone");
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![one / PAGE]));
        title_memory_remapped(filler, MANY_VIEWS * BLOCK);
        drop_views(section, &[one, two], BLOCK);
    }

    #[test]
    fn ranges_past_the_address_space_end_do_not_overflow() {
        let _one = crate::watch::one_view_test();
        let top = usize::MAX - 16;
        writing(top, PAGE);
        title_memory_remapped(top, usize::MAX);
    }

    #[test]
    fn faults_that_take_no_lock_tell_the_same() {
        let _one = crate::watch::one_view_test();
        UNLOCKED_IN_TEST.set(true);
        a_write_through_another_view_is_reported_at_the_guarded_one();
        a_write_is_reported_at_every_checked_view();
        a_write_opens_the_view_it_goes_through();
        a_block_just_written_rests();
        what_the_title_puts_in_beside_a_guard_is_told();
        stores_and_copies_of_the_title_leave_the_guard();
        bits_go_at_every_view();
        a_page_of_many_views_is_guarded_one_view_at_a_time();
        UNLOCKED_IN_TEST.set(false);
    }

    #[test]
    fn a_fault_that_takes_no_lock_is_settled_by_the_next_holder() {
        let _one = crate::watch::one_view_test();
        let (section, one, two) = two_views(BLOCK);
        let block = |view: usize| view / BLOCK;
        for view in [one, two, one, two] {
            assert!(writes(view, view + BLOCK, true).is_some());
        }
        assert!(published(one, one + BLOCK) && published(two, two + BLOCK));
        UNLOCKED_IN_TEST.set(true);
        unsafe { ((two + 8) as *mut u8).write(1) };
        UNLOCKED_IN_TEST.set(false);
        assert!(writable(two) && !writable(one));
        assert!(!published(one, one + BLOCK) && !published(two, two + BLOCK));
        {
            let g = guards();
            assert!(!unsettled(block(one), block(one) + 1) && !unsettled(block(two), block(two) + 1));
            assert!(!g.protected.contains(block(two)) && !g.clean.contains(block(two)) && !g.clean.contains(block(one)));
            assert!(g.protected.contains(block(one)) && !PROTECTED.any(block(two), block(two) + 1));
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    #[test]
    fn a_late_fault_leaves_the_guard_taken_since() {
        let (section, one, two) = two_views(BLOCK);
        let block = |view: usize| view / BLOCK;
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        assert!(!writable(one) && !writable(two));
        {
            let g = guards();
            assert!(g.protected.contains(block(one)) && g.protected.contains(block(two)));
            assert!(g.clean.contains(block(one)) && g.clean.contains(block(two)));
        }
        assert!(PROTECTED.any(block(one), block(one) + 1) && PROTECTED.any(block(two), block(two) + 1));
        assert!(!OPENING.any(block(two), block(two) + 1) && !unsettled(block(two), block(two) + 1));

        assert!(!OPENING.swap_on(block(two)));
        TOLD.set(block(one));
        BESIDE.set(block(one));
        BESIDE.set(block(two));
        PUBLISHED.clear(block(one));
        PUBLISHED.clear(block(two));
        {
            let mut opened = OPENED.lock().unwrap();
            opened.push(Opened { block: block(two), at: std::time::Instant::now(), others: vec![block(one)], hot: None, took: false });
            TO_SETTLE.store(opened.len(), std::sync::atomic::Ordering::SeqCst);
        }
        assert!(unsettled(block(one), block(one) + 1));
        assert!(unsettled(block(two), block(two) + 1));
        assert!(!writable(two));
        {
            let g = guards();
            assert!(g.protected.contains(block(two)) && g.clean.contains(block(two)));
            assert!(g.protected.contains(block(one)) && g.clean.contains(block(one)));
            assert!(PROTECTED.any(block(two), block(two) + 1) && PROTECTED.any(block(one), block(one) + 1));
            assert!(!TOLD.any(block(one), block(one) + 1));
            assert!(!unsettled(block(one), block(one) + 1));
            assert!(!OPENING.any(block(two), block(two) + 1) && !unsettled(block(two), block(two) + 1));
        }
        assert!(!writable(one) && !writable(two), "the guard taken since is still there");

        UNLOCKED_IN_TEST.set(true);
        unsafe { ((two + 16) as *mut u8).write(2) };
        UNLOCKED_IN_TEST.set(false);
        assert!(writable(two));
        {
            let g = guards();
            assert!(!g.protected.contains(block(two)) && !PROTECTED.any(block(two), block(two) + 1));
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    #[test]
    fn an_unsettled_block_is_told_and_left_alone() {
        let _one = crate::watch::one_view_test();
        use std::sync::atomic::Ordering::SeqCst;
        let (section, one, two) = two_views(BLOCK);
        let block = |view: usize| view / BLOCK;
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        assert!(!OPENING.swap_on(block(two)));
        for view in [one, two] {
            BESIDE.set(block(view));
            PUBLISHED.clear(block(view));
        }
        TOLD.set(block(one));
        for _ in 0..2 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
            assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
            assert!(writes(one, one + BLOCK, true).is_some() && !published(one, one + BLOCK));
            assert!(writes(two, two + BLOCK, true).is_some() && !published(two, two + BLOCK));
            assert!(!writable(two) && !writable(one), "nothing changed");
        }
        assert!(!protect_alias(&mut guards(), block(two)), "being opened: no guard for another view");
        let mut old = 0;
        unsafe { crate::memcalls::sys::VirtualProtect(two as *const _, BLOCK, PAGE_READWRITE, &mut old) };
        {
            let mut opened = OPENED.lock().unwrap();
            opened.push(Opened { block: block(two), at: std::time::Instant::now(), others: vec![block(one)], hot: None, took: true });
            TO_SETTLE.store(opened.len(), SeqCst);
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert!(!unsettled(block(one), block(one) + 1) && !unsettled(block(two), block(two) + 1));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    #[test]
    fn faults_at_once_on_one_block_all_go_on() {
        let _one = crate::watch::one_view_test();
        const THREADS: usize = 8;
        const ROUNDS: usize = 100;
        let (section, one, two) = two_views(2 * BLOCK);
        let barrier = std::sync::Barrier::new(THREADS + 1);
        let mut missed = None;
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let barrier = &barrier;
                s.spawn(move || {
                    UNLOCKED_IN_TEST.set(t % 4 != 3);
                    for round in 0..ROUNDS {
                        barrier.wait();
                        let view = if (round + t) % 3 == 0 { two } else { one };
                        unsafe { ((view + round % 2 * BLOCK + t * 8) as *mut u64).write_volatile(round as u64) };
                        barrier.wait();
                    }
                });
            }
            let mut last = [[0u64; 2]; 2];
            for round in 0..ROUNDS {
                barrier.wait();
                barrier.wait();
                let k = round % 2;
                for (v, view) in [one, two].into_iter().enumerate() {
                    let (now, written) = writes(view, view + 2 * BLOCK, true).expect("a view");
                    let number = written.iter().find(|w| w.0 == view / PAGE + k).map_or(0, |w| w.1);
                    if number <= last[v][k] && missed.is_none() {
                        missed = Some(format!("round {round}, view {v}: {number} is not after {}", last[v][k]));
                    }
                    last[v] = [now; 2];
                }
            }
        });
        assert_eq!(missed, None);
        drop_views(section, &[one, two], 2 * BLOCK);
    }

    static RES_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn res_test_lock() -> std::sync::MutexGuard<'static, ()> {
        RES_TEST.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn res_runs_splits_reservations_and_respects_gap_and_max() {
        let pieces = [(0usize, 1usize, 7usize), (1, 2, 7), (100, 101, 8), (103, 104, 8), (200, 201, 9)];
        assert_eq!(res_runs(&pieces, 8), vec![(0, 2, 0, 2), (2, 4, 100, 104), (4, 5, 200, 201)]);
        assert_eq!(res_runs(&[(0, 1, 7), (1, 2, 8)], 8), vec![(0, 1, 0, 1), (1, 2, 1, 2)]);
        assert_eq!(res_runs(&[(0, 1, 7), (3, 4, 7)], 1), vec![(0, 1, 0, 1), (1, 2, 3, 4)]);
        assert_eq!(
            res_runs(&[(0, 1, 7), (1, AHEAD_MAX + 2, 7)], 8),
            vec![(0, 1, 0, 1), (1, 2, 1, AHEAD_MAX + 2)]
        );
    }

    #[test]
    fn ask_once_by_res_splits_reservations_without_refusals() {
        let _one = crate::watch::one_view_test();
        let _lock = res_test_lock();
        let ww = |n: usize| unsafe {
            VirtualAlloc(std::ptr::null(), n, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) as usize
        };
        let plain = |n: usize| unsafe {
            VirtualAlloc(std::ptr::null(), n, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) as usize
        };
        let (a, b, p) = (ww(PAGE), ww(PAGE), plain(PAGE));
        assert!(a != 0 && b != 0 && p != 0);
        title_memory_freed(a, 0);
        title_memory_freed(b, 0);
        title_memory_freed(p, 0);
        unsafe {
            ((a + 8) as *mut u8).write(1);
            ((b + 8) as *mut u8).write(1);
            ((p + 8) as *mut u8).write(1);
        }
        ask_once(&[(a, a + PAGE), (b, b + PAGE), (p, p + PAGE)]);
        let (now, ahead) = {
            let j = journal();
            (j.ahead_asked, j.ahead.clone())
        };
        assert!(ahead_contains(&ahead, a / PAGE, a / PAGE + 1));
        assert!(ahead_contains(&ahead, b / PAGE, b / PAGE + 1));
        assert!(!ahead_contains(&ahead, p / PAGE, p / PAGE + 1));
        {
            let j = journal();
            assert_eq!(j.written.get(&(a / PAGE)), Some(&now));
            assert_eq!(j.written.get(&(b / PAGE)), Some(&now));
            assert_eq!(j.written.get(&(p / PAGE)), None);
        }
        let tagged = res_clip_pieces(&[(a / PAGE, a / PAGE + 1), (b / PAGE, b / PAGE + 1), (p / PAGE, p / PAGE + 1)]);
        assert_eq!(tagged.len(), 2);
        assert_ne!(tagged[0].2, tagged[1].2);
        ask_once_end();
        title_memory_freed(a, 0);
        title_memory_freed(b, 0);
        title_memory_freed(p, 0);
        unsafe {
            VirtualFree(a as *mut _, 0, MEM_RELEASE);
            VirtualFree(b as *mut _, 0, MEM_RELEASE);
            VirtualFree(p as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn res_probe_preserves_dirty_pages_on_cold_reservation() {
        let _one = crate::watch::one_view_test();
        let _lock = res_test_lock();
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) as usize
        };
        assert_ne!(p, 0);
        title_memory_freed(p, 0);
        for off in [0usize, 3 * 4096, 7 * 4096, 15 * 4096] {
            unsafe { ((p + off) as *mut u8).write(0x5a) };
        }
        ask_once(&[(p, p + PAGE)]);
        let (now, parts) = {
            let j = journal();
            (j.ahead_asked, j.parts.get(&(p / PAGE)).copied())
        };
        let parts = parts.expect("the four parts of one page");
        for &i in &[0usize, 3, 7, 15] {
            assert_eq!(parts[i], now, "part {i}");
        }
        assert!(parts[1] < now);
        ask_once_end();
        title_memory_freed(p, 0);
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn res_cache_invalidates_on_freed_and_allocated() {
        let _one = crate::watch::one_view_test();
        let _lock = res_test_lock();
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) as usize
        };
        assert_ne!(p, 0);
        title_memory_freed(p, 0);
        let cached = |page: usize| {
            let cache = RES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            cache.range(..=page).next_back().is_some_and(|(_, s)| s.end > page)
        };
        let gen0 = RES_GEN.load(std::sync::atomic::Ordering::Acquire);
        let tagged = res_clip_pieces(&[(p / PAGE, p / PAGE + 1)]);
        assert_eq!(tagged.len(), 1);
        assert_ne!(tagged[0].2, 0);
        assert!(cached(p / PAGE));
        title_memory_freed(p, 0);
        assert!(!cached(p / PAGE));
        let gen1 = RES_GEN.load(std::sync::atomic::Ordering::Acquire);
        assert!(gen1 > gen0);
        let tagged = res_clip_pieces(&[(p / PAGE, p / PAGE + 1)]);
        assert_eq!(tagged.len(), 1);
        assert!(cached(p / PAGE));
        title_memory_allocated(p, PAGE);
        assert!(!cached(p / PAGE));
        assert!(RES_GEN.load(std::sync::atomic::Ordering::Acquire) > gen1);
        title_memory_freed(p, 0);
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

}

#[cfg(test)]
mod mapping_tests {
    use super::{title_memory_reading, title_memory_remapping};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    #[test]
    fn reads_in_place_and_remappings_wait_for_each_other() {
        let _one = crate::watch::one_view_test();
        let changed = Arc::new(AtomicBool::new(false));
        let reading = title_memory_reading();
        let (began, wait) = mpsc::channel();
        let change = {
            let changed = changed.clone();
            std::thread::spawn(move || {
                began.send(()).unwrap();
                let _changing = title_memory_remapping();
                changed.store(true, Ordering::SeqCst);
            })
        };
        wait.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!changed.load(Ordering::SeqCst), "the mapping changed under a read in place");
        drop(reading);
        change.join().unwrap();
        assert!(changed.load(Ordering::SeqCst));
        let read = Arc::new(AtomicBool::new(false));
        let changing = title_memory_remapping();
        let (began, wait) = mpsc::channel();
        let reader = {
            let read = read.clone();
            std::thread::spawn(move || {
                began.send(()).unwrap();
                let _reading = title_memory_reading();
                read.store(true, Ordering::SeqCst);
            })
        };
        wait.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!read.load(Ordering::SeqCst), "a read in place began during a change of mapping");
        drop(changing);
        reader.join().unwrap();
        assert!(read.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod many_askers_tests {
    use super::{PAGE, writes};
    use crate::memcalls::sys::*;

    #[test]
    fn no_write_is_lost_between_askers() {
        let _one = crate::watch::one_view_test();
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        const PAGES: usize = 48;
        const THREADS: usize = 8;
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert!(at != 0 && at.is_multiple_of(PAGE));
        std::thread::scope(|s| {
            for t in 0..THREADS {
                s.spawn(move || {
                    let mut last = [0u64; PAGES];
                    let mut seed = t as u64 * 7919 + 1;
                    let mut next = |n: usize| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (seed >> 33) as usize % n
                    };
                    for _ in 0..4000 {
                        let page = next(PAGES);
                        let from = page - next(page.min(12) + 1);
                        let to = page + 1 + next((PAGES - page).min(12));
                        unsafe { ((at + page * PAGE + t * 8) as *mut u64).write_volatile(1) };
                        let (now, written) = writes(at + from * PAGE, at + to * PAGE, false).expect("write-watched");
                        let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                        assert!(number > last[page], "page {page}: {number} is not after {}", last[page]);
                        for l in &mut last[from..to] {
                            *l = now;
                        }
                    }
                });
            }
        });
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn no_write_to_views_is_lost_between_askers() {
        let _one = crate::watch::one_view_test();
        writes_to_views_are_not_lost::<1>(0, 0);
    }

    #[test]
    fn no_write_to_resting_views_is_lost_between_askers() {
        let _one = crate::watch::one_view_test();
        writes_to_views_are_not_lost::<1>(50, 0);
        writes_to_views_are_not_lost::<3>(50, 0);
    }

    #[test]
    fn no_write_through_another_view_is_lost_between_askers() {
        let _one = crate::watch::one_view_test();
        writes_to_views_are_not_lost::<3>(0, 0);
    }

    #[test]
    fn no_write_is_lost_when_faults_take_no_lock() {
        let _one = crate::watch::one_view_test();
        const ALL: u32 = u32::MAX;
        const HALF: u32 = 0x5555_5555;
        writes_to_views_are_not_lost::<1>(0, ALL);
        writes_to_views_are_not_lost::<3>(0, ALL);
        writes_to_views_are_not_lost::<3>(0, HALF);
        writes_to_views_are_not_lost::<1>(50, HALF);
        writes_to_views_are_not_lost::<3>(50, ALL);
    }

    fn writes_to_views_are_not_lost<const VIEWS: usize>(rest: u64, unlocked: u32) {
        let rest = std::time::Duration::from_micros(rest);
        const PAGES: usize = 12;
        const THREADS: usize = 8;
        let (section, all): (usize, [usize; VIEWS]) = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (PAGES * PAGE) as u32,
                std::ptr::null(),
            );
            crate::title_memory_section(section as usize, (PAGES * PAGE) as u64, true);
            let all = std::array::from_fn(|_| {
                let at = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGES * PAGE).Value as usize;
                assert!(at != 0 && at.is_multiple_of(PAGE));
                super::title_memory_remapped(at, PAGES * PAGE);
                crate::title_memory_view(at, PAGES * PAGE, section as usize, 0);
                at
            });
            (section as usize, all)
        };
        let by_bits = std::sync::atomic::AtomicUsize::new(0);
        let past = std::sync::atomic::AtomicUsize::new(0);
        let title_beside = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            if VIEWS > 1 {
                s.spawn(move || {
                    super::REST_IN_TEST.set(rest);
                    super::UNLOCKED_IN_TEST.set(unlocked >> 31 != 0);
                    let mut last = [0u64; VIEWS];
                    for round in 0..300usize {
                        let (page, asked) = (round * 5 % PAGES, round % VIEWS);
                        let one = unsafe {
                            MapViewOfFile(section as _, FILE_MAP_WRITE, 0, (page * PAGE) as u32, PAGE).Value as usize
                        };
                        assert_ne!(one, 0);
                        super::title_memory_remapped(one, PAGE);
                        crate::title_memory_view(one, PAGE, section, (page * PAGE) as u64);
                        unsafe { ((one + THREADS * 8) as *mut u64).write_volatile(round as u64) };
                        let (now, written) =
                            writes(all[asked] + page * PAGE, all[asked] + (page + 1) * PAGE, true).expect("a view");
                        let number = written.first().map_or(0, |w| w.1);
                        assert!(number > last[asked], "page {page}, through a new view: {number} is not after {}", last[asked]);
                        last[asked] = now.max(last[asked]);
                        {
                            let _changing = super::title_memory_remapping();
                            super::title_memory_unmapping(one, PAGE);
                            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: one as *mut _ }) };
                        }
                        last = [last[asked]; VIEWS];
                    }
                });
            }
            for t in 0..THREADS {
                let (by_bits, past, title_beside) = (&by_bits, &past, &title_beside);
                s.spawn(move || {
                    super::REST_IN_TEST.set(rest);
                    super::UNLOCKED_IN_TEST.set(unlocked >> t & 1 != 0);
                    let mut last = [[0u64; PAGES]; VIEWS];
                    let mut seed = t as u64 * 7919 + 1;
                    let mut next = |n: usize| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (seed >> 33) as usize % n
                    };
                    for _ in 0..500 {
                        let page = next(PAGES);
                        let from = page - next(page.min(3) + 1);
                        let to = page + 1 + next((PAGES - page).min(3));
                        let (through, asked) = (all[next(VIEWS)], next(VIEWS));
                        #[allow(unused_assignments)]
                        let mut how = 0;
                        let (at, last) = (all[asked], &mut last[asked]);
                        if next(4) != 0 {
                            let word = through + page * PAGE + t * 8;
                            if next(3) == 0
                                && super::put_beside(word / PAGE, 1, |delta| unsafe {
                                    (word.wrapping_add(delta) as *mut u64).write_volatile(3);
                                }) == super::Beside::Done
                            {
                                title_beside.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let (now, written) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                                let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                                assert!(number > last[page], "page {page}, beside: {number} is not after {}", last[page]);
                                for l in &mut last[from..to] {
                                    *l = now;
                                }
                                continue;
                            }
                            let reading = (next(3) == 0).then(super::title_memory_reading);
                            how = usize::from(reading.is_some());
                            let beside = reading.as_ref().and_then(|_| crate::inplace::beside(word, 8));
                            if let Some(to) = beside {
                                unsafe { (to as *mut u64).write_volatile(2) };
                                super::landed_beside(&[word / 4096], &[(word, 8)]);
                                past.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                assert_eq!(unsafe { (word as *const u64).read_volatile() }, 2, "put elsewhere");
                            } else {
                                how += 2;
                                if next(4) == 0 {
                                    super::writing(word, 8);
                                    how += 4;
                                }
                                unsafe { (word as *mut u64).write_volatile(1) };
                            }
                        } else {
                            by_bits.fetch_add(
                                usize::from(super::published(at + from * PAGE, at + to * PAGE)),
                                std::sync::atomic::Ordering::Relaxed,
                            );
                            let (now, _) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                            for l in &mut last[from..to] {
                                *l = now;
                            }
                            continue;
                        }
                        let (now, written) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                        let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                        assert!(
                            number > last[page],
                            "{VIEWS} views, page {page}, through {:x} ({how}), asked at {:x}: {number} is not after {}",
                            through / PAGE + page,
                            at / PAGE + page,
                            last[page]
                        );
                        for l in &mut last[from..to] {
                            *l = now;
                        }
                    }
                });
            }
        });
        assert!(by_bits.into_inner() > 0, "the bits answered none");
        assert!(past.into_inner() > 0, "nothing was put past the guards");
        assert!(title_beside.into_inner() > 0, "nothing of the title's was put in beside the guards");
    }

    #[test]
    fn holes_are_known_until_the_runtime_tells() {
        let _one = crate::watch::one_view_test();
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const BLOCKS: usize = 8;
        let (at, section) = unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                BLOCKS * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (BLOCKS * PAGE) as u32, std::ptr::null());
            (at, section)
        };
        let map = |block: usize| unsafe {
            let to = at + block * PAGE;
            VirtualFree(to as *mut _, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
            let view = MapViewOfFile3(
                section,
                GetCurrentProcess(),
                to as *const _,
                (block * PAGE) as u64,
                PAGE,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            );
            assert_eq!(view.Value as usize, to);
            super::title_memory_remapped(to, PAGE);
        };
        map(1);
        map(5);
        assert!(super::placeholder(at / PAGE) && super::placeholder(at / PAGE + 7) && !super::placeholder(at / PAGE + 5));
        let end = at + BLOCKS * PAGE;
        let ask = |since: u64| -> (u64, Vec<usize>) {
            let (now, written) = writes(at, end, true).expect("a view");
            (now, written.into_iter().filter(|w| w.1 > since).map(|w| w.0 - at / PAGE).collect())
        };
        let (first, all) = ask(0);
        assert_eq!(all, (0..BLOCKS).collect::<Vec<_>>());
        assert!(super::published(at, end), "with its holes");
        unsafe { ((at + 5 * PAGE) as *mut u8).write_volatile(1) };
        assert!(!super::published(at, end));
        let (second, all) = ask(first);
        assert_eq!(all, [5]);
        map(2);
        assert!(!super::published(at, end));
        let (third, all) = ask(second);
        assert_eq!(all, [2]);
        unsafe { ((at + 2 * PAGE) as *mut u8).write_volatile(1) };
        let (fourth, all) = ask(third);
        assert_eq!(all, [2]);
        super::title_memory_unmapping(at + 5 * PAGE, PAGE);
        unsafe {
            let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: (at + 5 * PAGE) as *mut _ };
            UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER);
        }
        let (fifth, all) = ask(fourth);
        assert_eq!(all, [5]);
        assert!(super::published(at, end));
        super::title_memory_allocated(at, PAGE);
        assert!(!super::published(at, end));
        let (_, all) = ask(fifth);
        assert_eq!(all, []);
        let plain = unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert!(!super::placeholder(plain / PAGE));
        super::look_at_holes();
        assert!(!super::published(at, end), "block 0 stays asked about");
        assert!(super::published(at + PAGE, end), "the others are as they were");
        super::title_memory_unmapping(at, BLOCKS * PAGE);
    }

    #[test]
    fn no_mapping_is_lost_between_askers() {
        let _one = crate::watch::one_view_test();
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const BLOCKS: usize = 12;
        let (at, section) = unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                BLOCKS * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            for block in 0..BLOCKS - 1 {
                VirtualFree((at + block * PAGE) as *mut _, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
            }
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (BLOCKS * PAGE) as u32, std::ptr::null());
            (at, section as usize)
        };
        let end = at + BLOCKS * PAGE;
        let (stop, by_bits) = (AtomicBool::new(false), AtomicUsize::new(0));
        let number = |written: &[(usize, u64)], block: usize| written.iter().find(|w| w.0 == at / PAGE + block).map_or(0, |w| w.1);
        std::thread::scope(|s| {
            let mappers: Vec<_> = (0..4usize)
                .map(|t| {
                    let number = &number;
                    s.spawn(move || {
                        for round in 0..120 {
                            let block = t * 3 + round % 3;
                            let to = at + block * PAGE;
                            let (before, _) = writes(at, end, true).expect("a view");
                            unsafe {
                                let view = MapViewOfFile3(
                                    section as _,
                                    GetCurrentProcess(),
                                    to as *const _,
                                    (block * PAGE) as u64,
                                    PAGE,
                                    MEM_REPLACE_PLACEHOLDER,
                                    PAGE_READWRITE,
                                    std::ptr::null_mut(),
                                    0,
                                );
                                assert_eq!(view.Value as usize, to);
                                super::title_memory_remapped(to, PAGE);
                                (to as *mut u8).write_volatile(round as u8);
                            }
                            let (mapped, written) = writes(at, end, true).expect("a view");
                            assert!(number(&written, block) > before, "mapped and written: not told");
                            unsafe { ((to + 9) as *mut u8).write_volatile(round as u8) };
                            let (again, written) = writes(to, to + PAGE, true).expect("a view");
                            assert!(number(&written, block) > mapped, "written again: not told");
                            super::title_memory_unmapping(to, PAGE);
                            unsafe {
                                let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: to as *mut _ };
                                assert_ne!(UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER), 0);
                            }
                            let _ = again;
                        }
                    })
                })
                .collect();
            for t in 0..3usize {
                let (stop, by_bits) = (&stop, &by_bits);
                s.spawn(move || {
                    let mut k = t;
                    while !stop.load(Ordering::Relaxed) {
                        k = (k * 5 + 3) % 64;
                        let (from, to) = (at + k % 6 * PAGE, end - k / 8 % 5 * PAGE);
                        by_bits.fetch_add(usize::from(super::published(from, to)), Ordering::Relaxed);
                        assert!(writes(from, to, true).is_some());
                    }
                });
            }
            let failed = mappers.into_iter().map(|m| m.join()).filter(Result::is_err).count();
            stop.store(true, Ordering::Relaxed);
            assert_eq!(failed, 0);
        });
        assert!(by_bits.into_inner() > 0, "the bits answered none");
        writes(at, end, true).expect("a view");
        assert!(super::published(at, end));
        super::title_memory_unmapping(at, BLOCKS * PAGE);
    }

    #[test]
    fn bits_and_holes_with_faults_that_take_no_lock() {
        let _one = crate::watch::one_view_test();
        super::UNLOCKED_IN_TEST.set(true);
        bits_go_with_the_guard();
        holes_are_known_until_the_runtime_tells();
        super::UNLOCKED_IN_TEST.set(false);
    }

    #[test]
    fn bits_go_with_the_guard() {
        let _one = crate::watch::one_view_test();
        let at = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (2 * PAGE) as u32, std::ptr::null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * PAGE).Value as usize
        };
        let end = at + 2 * PAGE;
        let takes: [&dyn Fn(); 4] = [
            &|| super::title_memory_remapped(at, PAGE),
            &|| unsafe { ((at + 8) as *mut u8).write_volatile(1) },
            &|| super::writing(at, 1),
            &|| {
                super::title_memory_unmapping(at, PAGE);
                assert!(!super::published(at, end), "forgotten");
                super::title_memory_remapped(at, PAGE);
                let mut old = 0;
                unsafe { VirtualProtect(at as *const _, PAGE, PAGE_READWRITE, &mut old) };
            },
        ];
        for (i, take) in takes.iter().enumerate() {
            writes(at, end, true).expect("a view");
            assert!(super::published(at, end), "{i}");
            take();
            assert!(!super::published(at, end), "{i}");
            assert!(super::published(at + PAGE, end), "{i}: the other block");
        }
        super::title_memory_unmapping(at, 2 * PAGE);
    }

    #[test]
    fn bits_of_ranges() {
        static BITS: super::Bits = super::Bits::new();
        let blocks = [0usize, 1, 63, 64, 65, 127, 128, 200, 65535, 65536, 65537, 1 << 20, (1 << 31) - 1];
        for &b in &blocks {
            assert!(!BITS.all(b, b + 1));
            BITS.set(b);
            assert!(BITS.all(b, b + 1));
        }
        assert!(BITS.all(0, 2) && BITS.all(63, 66) && BITS.all(127, 129) && BITS.all(65535, 65538));
        assert!(!BITS.all(0, 3) && !BITS.all(62, 64) && !BITS.all(65534, 65536) && !BITS.all(5, 5));
        for b in 300..700 {
            BITS.set(b);
        }
        assert!(BITS.all(300, 700) && !BITS.all(299, 700) && !BITS.all(300, 701));
        BITS.clear(511);
        assert!(!BITS.all(300, 700) && BITS.all(300, 511) && BITS.all(512, 700));
        assert!(!BITS.all(1 << 40, (1 << 40) + 1), "outside the address space");
        BITS.clear_all(310, 400);
        assert!(!BITS.any(310, 400) && BITS.all(300, 310) && BITS.all(400, 511) && BITS.all(512, 700));
        BITS.clear_all(65535, 65536);
        assert!(!BITS.any(65535, 65536) && BITS.all(65536, 65538));
        BITS.clear_all(0, usize::MAX);
        assert!(!BITS.any(0, 1 << 31));
        assert!(!BITS.swap_on(70) && BITS.swap_on(70) && BITS.all(70, 71));
    }
}

#[cfg(test)]
mod ask_holds {
    use super::{
        Askings, PAGE, ask_ahead, ask_ahead_done, ask_once, ask_once_end, asked, is_kept, merged, one_view_test,
        overlaps,
    };
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::time::Duration;

    #[test]
    fn asking_kept_fast_path_guards_ask_ahead_and_done() {
        use crate::memcalls::sys::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x0020_0000;
        let _one = one_view_test();
        let alloc = || {
            let p = unsafe {
                VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
            } as usize;
            assert_ne!(p, 0);
            p
        };
        let (p, q) = (alloc(), alloc());
        ask_once_end();
        assert!(!is_kept());

        ask_once(&[(p, p + 2 * PAGE)]);
        assert!(is_kept());
        assert!(asked(p, p + 2 * PAGE).is_some());

        ask_ahead(&[(q, q + PAGE), (q + PAGE, q + 2 * PAGE)]);
        assert!(asked(q, q + 2 * PAGE).is_none(), "ask_ahead overwrote kept asking");
        assert!(asked(p, p + 2 * PAGE).is_some(), "ask_ahead disturbed kept asking");

        ask_ahead_done();
        assert!(is_kept(), "ask_ahead_done cleared kept flag");
        assert!(asked(p, p + 2 * PAGE).is_some(), "ask_ahead_done cleared kept ranges");

        ask_once_end();
        assert!(!is_kept());
        assert!(asked(p, p + 2 * PAGE).is_none());

        ask_ahead(&[(q, q + PAGE), (q + PAGE, q + 2 * PAGE)]);
        assert!(!is_kept());
        assert!(asked(q, q + 2 * PAGE).is_some(), "ask_ahead did not populate merged ranges");
        ask_ahead_done();
        assert!(asked(q, q + 2 * PAGE).is_none(), "ask_ahead_done did not clear unkept ranges");

        unsafe {
            VirtualFree(p as *mut _, 0, MEM_RELEASE);
            VirtualFree(q as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn ranges_are_merged_in_order_and_told_apart() {
        assert_eq!(merged(vec![(9, 12), (1, 3), (3, 5), (4, 4), (11, 20), (30, 31)]), [(1, 5), (9, 20), (30, 31)]);
        assert!(merged(vec![(5, 5)]).is_empty());
        let held = [(1, 5), (9, 20), (30, 31)];
        assert!(overlaps(&held, 0, 2));
        assert!(overlaps(&held, 4, 9));
        assert!(!overlaps(&held, 5, 9), "touching is not overlapping");
        assert!(!overlaps(&held, 20, 30));
        assert!(overlaps(&held, 19, 21));
        assert!(overlaps(&held, 0, usize::MAX));
        assert!(!overlaps(&held, 31, usize::MAX));
        assert!(!overlaps(&[], 0, usize::MAX));
    }

    #[test]
    fn an_asking_waits_only_for_the_pages_it_asks_about() {
        const AT: usize = usize::MAX / 2;
        let held = Askings::hold(vec![(AT, AT + 4), (AT + 10, AT + 12)]);
        drop(Askings::hold(vec![(AT + 4, AT + 10), (AT + 12, AT + 20)]));
        drop(super::Asking::hold(AT + 5, AT + 6));
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                let _second = Askings::hold(vec![(AT + 6, AT + 8), (AT + 11, AT + 13)]);
                done.store(true, SeqCst);
            });
            std::thread::sleep(Duration::from_millis(100));
            assert!(!done.load(SeqCst), "an asking of a held page went ahead");
            drop(held);
        });
        assert!(done.load(SeqCst));
        drop(Askings::hold(vec![(AT, AT + 20)]));
    }

    #[test]
    fn fault_again_caps_rapid_retries_and_resets_across_addresses_or_delay() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let addr_a = 0x1000_0000usize;
        let addr_b = 0x1000_1000usize;
        assert!(super::again_at(addr_a, 2, t0));
        assert!(super::again_at(addr_a, 2, t0 + Duration::from_micros(200)));
        assert!(!super::again_at(addr_a, 2, t0 + Duration::from_micros(400)));
        assert!(super::again_at(addr_a, 2, t0 + Duration::from_millis(2)));
        assert!(super::again_at(addr_b, 1, t0 + Duration::from_millis(2)));
        assert!(!super::again_at(addr_b, 1, t0 + Duration::from_millis(2)));
        std::thread::spawn(move || {
            assert!(super::again_at(addr_b, 1, t0 + Duration::from_millis(2)));
            assert!(!super::again_at(addr_b, 1, t0 + Duration::from_millis(2)));
        })
        .join()
        .expect("spawned thread completes");
        assert!(!super::again_at(addr_b, 1, t0 + Duration::from_millis(2)));
    }

    #[test]
    fn wait_open_done_covers_immediate_fast_spin_yield_cleared_and_timeout() {
        use super::{OpenWait, wait_open_done_with};

        assert_eq!(wait_open_done_with(8, 1_000, || false, || true), OpenWait::Cleared);

        assert_eq!(wait_open_done_with(8, 1_000, || true, || true), OpenWait::Done);

        let mut checks = 0usize;
        let res = wait_open_done_with(
            8,
            1_000,
            || true,
            || {
                checks += 1;
                checks >= 4
            },
        );
        assert_eq!(res, OpenWait::Done);

        let mut polls = 0usize;
        let res = wait_open_done_with(
            2,
            10_000,
            || true,
            || {
                polls += 1;
                polls >= 6
            },
        );
        assert_eq!(res, OpenWait::Done);

        let mut open_polls = 0usize;
        let res = wait_open_done_with(
            2,
            10_000,
            || {
                open_polls += 1;
                open_polls < 5
            },
            || false,
        );
        assert_eq!(res, OpenWait::Cleared);

        assert_eq!(wait_open_done_with(1, 500, || true, || false), OpenWait::TimedOut);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenWait {
    Done,
    Cleared,
    TimedOut,
}

const OPEN_FAST_SPINS: usize = 8;
const OPEN_LONGEST_US: u128 = 2_000;

fn wait_open_done(is_opening: impl FnMut() -> bool, is_done: impl FnMut() -> bool) -> OpenWait {
    wait_open_done_with(OPEN_FAST_SPINS, OPEN_LONGEST_US, is_opening, is_done)
}

fn wait_open_done_with(
    fast_spins: usize,
    longest_us: u128,
    mut is_opening: impl FnMut() -> bool,
    mut is_done: impl FnMut() -> bool,
) -> OpenWait {
    if !is_opening() {
        return OpenWait::Cleared;
    }
    if is_done() {
        return OpenWait::Done;
    }
    for _ in 0..fast_spins {
        for _ in 0..64 {
            std::hint::spin_loop();
        }
        if !is_opening() {
            return OpenWait::Cleared;
        }
        if is_done() {
            return OpenWait::Done;
        }
    }
    let began = std::time::Instant::now();
    loop {
        if !is_opening() {
            return OpenWait::Cleared;
        }
        if is_done() {
            return OpenWait::Done;
        }
        if began.elapsed().as_micros() >= longest_us {
            return OpenWait::TimedOut;
        }
        std::thread::yield_now();
    }
}

#[cfg(test)]
mod blocks_all_tests {
    use super::Blocks;

    #[test]
    fn all_is_the_count_of_the_range() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let span = Blocks::IN_PIECE * 2 + 300;
        for round in 0..200 {
            let mut set = Blocks::new();
            let start = Blocks::IN_PIECE - 150;
            let hole = next() as usize % (span * 2);
            for block in start..start + span {
                if block != start + hole && (round % 7 != 0 || next() % 50 != 0) {
                    set.insert(block);
                }
            }
            for _ in 0..200 {
                let a = start.saturating_sub(70) + next() as usize % (span + 140);
                let b = a + next() as usize % 300;
                let counted = set.range(a..b).count() == b - a;
                assert_eq!(set.all(a, b), counted, "round {round}, [{a}, {b})");
            }
        }
        assert!(Blocks::new().all(5, 5));
        assert!(!Blocks::new().all(5, 6));
    }

    #[test]
    fn ahead_snapshot_cached_reuses_until_gen_bumps() {
        let mut snap = Vec::new();
        let mut cached = 0u64;
        super::ahead_snapshot_cached(&mut snap, &mut cached);
        assert_ne!(cached, 0, "initial cached snapshot must record non-zero generation");
        let first_gen = cached;

        snap.push((0xdead_beef, 0xdead_bef0));
        super::ahead_snapshot_cached(&mut snap, &mut cached);
        assert_eq!(cached, first_gen);
        assert_eq!(snap.last().copied(), Some((0xdead_beef, 0xdead_bef0)));

        super::bump_ahead_gen();
        super::ahead_snapshot_cached(&mut snap, &mut cached);
        assert!(cached > first_gen);
        assert_ne!(snap.last().copied(), Some((0xdead_beef, 0xdead_bef0)));
    }
}

#[cfg(test)]
mod watch_pipe_epoch_tests {
    use super::{
        PAGE, WRITE_LOG_CAP, ask_once_delta_reask_direct, ask_once_direct, ask_once_end, asked,
        begin_write_epoch, current_write_epoch, is_kept, nothing_new_single, one_view_test,
        record_write_epoch, record_write_epoch_spans, writes, writes_since_epoch, written_asking,
    };
    use std::sync::atomic::AtomicU64;

    #[test]
    fn write_log_tracks_ranges_gaps_and_overflow_falls_back_to_none() {
        let _one = one_view_test();
        let mut verified = false;
        for _ in 0..8 {
            let ep0 = record_write_epoch(0, 0);
            let ep1 = record_write_epoch(0x4000_0000, PAGE);
            let ep2 = record_write_epoch_spans(&[(0x5000_0000, 2 * PAGE), (0x5100_0000, PAGE)]);
            assert!(ep2 > ep1 && ep1 > ep0);
            if let Some(logged) = writes_since_epoch(ep0) {
                assert!(logged.contains(&(0x4000_0000, 0x4000_0000 + PAGE)));
                assert!(logged.contains(&(0x5000_0000, 0x5000_0000 + 2 * PAGE)));
                assert!(logged.contains(&(0x5100_0000, 0x5100_0000 + PAGE)));
                verified = true;
                break;
            }
        }
        assert!(verified, "write log should capture recorded spans within ring capacity");

        let mut gap_verified = false;
        for _ in 0..8 {
            let ep_before_gap = record_write_epoch(0, 0);
            let ep_gap = begin_write_epoch();
            assert_eq!(writes_since_epoch(ep_before_gap), None);

            let _ep_after_gap = record_write_epoch(0x5200_0000, PAGE);
            assert_eq!(writes_since_epoch(ep_before_gap), None);
            if let Some(after) = writes_since_epoch(ep_gap) {
                assert!(after.contains(&(0x5200_0000, 0x5200_0000 + PAGE)));
                gap_verified = true;
                break;
            }
        }
        assert!(gap_verified, "post-gap logged writes should remain visible from ep_gap");

        let ep_ring = current_write_epoch();
        for i in 0..=WRITE_LOG_CAP {
            record_write_epoch(0x6000_0000 + i * PAGE, PAGE);
        }
        assert_eq!(writes_since_epoch(ep_ring), None);
    }

    #[test]
    fn ask_once_delta_reask_direct_carves_refreshes_and_updates_page_epochs() {
        use crate::memcalls::sys::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x20_0000;

        let _one = one_view_test();
        let at = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                6 * PAGE,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        } as usize;
        assert_ne!(at, 0);

        let base = at / PAGE;
        let page2 = base + 2;
        let (before_now, before_written) = writes(at, at + 6 * PAGE, false).unwrap();
        let before_asking = before_written.iter().find(|&&(p, _)| p == page2).map_or(0, |&(_, w)| w);
        let copied: Vec<AtomicU64> = (0..6).map(|_| AtomicU64::new(before_now)).collect();

        let mut verified = false;
        for _ in 0..16 {
            ask_once_direct(&[(at, at + 4 * PAGE)]);
            if !is_kept() || asked(at, at + 4 * PAGE).is_none() {
                continue;
            }
            assert!(asked(at + 5 * PAGE, at + 6 * PAGE).is_none());

            unsafe {
                ((at + 2 * PAGE) as *mut u8).write_volatile(0x7E);
                ((at + 5 * PAGE) as *mut u8).write_volatile(0xA5);
            }

            ask_once_delta_reask_direct(&[(at + 5 * PAGE, at + 6 * PAGE)], &[(at + 2 * PAGE, at + 3 * PAGE)]);
            if asked(at, at + 4 * PAGE).is_none() || asked(at + 5 * PAGE, at + 6 * PAGE).is_none() {
                continue;
            }

            let after_asking = written_asking(page2).unwrap_or(0);
            assert!(after_asking > before_asking, "reask must observe new write epoch on page 2");
            assert!(
                !nothing_new_single(at + 2 * PAGE, at + 3 * PAGE, base, &copied, 0),
                "WRITTEN_EPOCHS must reflect re-asked write on page 2"
            );
            assert!(
                written_asking(base + 5).is_some_and(|w| w > before_now),
                "uncovered delta page 5 must be observed"
            );
            verified = true;
            break;
        }
        assert!(verified, "delta/reask must preserve ahead ranges and observe new writes");

        ask_once_end();
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }
}

#[cfg(test)]
mod fast_tests {
    use super::*;
    use std::collections::{BTreeSet, HashMap};

    struct World {
        dirty: BTreeSet<usize>,
        mem: HashMap<usize, u64>,
        j: Journal,
        n: u64,
        pending: Vec<(usize, usize)>,
        copy: HashMap<usize, (u64, u64)>,
        most: usize,
    }

    impl World {
        fn new(most: usize) -> World {
            World {
                dirty: BTreeSet::new(),
                mem: HashMap::new(),
                j: Journal {
                    written: BTreeMap::new(),
                    parts: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
                    ahead: Vec::new(),
                    ahead_asked: 0,
                    kept: false,
                    sync_epochs: false,
                },
                n: 0,
                pending: Vec::new(),
                copy: HashMap::new(),
                most,
            }
        }

        fn write(&mut self, k: usize) {
            *self.mem.entry(k).or_default() += 1;
            self.dirty.insert(k);
        }

        fn kernel(&mut self, first: usize, last: usize, reset: bool) -> Vec<(usize, u16)> {
            let found: Vec<usize> = self.dirty.range(first * PARTS..last * PARTS).copied().collect();
            if reset {
                for k in &found {
                    self.dirty.remove(k);
                }
            }
            let mut pages: Vec<(usize, u16)> = Vec::new();
            for k in found {
                let (page, part) = (k / PARTS, 1u16 << (k % PARTS));
                match pages.last_mut() {
                    Some((p, parts)) if *p == page => *parts |= part,
                    _ => pages.push((page, part)),
                }
            }
            pages
        }

        fn note(&mut self, pages: &[(usize, u16)]) -> u64 {
            self.n += 1;
            for &(page, parts) in pages {
                self.j.note(page, parts, self.n);
            }
            self.n
        }

        fn ask_resetting(&mut self, first: usize, last: usize) -> u64 {
            let pages = self.kernel(first, last, true);
            self.note(&pages)
        }

        fn ask_fast(&mut self, first: usize, last: usize) -> u64 {
            let pages = self.kernel(first, last, false);
            let now = self.note(&pages);
            if let (Some(a), Some(b)) = (pages.first(), pages.last()) {
                let range = (a.0, b.0 + 1);
                if self.pending.len() < self.most {
                    self.pending.push(range);
                } else {
                    self.reset_round(vec![range]);
                }
            }
            now
        }

        fn reset_round(&mut self, ranges: Vec<(usize, usize)>) {
            for (first, last, _) in crate::askfast::group(ranges, |_| Some(1), 4) {
                let pages = self.kernel(first, last, true);
                if !pages.is_empty() {
                    self.note(&pages);
                }
            }
        }

        fn helper(&mut self) {
            let batch = std::mem::take(&mut self.pending);
            self.reset_round(batch);
        }

        fn refresh(&mut self, first: usize, last: usize, now: u64, seen: &HashMap<usize, u64>) {
            for k in first * PARTS..last * PARTS {
                let taken = self.copy.get(&k).map_or(0, |c| c.1);
                let (page, part) = (k / PARTS, k % PARTS);
                let due = !self.copy.contains_key(&k) || self.j.parts_since(page, taken) >> part & 1 != 0;
                if due {
                    self.copy.insert(k, (self.mem.get(&k).copied().unwrap_or(0), now));
                }
                let had = seen.get(&k).copied().unwrap_or(0);
                let got = self.copy[&k].0;
                assert!(got >= had, "4 KiB page {k:#x}: the copy holds version {got}, the title wrote {had} before the asking");
            }
        }
    }

    #[test]
    fn a_page_reset_for_piece_a_is_still_reported_to_piece_b() {
        let mut w = World::new(64);
        let now = w.ask_fast(3, 4);
        w.refresh(3, 4, now, &w.mem.clone());
        w.helper();
        w.write(3 * PARTS + 2);
        w.ask_resetting(0, 8);
        assert!(w.dirty.is_empty());
        let seen = w.mem.clone();
        let now = w.ask_fast(3, 4);
        w.refresh(3, 4, now, &seen);
        assert_eq!(w.copy[&(3 * PARTS + 2)].0, 1);
    }

    #[test]
    fn the_helpers_reset_between_two_submissions_loses_nothing() {
        let mut w = World::new(64);
        let now = w.ask_fast(0, 2);
        w.refresh(0, 2, now, &w.mem.clone());
        w.write(PARTS + 1);
        let seen = w.mem.clone();
        let n1 = w.ask_fast(0, 2);
        w.refresh(0, 2, n1, &seen);
        assert_eq!(w.pending, vec![(1, 2)]);
        w.write(PARTS + 1);
        w.helper();
        assert!(w.dirty.is_empty());
        let seen = w.mem.clone();
        let n2 = w.ask_fast(0, 2);
        assert!(n2 > n1);
        w.refresh(0, 2, n2, &seen);
        assert_eq!(w.copy[&(PARTS + 1)].0, 2);
        w.write(PARTS + 3);
        let seen = w.mem.clone();
        let n3 = w.ask_fast(0, 2);
        w.refresh(0, 2, n3, &seen);
        let n4 = w.ask_fast(0, 2);
        w.refresh(0, 2, n4, &w.mem.clone());
        assert_eq!(w.copy[&(PARTS + 3)], (1, n4));
    }

    #[test]
    fn a_full_queue_resets_at_once_and_loses_nothing() {
        let mut w = World::new(0);
        w.write(5);
        let seen = w.mem.clone();
        let now = w.ask_fast(0, 1);
        w.refresh(0, 1, now, &seen);
        assert!(w.pending.is_empty() && w.dirty.is_empty());
        w.write(5);
        let seen = w.mem.clone();
        let now = w.ask_fast(0, 1);
        w.refresh(0, 1, now, &seen);
        assert_eq!(w.copy[&5].0, 2);
    }

    #[test]
    fn random_orders_never_miss_a_write() {
        for seed in 1..200u64 {
            let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut next = |m: usize| {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                (rng % m as u64) as usize
            };
            let mut w = World::new(1 + next(4));
            for _ in 0..400 {
                match next(10) {
                    0..=3 => w.write(next(16 * PARTS)),
                    4..=6 => {
                        let first = next(16);
                        let last = (first + 1 + next(4)).min(16);
                        let seen = w.mem.clone();
                        let now = w.ask_fast(first, last);
                        w.refresh(first, last, now, &seen);
                    }
                    7 => {
                        let first = next(16);
                        w.ask_resetting(first, (first + 1 + next(6)).min(16));
                    }
                    _ => w.helper(),
                }
            }
        }
    }
}
