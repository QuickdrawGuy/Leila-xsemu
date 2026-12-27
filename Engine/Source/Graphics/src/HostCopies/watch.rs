use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};

use crate::pagetable::PageBits;

pub(crate) const PAGE: usize = 64 << 10;
const KERNEL_PAGE: usize = 4096;

struct Journal {
    asked: u64,
    written: BTreeMap<usize, u64>,
    found: Vec<usize>,
    ahead: Vec<(usize, usize)>,
    ahead_asked: u64,
    kept: bool,
    small: SmallPages,
}

struct SmallPages {
    asked: u64,
    written: BTreeMap<usize, [u64; PAGE / KERNEL_PAGE]>,
    unsure: Vec<(usize, usize)>,
}

impl SmallPages {
    const fn new() -> Self {
        SmallPages { asked: 0, written: BTreeMap::new(), unsure: Vec::new() }
    }

    fn note(&mut self, found: impl IntoIterator<Item = usize>) {
        self.asked += 1;
        for at in found {
            self.written.entry(at / PAGE).or_insert([0; PAGE / KERNEL_PAGE])[at % PAGE / KERNEL_PAGE] = self.asked;
        }
    }

    fn after(&self, since: u64, first: usize, last: usize, runs: &mut Vec<(usize, usize)>) {
        const EACH: usize = PAGE / KERNEL_PAGE;
        runs.clear();
        if first >= last {
            return;
        }
        if since == 0 {
            runs.push((first * KERNEL_PAGE, last * KERNEL_PAGE));
            return;
        }
        for (&block, pages) in self.written.range(first / EACH..=(last - 1) / EACH) {
            for (i, &asking) in pages.iter().enumerate() {
                let page = block * EACH + i;
                if asking <= since || page < first || page >= last {
                    continue;
                }
                let (from, to) = (page * KERNEL_PAGE, (page + 1) * KERNEL_PAGE);
                match runs.last_mut() {
                    Some(run) if run.1 == from => run.1 = to,
                    _ => runs.push((from, to)),
                }
            }
        }
        let from = self.unsure.partition_point(|&(_, b)| b <= first);
        for &(a, b) in self.unsure[from..].iter().take_while(|&&(a, _)| a < last) {
            insert_ahead_run(runs, a.max(first) * KERNEL_PAGE, b.min(last) * KERNEL_PAGE);
        }
    }
}

fn small_kept() -> bool {
    static KEPT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *KEPT.get_or_init(|| {
        leila_core::switch::on("LEILA_COMPARE_WATCH")
            || leila_core::switch::on("LEILA_TAKEN_WATCH")
            || crate::storagelean::held::may()
            || crate::flip::switches(crate::flip::COMPARE_WATCH | crate::flip::TAKEN_WATCH)
    })
}

fn kernel_pages(at: usize, len: usize) -> impl Iterator<Item = usize> {
    let end = if len == 0 { at / KERNEL_PAGE } else { at.saturating_add(len).div_ceil(KERNEL_PAGE) };
    (at / KERNEL_PAGE..end).map(|page| page * KERNEL_PAGE)
}

fn small_told(at: usize, len: usize) {
    if len == 0 || !small_kept() || !(crate::regions::meets_wc_heap(at, len) || crate::regions::in_coherent(at, len)) {
        return;
    }
    journal_write().small.note(kernel_pages(at, len));
}

pub(crate) fn emptied(at: usize, len: usize) {
    if len != 0 && small_kept() {
        journal_write().small.note(kernel_pages(at, len));
    }
}

pub fn kernel_writes_later(at: usize, len: usize) {
    crate::heapfeed::frozen_written_later(at, at.saturating_add(len));
    if len == 0 || !small_kept() {
        return;
    }
    let (first, last) = (at / KERNEL_PAGE, at.saturating_add(len).div_ceil(KERNEL_PAGE));
    insert_ahead_run(&mut journal_write().small.unsure, first, last);
}

pub(crate) fn small_ask_ns() -> [u64; 2] {
    SMALL_ASK_NS.each_ref().map(|ns| ns.swap(0, Ordering::Relaxed))
}

static SMALL_ASK_NS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn small_ask_took(which: usize, since: Option<std::time::Instant>) {
    if let Some(since) = since {
        SMALL_ASK_NS[which].fetch_add(since.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

fn small_journal() -> std::sync::RwLockWriteGuard<'static, Journal> {
    let waiting = crate::feed::clock_log().then(std::time::Instant::now);
    let j = journal_write();
    small_ask_took(0, waiting);
    j
}

fn take_written(j: &mut Journal, first: usize, last: usize) -> Option<usize> {
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    let mut count = last - first;
    j.found.resize(count.max(j.found.len()), 0);
    let mut granularity = 0;
    let asking = crate::feed::clock_log().then(std::time::Instant::now);
    let failed = crate::vmcalls::timed(
        || unsafe {
            GetWriteWatch(
                WRITE_WATCH_FLAG_RESET,
                (first * KERNEL_PAGE) as *const _,
                (last - first) * KERNEL_PAGE,
                j.found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        },
        |r| if *r == 0 { crate::vmcalls::Vm::Watch } else { crate::vmcalls::Vm::WatchFailed },
    ) != 0;
    small_ask_took(1, asking);
    if failed {
        return None;
    }
    crate::faultlog::watched(count);
    let Journal { asked, found, written, small, .. } = j;
    let found = &found[..count];
    if !found.is_empty() {
        *asked += 1;
        let mut last_page = usize::MAX;
        for &at in found {
            let page = at / PAGE;
            if page != last_page {
                last_page = page;
                written.insert(page, *asked);
            }
        }
    }
    small.note(found.iter().copied());
    Some(count)
}

pub(crate) fn changed_since(
    start: usize,
    end: usize,
    since: u64,
    runs: &mut Vec<(usize, usize)>,
) -> Option<(u64, usize)> {
    runs.clear();
    let (first, last) = (start / KERNEL_PAGE, end.div_ceil(KERNEL_PAGE));
    if first >= last {
        return None;
    }
    let mut j = small_journal();
    let count = take_written(&mut j, first, last)?;
    j.small.after(since, first, last, runs);
    Some((j.small.asked, count))
}

pub(crate) struct Question {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) since: u64,
    pub(crate) answer: Answered,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Answered {
    NotAsked,
    Refused,
    Pages(u64, Vec<(usize, usize)>),
}

const NEAR: usize = 16;

fn near_runs(ranges: &[(usize, usize)]) -> Vec<(usize, usize, usize)> {
    let mut runs: Vec<(usize, usize, usize)> = Vec::new();
    for &(first, last) in ranges {
        match runs.last_mut() {
            Some(run) if first <= run.1 + NEAR => (run.1, run.2) = (run.1.max(last), run.2 + 1),
            _ => runs.push((first, last, 1)),
        }
    }
    runs
}

pub(crate) fn changed_in(questions: &mut [Question], least: usize) -> (usize, usize) {
    questions.sort_by_key(|q| q.start);
    let pages = |q: &Question| (q.start / KERNEL_PAGE, q.end.div_ceil(KERNEL_PAGE));
    let ranges: Vec<(usize, usize)> = questions.iter().map(pages).collect();
    let (mut calls, mut told) = (0, 0);
    let mut rest = questions;
    for (first, last, n) in near_runs(&ranges) {
        let (group, others) = std::mem::take(&mut rest).split_at_mut(n);
        rest = others;
        if first >= last || group.iter().map(|q| q.end - q.start).sum::<usize>() < least {
            continue;
        }
        let mut j = small_journal();
        calls += 1;
        let together = take_written(&mut j, first, last);
        told += together.unwrap_or(0);
        for q in group {
            let (first, last) = pages(q);
            let answered = together.is_some()
                || n > 1 && {
                    calls += 1;
                    let alone = take_written(&mut j, first, last);
                    told += alone.unwrap_or(0);
                    alone.is_some()
                };
            q.answer = if answered {
                let mut runs = Vec::new();
                j.small.after(q.since, first, last, &mut runs);
                Answered::Pages(j.small.asked, runs)
            } else {
                Answered::Refused
            };
        }
    }
    (calls, told)
}

static JOURNAL: RwLock<Journal> = RwLock::new(Journal {
    asked: 0,
    written: BTreeMap::new(),
    found: Vec::new(),
    ahead: Vec::new(),
    ahead_asked: 0,
    kept: false,
    small: SmallPages::new(),
});

static KEPT: AtomicBool = AtomicBool::new(false);

pub(crate) fn kept() -> bool {
    KEPT.load(Ordering::Acquire)
}

const AHEAD_GAP: usize = (8 << 20) / PAGE;
const AHEAD_MAX: usize = (1 << 30) / PAGE;

pub(crate) fn ask_ahead(ranges: &[(usize, usize)]) {
    if kept() {
        return;
    }
    let _zone = leila_tracy::zone!("write watch: ask ahead");
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|r| r.0 < r.1)
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    {
        let g = guards();
        let before = pieces.len();
        pieces.retain(|p| !known_view(&g, p.0));
        for _ in pieces.len()..before {
            crate::vmcalls::spared();
        }
    }
    if pieces.len() < 2 {
        return;
    }
    pieces.sort_unstable();
    let mut j = journal_write();
    if j.kept {
        return;
    }
    let j = &mut *j;
    j.asked += 1;
    j.ahead_asked = j.asked;
    j.ahead.clear();
    let mut i = 0;
    while i < pieces.len() {
        let first = pieces[i].0;
        let mut last = pieces[i].1;
        let mut k = i + 1;
        while k < pieces.len()
            && pieces[k].0 <= last + AHEAD_GAP
            && last.max(pieces[k].1) - first <= AHEAD_MAX
        {
            last = last.max(pieces[k].1);
            k += 1;
        }
        ask_run(j, &pieces[i..k]);
        i = k;
    }
    #[cfg(feature = "diagnostics")]
    calls::covering(&j.ahead, ranges);
    normalize_ahead(&mut j.ahead);
}

fn normalize_ahead(ahead: &mut Vec<(usize, usize)>) {
    if ahead.len() <= 1 {
        return;
    }
    ahead.sort_unstable();
    let mut write = 0usize;
    for read in 1..ahead.len() {
        let (start, end) = ahead[read];
        if start <= ahead[write].1 {
            ahead[write].1 = ahead[write].1.max(end);
        } else {
            write += 1;
            ahead[write] = (start, end);
        }
    }
    ahead.truncate(write + 1);
}

fn insert_ahead_run(ahead: &mut Vec<(usize, usize)>, mut first: usize, mut last: usize) {
    if first >= last {
        return;
    }
    let lo = ahead.partition_point(|&(_, b)| b < first);
    let mut hi = lo;
    while hi < ahead.len() && ahead[hi].0 <= last {
        first = first.min(ahead[hi].0);
        last = last.max(ahead[hi].1);
        hi += 1;
    }
    if lo == hi {
        ahead.insert(lo, (first, last));
    } else {
        ahead[lo] = (first, last);
        if hi > lo + 1 {
            ahead.drain(lo + 1..hi);
        }
    }
}

#[inline]
fn ahead_covers(ahead: &[(usize, usize)], first: usize, last: usize) -> bool {
    let i = ahead.partition_point(|&(a, _)| a <= first);
    i > 0 && first <= last && last <= ahead[i - 1].1
}

fn ask_once_uncovered(
    ahead: &mut Vec<(usize, usize)>,
    ranges: &[(usize, usize)],
    mut is_known_view: impl FnMut(usize) -> bool,
    mut ask: impl FnMut(usize, usize) -> bool,
) -> Vec<(usize, usize)> {
    let mut added = Vec::new();
    for &(start, end) in ranges {
        if start >= end {
            continue;
        }
        let (first, last) = (start / PAGE, end.div_ceil(PAGE));
        if ahead_covers(ahead, first, last) {
            continue;
        }
        if is_known_view(first) {
            continue;
        }
        if ask(first, last) {
            added.push((first, last));
            insert_ahead_run(ahead, first, last);
        }
    }
    added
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

pub(crate) fn ask_ahead_done() {
    if kept() {
        return;
    }
    let mut j = journal_write();
    if !j.kept {
        j.ahead.clear();
    }
}

pub(crate) fn ask_once(ranges: &[(usize, usize)]) {
    let _zone = leila_tracy::zone!("write watch: one asking");
    ask_once_end();
    ask_ahead(ranges);
    let mut j = journal_write();
    let j = &mut *j;
    if j.ahead.is_empty() {
        j.asked += 1;
        j.ahead_asked = j.asked;
    }
    let mut ahead = std::mem::take(&mut j.ahead);
    let added = ask_once_uncovered(
        &mut ahead,
        ranges,
        |first| {
            if known_view(&guards(), first) {
                crate::vmcalls::spared();
                true
            } else {
                false
            }
        },
        |first, last| ask_kernel(j, first, last),
    );
    j.ahead = ahead;
    #[cfg(feature = "diagnostics")]
    if !added.is_empty() {
        calls::covering(&added, ranges);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = added;
    j.kept = !j.ahead.is_empty();
    KEPT.store(j.kept, Ordering::Release);
}

pub(crate) fn ask_once_end() {
    if !kept() {
        return;
    }
    let mut j = journal_write();
    if j.kept {
        j.kept = false;
        KEPT.store(false, Ordering::Release);
        j.ahead.clear();
    }
}

pub(crate) fn wrote(at: usize, len: usize) {
    if !kept() || len == 0 {
        return;
    }
    let mut j = journal_write();
    if !j.kept {
        return;
    }
    j.asked += 1;
    let now = j.asked;
    j.ahead_asked = now;
    for page in at / PAGE..at.saturating_add(len).div_ceil(PAGE) {
        j.written.insert(page, now);
    }
}

fn ask_run(j: &mut Journal, pieces: &[(usize, usize)]) {
    if pieces.len() < 2 {
        return;
    }
    let first = pieces[0].0;
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    if ask_kernel(j, first, last) {
        j.ahead.push((first, last));
        return;
    }
    let (a, b) = pieces.split_at(pieces.len() / 2);
    ask_run(j, a);
    ask_run(j, b);
}

fn ask_kernel(j: &mut Journal, first: usize, last: usize) -> bool {
    let _zone = leila_tracy::zone!("write watch: GetWriteWatch over the asked run");
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    let mut count = (last - first) * PAGE / KERNEL_PAGE;
    j.found.resize(count.max(j.found.len()), 0);
    let mut granularity = 0;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let failed = crate::vmcalls::timed(
        || unsafe {
            GetWriteWatch(
                WRITE_WATCH_FLAG_RESET,
                (first * PAGE) as *const _,
                (last - first) * PAGE,
                j.found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        },
        |r| if *r == 0 { crate::vmcalls::Vm::Watch } else { crate::vmcalls::Vm::WatchFailed },
    ) != 0;
    #[cfg(feature = "diagnostics")]
    calls::note(0, first, last, failed);
    if failed {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::Watches, 1);
        add(C::WatchUs, started.elapsed().as_micros() as u64);
        slow(started.elapsed().as_micros() as u64);
    }
    let now = j.ahead_asked;
    crate::faultlog::watched(count);
    let Journal { found, written, small, .. } = j;
    if small_kept() {
        small.note(found[..count].iter().copied());
    }
    let mut last_page = usize::MAX;
    for &at in &found[..count] {
        let page = at / PAGE;
        if page != last_page {
            last_page = page;
            written.insert(page, now);
        }
    }
    true
}

#[allow(dead_code)]
pub(crate) fn asked(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>)> {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let j = journal_read();
    ahead_covers(&j.ahead, first, last)
        .then(|| (j.ahead_asked, j.written.range(first..last).map(|(&p, &w)| (p, w)).collect()))
}

pub(crate) fn asked_any(
    start: usize,
    end: usize,
    pred: impl FnMut(usize, u64) -> bool,
) -> Option<bool> {
    let j = journal_read();
    asked_any_in(&j.written, &j.ahead, start, end, pred)
}

fn asked_any_in(
    written: &BTreeMap<usize, u64>,
    ahead: &[(usize, usize)],
    start: usize,
    end: usize,
    mut pred: impl FnMut(usize, u64) -> bool,
) -> Option<bool> {
    if start >= end {
        return None;
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    if first >= last {
        return None;
    }
    ahead_covers(ahead, first, last).then(|| written.range(first..last).any(|(&p, &w)| pred(p, w)))
}

pub(crate) fn writes(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>)> {
    let _zone = leila_tracy::zone_fine!("write watch: writes in a range");
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    {
        let j = journal_read();
        if ahead_covers(&j.ahead, first, last) {
            return Some((
                j.ahead_asked,
                j.written
                    .range(first..last)
                    .map(|(&p, &w)| (p, w))
                    .collect(),
            ));
        }
    }
    let mut j = journal_write();
    let j = &mut *j;
    if ahead_covers(&j.ahead, first, last) {
        return Some((
            j.ahead_asked,
            j.written
                .range(first..last)
                .map(|(&p, &w)| (p, w))
                .collect(),
        ));
    }
    let mut count = (last - first) * PAGE / KERNEL_PAGE;
    j.found.resize(count.max(j.found.len()), 0);
    let mut granularity = 0;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let view = known_view(&guards(), first);
    if view {
        crate::vmcalls::spared();
    }
    let failed = view || crate::vmcalls::timed(
        || unsafe {
            GetWriteWatch(
                WRITE_WATCH_FLAG_RESET,
                (first * PAGE) as *const _,
                (last - first) * PAGE,
                j.found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        },
        |r| if *r == 0 { crate::vmcalls::Vm::Watch } else { crate::vmcalls::Vm::WatchFailed },
    ) != 0;
    #[cfg(feature = "diagnostics")]
    if !view {
        calls::note(1, first, last, failed);
        calls::covered(first, last, start, end);
    }
    let guarded = if failed {
        count = 0;
        #[cfg(feature = "diagnostics")]
        let guarding = std::time::Instant::now();
        let written = guard(first * PAGE, last * PAGE);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::GuardUs, guarding.elapsed().as_micros() as u64);
        written?
    } else {
        Vec::new()
    };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::Watches, 1);
        add(C::WatchUs, started.elapsed().as_micros() as u64);
        slow(started.elapsed().as_micros() as u64);
    }
    j.asked += 1;
    let now = j.asked;
    crate::faultlog::watched(count);
    let Journal { found, written, small, .. } = j;
    if small_kept() {
        small.note(found[..count].iter().copied());
    }
    let mut last_page = usize::MAX;
    for &at in &found[..count] {
        let page = at / PAGE;
        if page != last_page {
            last_page = page;
            written.insert(page, now);
        }
    }
    for page in guarded {
        written.insert(page, now);
    }
    Some((
        now,
        written
            .range(first..last)
            .map(|(&p, &w)| (p, w))
            .collect(),
    ))
}

const BLOCK: usize = PAGE;

struct Guards {
    protected: PageBits,
    clean: PageBits,
    absent: PageBits,
    alias: BTreeMap<usize, BTreeSet<usize>>,
    alias_of: BTreeMap<usize, BTreeSet<usize>>,
    views: PageBits,
    guarded_at: BTreeMap<usize, std::time::Instant>,
    hot: BTreeMap<usize, std::time::Instant>,
}

fn hot() -> Option<std::time::Duration> {
    static HOT: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *HOT.get_or_init(|| {
        let given = std::env::var("LEILA_GUARD_HOT").ok().and_then(|v| v.trim().parse::<f64>().ok());
        let ms = match given {
            Some(ms) => ms,
            None if crate::host::on_wine() => 20.0,
            None => 0.0,
        };
        let keep = (ms > 0.0 && ms.is_finite()).then(|| std::time::Duration::from_secs_f64(ms.min(10_000.0) / 1000.0));
        tracing::info!(ms = keep.map_or(0.0, |d| d.as_secs_f64() * 1000.0), "guards: hot blocks rest unguarded");
        keep
    })
}

static GUARDS: Mutex<Guards> = Mutex::new(Guards {
    protected: PageBits::new(),
    clean: PageBits::new(),
    absent: PageBits::new(),
    alias: BTreeMap::new(),
    alias_of: BTreeMap::new(),
    views: PageBits::new(),
    guarded_at: BTreeMap::new(),
    hot: BTreeMap::new(),
});

pub(crate) const MANY_VIEWS: usize = 64;

pub(crate) static ALIASES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn known_view(g: &Guards, block: usize) -> bool {
    g.views.contains(block) || g.protected.contains(block) || g.absent.contains(block)
}

fn guards() -> std::sync::MutexGuard<'static, Guards> {
    locked(&GUARDS, 0)
}

fn journal_read() -> std::sync::RwLockReadGuard<'static, Journal> {
    let g = match JOURNAL.try_read() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let _noted = crate::stall::doing(crate::stall::Doing::JournalLock, 0);
            let g = JOURNAL.read().unwrap_or_else(|e| e.into_inner());
            let us = started.elapsed().as_micros() as u64;
            LOCK_WAITS[1].fetch_add(us, std::sync::atomic::Ordering::Relaxed);
            if us >= 100 {
                LOCK_WAITS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            g
        }
    };
    crate::stall::took(1);
    g
}

fn journal_write() -> std::sync::RwLockWriteGuard<'static, Journal> {
    let g = match JOURNAL.try_write() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let _noted = crate::stall::doing(crate::stall::Doing::JournalLock, 0);
            let g = JOURNAL.write().unwrap_or_else(|e| e.into_inner());
            let us = started.elapsed().as_micros() as u64;
            LOCK_WAITS[1].fetch_add(us, std::sync::atomic::Ordering::Relaxed);
            if us >= 100 {
                LOCK_WAITS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            g
        }
    };
    crate::stall::took(1);
    g
}

pub(crate) static LOCK_WAITS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

fn locked<T>(lock: &'static Mutex<T>, which: usize) -> std::sync::MutexGuard<'static, T> {
    let g = match lock.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let what = if which == 0 { crate::stall::Doing::GuardsLock } else { crate::stall::Doing::JournalLock };
            let _noted = crate::stall::doing(what, 0);
            let g = lock.lock().unwrap_or_else(|e| e.into_inner());
            let us = started.elapsed().as_micros() as u64;
            LOCK_WAITS[which].fetch_add(us, std::sync::atomic::Ordering::Relaxed);
            if us >= 100 {
                LOCK_WAITS[2 + which].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            g
        }
    };
    crate::stall::took(which);
    g
}

pub(crate) fn locks_state() -> (bool, bool, String) {
    let mut text = String::new();
    let guards_held = matches!(GUARDS.try_lock(), Err(std::sync::TryLockError::WouldBlock));
    let journal_held = matches!(JOURNAL.try_write(), Err(std::sync::TryLockError::WouldBlock));
    match SPANS.try_lock() {
        Ok(s) => {
            text += &format!(
                "reads in place {} (first {:x?}), changes of mapping {:x?}, threads waiting {}",
                s.reads.len(),
                s.reads.iter().take(6).collect::<Vec<_>>(),
                s.changes.iter().take(6).collect::<Vec<_>>(),
                s.waiting
            );
        }
        Err(_) => text += "the spans' lock held",
    }
    (guards_held, journal_held, text)
}

#[inline]
fn first_missing(set: &PageBits, first: usize, last: usize) -> usize {
    set.first_missing(first, last)
}

fn missing_runs(set: &PageBits, first: usize, last: usize) -> Vec<(usize, usize)> {
    set.missing_runs(first, last)
}

fn guard(start: usize, end: usize) -> Option<Vec<usize>> {
    let _zone = leila_tracy::zone_fine!("guards: guard a range");
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    let mut g = guards();
    let mut in_views = g.views.contains(first);
    if !in_views && !g.protected.contains(first) && !g.absent.contains(first) {
        drop(g);
        if !is_view(start, end) {
            return None;
        }
        install();
        g = guards();
        in_views = g.views.contains(first);
    } else if !HANDLER_INSTALLED.load(Ordering::Acquire) {
        drop(g);
        install();
        g = guards();
        in_views = g.views.contains(first);
    }
    if !in_views {
        g.views.insert_range(first, last);
    }
    Some(guard_view_locked(&mut g, first, last))
}

fn guard_view_locked(g: &mut Guards, first: usize, last: usize) -> Vec<usize> {
    let _zone = leila_tracy::zone_fine!("guards: guard a view");
    let mut written = Vec::new();
    let dirty_runs = missing_runs(&g.clean, first, last);
    if dirty_runs.is_empty() {
        return written;
    }
    let mut uncommitted_until = first;
    for (d_start, d_end) in dirty_runs {
        let mut run: Option<usize> = None;
        for block in d_start..d_end {
            let mut open = true;
            if g.absent.contains(block) {
                if block >= uncommitted_until {
                    uncommitted_until = uncommitted_end(block);
                }
                open = block >= uncommitted_until;
                if open {
                    g.absent.remove(block);
                }
            }
            if open {
                written.extend(block * BLOCK / PAGE..(block + 1) * BLOCK / PAGE);
                if g.protected.contains(block) {
                    g.clean.insert(block);
                    protect_aliases(g, block, block + 1);
                } else if !g.hot.is_empty() && still_hot(g, block) {
                } else {
                    run.get_or_insert(block);
                    continue;
                }
            }
            if let Some(from) = run.take() {
                protect(g, from, block);
            }
        }
        if let Some(from) = run.take() {
            protect(g, from, d_end);
        }
    }
    written
}

fn still_hot(g: &mut Guards, block: usize) -> bool {
    match g.hot.get(&block) {
        Some(&until) if std::time::Instant::now() < until => true,
        Some(_) => {
            g.hot.remove(&block);
            false
        }
        None => false,
    }
}

fn faulted(g: &mut Guards, block: usize) {
    let Some(keep) = hot() else { return };
    if let Some(at) = g.guarded_at.remove(&block) {
        let now = std::time::Instant::now();
        if now.duration_since(at) < keep {
            g.hot.insert(block, now + keep);
        }
    }
}

fn is_view(start: usize, end: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    let mut at = start;
    loop {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = crate::vmcalls::timed(
            || unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) },
            |_| crate::vmcalls::Vm::Query,
        );
        if n == 0 {
            return false;
        }
        if info.Type == MEM_MAPPED {
            return true;
        }
        if info.State == MEM_COMMIT {
            return false;
        }
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if next <= at || next >= end {
            return true;
        }
        at = next;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Piece {
    Hole,
    View,
    Other,
}

fn piece_of(state: u32, kind: u32) -> Piece {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_MAPPED};
    if state != MEM_COMMIT {
        Piece::Hole
    } else if kind == MEM_MAPPED {
        Piece::View
    } else {
        Piece::Other
    }
}

fn block_runs(from: usize, to: usize, regions: &[(usize, usize, Piece)]) -> Vec<(usize, usize, Piece)> {
    let mut kinds = vec![Piece::Hole; to.saturating_sub(from)];
    for &(start, end, kind) in regions {
        let (a, b) = ((start / BLOCK).max(from), end.div_ceil(BLOCK).min(to));
        for block in a..b {
            kinds[block - from] = kinds[block - from].max(kind);
        }
    }
    let mut out: Vec<(usize, usize, Piece)> = Vec::new();
    for (i, &kind) in kinds.iter().enumerate() {
        match out.last_mut() {
            Some(last) if last.2 == kind => last.1 = from + i + 1,
            _ => out.push((from + i, from + i + 1, kind)),
        }
    }
    out
}

fn pieces(from: usize, to: usize) -> Vec<(usize, usize, Piece)> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut regions: Vec<(usize, usize, Piece)> = Vec::new();
    let (mut at, end) = (from * BLOCK, to * BLOCK);
    while at < end {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = crate::vmcalls::timed(
            || unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) },
            |_| crate::vmcalls::Vm::Query,
        );
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize).min(end);
        if n == 0 || next <= at {
            regions.push((at, end, Piece::Other));
            break;
        }
        regions.push((at, next, piece_of(info.State, info.Type)));
        at = next;
    }
    block_runs(from, to, &regions)
}

fn protect_views(g: &mut Guards, from: usize, to: usize) {
    for (a, b, kind) in pieces(from, to) {
        if kind == Piece::Other {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 4 {
                tracing::warn!(
                    "write watch: {:#x}..{:#x} is committed and no view, left unguarded (in a run to guard {:#x}..{:#x}; said 4 times)",
                    a * BLOCK,
                    b * BLOCK,
                    from * BLOCK,
                    to * BLOCK,
                );
            }
            continue;
        }
        protect_run(g, a, b);
    }
}

fn protect(g: &mut Guards, from: usize, to: usize) {
    if crate::host::on_wine() {
        protect_views(g, from, to);
    } else {
        protect_run(g, from, to);
    }
}

const VPROTECT_SPLIT_BLOCKS: usize = 4;

fn vprotect_split_asked(value: Option<&str>) -> bool {
    let said = value.unwrap_or("").trim().to_ascii_lowercase();
    matches!(said.as_str(), "1" | "on" | "true" | "yes")
}

fn vprotect_split_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = vprotect_split_asked(std::env::var("LEILA_VPROTECT_SPLIT").ok().as_deref());
        tracing::info!(on, "guards: permission tightening split into at most 256 KiB VirtualProtect calls (LEILA_VPROTECT_SPLIT)");
        on
    })
}

fn next_protect_run(at: usize, to: usize, max_blocks: usize) -> (usize, usize) {
    let end = at.saturating_add(max_blocks.max(1)).min(to);
    (at, end)
}

fn protect_run(g: &mut Guards, from: usize, to: usize) {
    let _zone = leila_tracy::zone!("guards: protect blocks");
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, VirtualProtect};
    let set = |from: usize, to: usize| {
        let mut old = 0;
        crate::vmcalls::timed(
            || unsafe {
                VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, PAGE_READONLY, &mut old)
            },
            |_| crate::vmcalls::Vm::Protect,
        ) != 0
    };
    let now = hot().map(|_| std::time::Instant::now());
    let note = |g: &mut Guards, from: usize, to: usize| {
        g.protected.insert_range(from, to);
        g.clean.insert_range(from, to);
        if let Some(now) = now {
            g.guarded_at.extend((from..to).map(|b| (b, now)));
        }
    };
    let apply = |g: &mut Guards, a: usize, b: usize| {
        if set(a, b) {
            note(g, a, b);
        } else {
            for block in a..b {
                if set(block, block + 1) {
                    note(g, block, block + 1);
                } else if block < uncommitted_end(block) {
                    g.absent.insert(block);
                }
            }
        }
    };
    if vprotect_split_on() {
        let mut at = from;
        while at < to {
            let (a, b) = next_protect_run(at, to, VPROTECT_SPLIT_BLOCKS);
            apply(g, a, b);
            at = b;
        }
    } else {
        apply(g, from, to);
    }
    protect_aliases(g, from, to);
}

pub(crate) fn views_mapped(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    crate::heapfeed::frozen_shown_again(|| {
        let mut others = Vec::new();
        crate::titleviews::aliases_of_range(at, len, usize::MAX, |a| others.push(a));
        others
    });
    let mut g = guards();
    if g.clean.is_empty() {
        return;
    }
    let g = &mut *g;
    crate::titleviews::aliases_of_range(at, len, MANY_VIEWS, |a| {
        let block = a / BLOCK;
        if g.protected.contains(block) && g.clean.remove(block) {
            ALIASES[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });
}

pub(crate) fn read_only_why(at: usize, len: usize) -> u8 {
    if len == 0 {
        return 3;
    }
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    let g = match GUARDS.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return 1,
    };
    if first_missing(&g.protected, first, last) == last {
        return 0;
    }
    let known = |b: usize| {
        g.protected.contains(b) || g.absent.contains(b) || g.views.contains(b) || g.alias.contains_key(&b) || g.alias_of.contains_key(&b)
    };
    if (first..last).all(known) { 2 } else { 3 }
}

fn set_block(block: usize, protection: u32) -> bool {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    let mut old = 0;
    crate::vmcalls::timed(
        || unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, protection, &mut old) },
        |_| crate::vmcalls::Vm::Protect,
    ) != 0
}

fn protect_aliases(g: &mut Guards, from: usize, to: usize) {
    use windows_sys::Win32::System::Memory::PAGE_READONLY;
    for block in from..to {
        if !g.protected.contains(block) {
            continue;
        }
        let aliases = crate::titleviews::aliases_of_block(block * BLOCK);
        if aliases.len() >= MANY_VIEWS {
            ALIASES[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            continue;
        }
        if !aliases.is_empty() && !g.alias_of.contains_key(&block) {
            ALIASES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        for alias in aliases {
            let a = alias / BLOCK;
            let read_only = g.protected.contains(a) || g.alias.contains_key(&a);
            if !read_only && !set_block(a, PAGE_READONLY) {
                continue;
            }
            g.alias.entry(a).or_default().insert(block);
            g.alias_of.entry(block).or_default().insert(a);
        }
    }
}

fn release_aliases(g: &mut Guards, block: usize) -> usize {
    use windows_sys::Win32::System::Memory::PAGE_READWRITE;
    let mut opened = 0;
    for a in g.alias_of.remove(&block).unwrap_or_default() {
        let Some(shown) = g.alias.get_mut(&a) else { continue };
        shown.remove(&block);
        if shown.is_empty() {
            g.alias.remove(&a);
            if !g.protected.contains(a) {
                opened += usize::from(set_block(a, PAGE_READWRITE));
            }
        }
    }
    opened
}

fn uncommitted_end(block: usize) -> usize {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let n = crate::vmcalls::timed(
        || unsafe { VirtualQuery((block * BLOCK) as *const _, &mut info, size_of_val(&info)) },
        |_| crate::vmcalls::Vm::Query,
    );
    if n != 0 && matches!(info.State, MEM_RESERVE | MEM_FREE) {
        (info.BaseAddress as usize).saturating_add(info.RegionSize) / BLOCK
    } else {
        block
    }
}

fn open(g: &mut Guards, start: usize, end: usize) -> bool {
    if start >= end || (g.protected.is_empty() && g.alias.is_empty()) {
        return false;
    }
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    if first + 1 == last && g.alias.is_empty() {
        if g.protected.remove(first) {
            g.clean.remove(first);
            set_block(first, windows_sys::Win32::System::Memory::PAGE_READWRITE);
            return true;
        }
        return false;
    }
    let mut to_open = Vec::new();
    let opened = open_into(g, start, end, &mut to_open);
    open_blocks(to_open);
    opened
}

pub(crate) fn unguarded_then<R>(start: usize, end: usize, f: impl FnOnce() -> R) -> Option<R> {
    let g = guards();
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    let guarded = (!g.protected.is_empty() && (first..last).any(|b| g.protected.contains(b)))
        || g.alias.range(first..last).next().is_some();
    (!guarded).then(f)
}

pub(crate) fn thawing(start: usize, end: usize, f: impl FnOnce()) {
    let mut g = guards();
    open(&mut g, start, end);
    f();
}

pub(crate) fn opening(ranges: impl Iterator<Item = (usize, usize)>) {
    let ranges: Vec<(usize, usize)> = ranges.collect();
    for &(at, len) in &ranges {
        crate::finals::written(at, len, true);
    }
    let ranges = ranges.into_iter();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for (at, len) in ranges {
        crate::heapfeed::frozen_release(at, at.saturating_add(len));
        spans.push((at, at.saturating_add(len)));
    }
    let mut g = guards();
    let mut to_open = Vec::new();
    for (a, b) in spans {
        open_into(&mut g, a, b, &mut to_open);
    }
    open_blocks(to_open);
}

fn open_into(g: &mut Guards, start: usize, end: usize, to_open: &mut Vec<usize>) -> bool {
    if start >= end || (g.protected.is_empty() && g.alias.is_empty()) {
        return false;
    }
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    if first + 1 == last && (g.alias.is_empty() || !g.alias.contains_key(&first)) {
        if g.protected.remove(first) {
            g.clean.remove(first);
            to_open.push(first);
            let _ = release_aliases(g, first);
            return true;
        }
        return false;
    }
    let range = first..last;
    let mut blocks = Vec::new();
    g.protected.for_each_in_range(first, last, |b| blocks.push(b));
    let shown: Vec<usize> = if g.alias.is_empty() {
        Vec::new()
    } else {
        g.alias.range(range).flat_map(|(_, s)| s.iter().copied()).collect()
    };
    let mut opened = false;
    for block in blocks.into_iter().chain(shown) {
        if g.protected.remove(block) {
            g.clean.remove(block);
            to_open.push(block);
            opened = true;
        }
        opened |= release_aliases(g, block) > 0;
    }
    opened
}

fn open_blocks(mut to_open: Vec<usize>) {
    let _zone = leila_tracy::zone!("guards: open blocks");
    use windows_sys::Win32::System::Memory::PAGE_READWRITE;
    if !to_open.is_empty() {
        to_open.sort_unstable();
        to_open.dedup();
        let mut i = 0;
        while i < to_open.len() {
            let mut k = i + 1;
            while k < to_open.len() && to_open[k] == to_open[k - 1] + 1 {
                k += 1;
            }
            if !set_blocks(to_open[i], to_open[k - 1] + 1, PAGE_READWRITE) {
                for &block in &to_open[i..k] {
                    set_block(block, PAGE_READWRITE);
                }
            }
            i = k;
        }
    }
}

fn set_blocks(from: usize, to: usize, protection: u32) -> bool {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    let mut old = 0;
    crate::vmcalls::timed(
        || unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, protection, &mut old) },
        |_| crate::vmcalls::Vm::Protect,
    ) != 0
}

#[must_use]
pub(crate) fn writing(at: usize, len: usize) -> Writing {
    write_begins(at, len);
    Writing(at, len)
}

pub(crate) struct Writing(usize, usize);

impl Drop for Writing {
    fn drop(&mut self) {
        write_told(self.0, self.1);
    }
}

fn write_begins(at: usize, len: usize) {
    crate::heapfeed::frozen_write_begins(at, at.saturating_add(len));
    crate::heapfeed::frozen_release(at, at.saturating_add(len));
    crate::finals::written(at, len, false);
    let end = at.saturating_add(len);
    let mut g = guards();
    open(&mut g, at, end);
    #[cfg(feature = "diagnostics")]
    unobserve(at, end);
}

fn write_told(at: usize, len: usize) {
    crate::heapfeed::frozen_write_ends(at, at.saturating_add(len));
    small_told(at, len);
    crate::texevents::ours(at, len);
    crate::heapfeed::layer_wrote(at, len);
}

pub(crate) fn our_write<R>(at: usize, len: usize, write: impl FnOnce() -> R) -> R {
    crate::finals::written(at, len, true);
    crate::bufobj::layer_writes(at, len);
    let end = at.saturating_add(len);
    #[cfg(feature = "diagnostics")]
    let skip_guards = crate::regions::in_committed_heap(at, len) && !crate::writers::observing();
    #[cfg(not(feature = "diagnostics"))]
    let skip_guards = crate::regions::in_committed_heap(at, len);
    let r = if skip_guards {
        write()
    } else {
        let mut g = loop {
            crate::heapfeed::frozen_release(at, end);
            let g = guards();
            if crate::heapfeed::frozen_clear(at, end) {
                break g;
            }
            drop(g);
            std::hint::spin_loop();
        };
        open(&mut g, at, end);
        #[cfg(feature = "diagnostics")]
        unobserve(at, end);
        let r = write();
        drop(g);
        r
    };
    crate::texevents::ours(at, len);
    crate::heapfeed::layer_wrote(at, len);
    r
}

pub fn kernel_write_begins(at: usize, len: usize) {
    write_begins(at, len);
}

pub fn kernel_wrote(at: usize, len: usize) {
    write_told(at, len);
}

struct Spans {
    next: u64,
    reads: Vec<(u64, usize, usize)>,
    changes: Vec<(u64, usize, usize, bool)>,
    waiting: usize,
}

static SPANS: Mutex<Spans> = Mutex::new(Spans {
    next: 0,
    reads: Vec::new(),
    changes: Vec::new(),
    waiting: 0,
});

static SPANS_LEFT: std::sync::Condvar = std::sync::Condvar::new();

fn spans() -> std::sync::MutexGuard<'static, Spans> {
    SPANS.lock().unwrap_or_else(|e| e.into_inner())
}

fn spans_wait(
    mut s: std::sync::MutexGuard<'static, Spans>,
    what: crate::stall::Doing,
    at: usize,
) -> std::sync::MutexGuard<'static, Spans> {
    let _noted = crate::stall::doing(what, at as u64);
    s.waiting += 1;
    let mut s = SPANS_LEFT.wait(s).unwrap_or_else(|e| e.into_inner());
    s.waiting -= 1;
    s
}

fn meet(a: usize, b: usize, c: usize, d: usize) -> bool {
    a < d && c < b
}

#[repr(align(64))]
struct ActiveChanges(std::sync::atomic::AtomicU32);

static ACTIVE_CHANGES: ActiveChanges = ActiveChanges(std::sync::atomic::AtomicU32::new(0));

const READER_SLOTS: usize = 64;

#[repr(align(64))]
struct ReaderSlot {
    active: std::sync::atomic::AtomicU32,
    claimed: std::sync::atomic::AtomicBool,
}

static READER_SLOTS_TABLE: [ReaderSlot; READER_SLOTS] = [const {
    ReaderSlot {
        active: std::sync::atomic::AtomicU32::new(0),
        claimed: std::sync::atomic::AtomicBool::new(false),
    }
}; READER_SLOTS];

struct ReaderSlotLease(Option<usize>);

impl Drop for ReaderSlotLease {
    fn drop(&mut self) {
        if let Some(idx) = self.0 {
            READER_SLOTS_TABLE[idx].claimed.store(false, std::sync::atomic::Ordering::Release);
        }
    }
}

thread_local! {
    static READER_LEASE: ReaderSlotLease = {
        use std::sync::atomic::Ordering::{AcqRel, Relaxed};
        let mut found = None;
        for (i, slot) in READER_SLOTS_TABLE.iter().enumerate() {
            if slot.claimed.compare_exchange(false, true, AcqRel, Relaxed).is_ok() {
                found = Some(i);
                break;
            }
        }
        ReaderSlotLease(found)
    };
}

#[inline]
fn try_fast_read() -> Option<Reading> {
    use std::sync::atomic::Ordering::{Relaxed, SeqCst};
    let idx = READER_LEASE.try_with(|lease| lease.0).ok().flatten()?;
    let slot = &READER_SLOTS_TABLE[idx];
    if slot.active.load(Relaxed) != 0 {
        return None;
    }
    slot.active.store(1, SeqCst);
    if ACTIVE_CHANGES.0.load(SeqCst) == 0 {
        return Some(Reading {
            inner: ReadingInner::Fast(idx),
            _not_send: std::marker::PhantomData,
        });
    }
    release_fast_slot(idx);
    None
}

#[inline]
fn release_fast_slot(idx: usize) {
    use std::sync::atomic::Ordering::SeqCst;
    READER_SLOTS_TABLE[idx].active.store(0, SeqCst);
    if ACTIVE_CHANGES.0.load(SeqCst) != 0 {
        let s = spans();
        if s.waiting > 0 {
            SPANS_LEFT.notify_all();
        }
    }
}

impl Spans {
    fn read(&mut self, at: usize, end: usize) -> Span {
        self.next += 1;
        self.reads.push((self.next, at, end));
        Span(self.next, false)
    }
}

struct Span(u64, bool);

impl Drop for Span {
    fn drop(&mut self) {
        let mut s = spans();
        if self.1 {
            s.changes.retain(|c| c.0 != self.0);
            ACTIVE_CHANGES.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        } else if let Some(i) = s.reads.iter().position(|r| r.0 == self.0) {
            s.reads.swap_remove(i);
        }
        if s.waiting > 0 {
            SPANS_LEFT.notify_all();
        }
    }
}

pub(crate) static REMAPS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[inline(always)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
fn count_remapping() {
    #[cfg(feature = "diagnostics")]
    REMAPS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[inline(always)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
fn count_remapping_wait(us: u64) {
    #[cfg(feature = "diagnostics")]
    REMAPS[1].fetch_add(us, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = us;
}

#[inline(always)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
fn count_remapping_under_way(us: u64) {
    #[cfg(feature = "diagnostics")]
    REMAPS[2].fetch_add(us, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = us;
}

pub(crate) static VIEW_CALLS: [std::sync::atomic::AtomicU64; 12] = [const { std::sync::atomic::AtomicU64::new(0) }; 12];
static CHANGED: [std::sync::atomic::AtomicUsize; 2] =
    [std::sync::atomic::AtomicUsize::new(usize::MAX), std::sync::atomic::AtomicUsize::new(0)];

#[inline]
fn widen_changed(changed: &[std::sync::atomic::AtomicUsize; 2], at: usize, end: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    if at < changed[0].load(Relaxed) {
        changed[0].fetch_min(at, Relaxed);
    }
    if end > changed[1].load(Relaxed) {
        changed[1].fetch_max(end, Relaxed);
    }
}

#[derive(Clone, Copy)]
pub enum ViewShort {
    Section,
    Place,
    Placeholders,
    Joined,
}

pub fn title_memory_view_short(why: ViewShort, n: usize) {
    #[cfg(feature = "diagnostics")]
    {
        let i = match why {
            ViewShort::Section => 8,
            ViewShort::Place => 9,
            ViewShort::Placeholders => 10,
            ViewShort::Joined => 11,
        };
        VIEW_CALLS[i].fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (why, n);
}
pub(crate) static VIEWS_ALIVE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn title_memory_view_call(map: bool, pages: usize, alive: usize) {
    #[cfg(feature = "diagnostics")]
    {
        use std::sync::atomic::Ordering::Relaxed;
        let i = if map { 0 } else { 2 };
        VIEW_CALLS[i].fetch_add(1, Relaxed);
        VIEW_CALLS[i + 1].fetch_add(pages as u64, Relaxed);
        VIEWS_ALIVE.store(alive as u64, Relaxed);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (map, pages, alive);
}

pub fn title_memory_view_cut(again: usize) {
    #[cfg(feature = "diagnostics")]
    {
        use std::sync::atomic::Ordering::Relaxed;
        VIEW_CALLS[4].fetch_add(1, Relaxed);
        VIEW_CALLS[5].fetch_add(again as u64, Relaxed);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = again;
}

thread_local! {
    static CHANGING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn install_gap() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_gap(info: *mut EXCEPTION_POINTERS) -> i32 {
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        #[cfg(target_arch = "x86_64")]
        if crate::safecopy::is_in_place_rip(unsafe { (*(*info).ContextRecord).Rip }) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        if CHANGING.get() != 0 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        use std::sync::atomic::Ordering::Relaxed;
        let (what, at) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
        const READ: usize = 0;
        const WRITE: usize = 1;
        if (what != READ && what != WRITE) || at < CHANGED[0].load(Relaxed) || at >= CHANGED[1].load(Relaxed) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let held = |s: &Spans| s.changes.iter().any(|c| c.1 <= at && at < c.2);
        let mut s = spans();
        if held(&s) {
            while held(&s) {
                s = spans_wait(s, crate::stall::Doing::Handler, at);
            }
            drop(s);
            #[cfg(feature = "diagnostics")]
            VIEW_CALLS[6].fetch_add(1, Relaxed);
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        let again = accessible(at, what == WRITE);
        drop(s);
        if again {
            #[cfg(feature = "diagnostics")]
            VIEW_CALLS[7].fetch_add(1, Relaxed);
            EXCEPTION_CONTINUE_EXECUTION
        } else {
            EXCEPTION_CONTINUE_SEARCH
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_gap));
    });
}

pub struct Remapping {
    _held: Span,
    #[cfg(feature = "diagnostics")]
    since: std::time::Instant,
}

impl Drop for Remapping {
    fn drop(&mut self) {
        #[cfg(feature = "diagnostics")]
        count_remapping_under_way(self.since.elapsed().as_micros() as u64);
        CHANGING.set(CHANGING.get().saturating_sub(1));
    }
}

pub fn title_memory_remapping(at: usize, len: usize) -> Remapping {
    install_gap();
    crate::heapfeed::frozen_release(at, at.saturating_add(len));
    let end = at.saturating_add(len);
    widen_changed(&CHANGED, at, end);
    CHANGING.set(CHANGING.get() + 1);
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let held = {
        let mut s = spans();
        s.next += 1;
        let id = s.next;
        s.changes.push((id, at, end, false));
        ACTIVE_CHANGES.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        while s.reads.iter().any(|r| meet(r.1, r.2, at, end))
            || s.changes.iter().any(|c| c.3 && meet(c.1, c.2, at, end))
            || READER_SLOTS_TABLE
                .iter()
                .any(|r| r.active.load(std::sync::atomic::Ordering::SeqCst) != 0)
        {
            s = spans_wait(s, crate::stall::Doing::ChangeWait, at);
        }
        if let Some(c) = s.changes.iter_mut().find(|c| c.0 == id) {
            c.3 = true;
        }
        Span(id, true)
    };
    crate::heapfeed::frozen_release(at, end);
    #[cfg(feature = "diagnostics")]
    {
        count_remapping();
        count_remapping_wait(started.elapsed().as_micros() as u64);
    }
    Remapping {
        _held: held,
        #[cfg(feature = "diagnostics")]
        since: std::time::Instant::now(),
    }
}

enum ReadingInner {
    Fast(usize),
    Slow(#[allow(dead_code)] Span),
}

impl Drop for ReadingInner {
    fn drop(&mut self) {
        if let ReadingInner::Fast(idx) = *self {
            release_fast_slot(idx);
        }
    }
}

pub struct Reading {
    #[allow(dead_code)]
    inner: ReadingInner,
    _not_send: std::marker::PhantomData<*const ()>,
}

pub fn title_memory_reading(at: usize, len: usize) -> Reading {
    let end = at.saturating_add(len);
    let mut s = spans();
    while s.changes.iter().any(|c| meet(c.1, c.2, at, end)) {
        s = spans_wait(s, crate::stall::Doing::ReadingWait, at);
    }
    Reading {
        inner: ReadingInner::Slow(s.read(at, end)),
        _not_send: std::marker::PhantomData,
    }
}

pub fn title_memory_reading_now(at: usize, len: usize) -> Option<Reading> {
    if let Some(fast) = try_fast_read() {
        return Some(fast);
    }
    let end = at.saturating_add(len);
    let mut s = spans();
    if s.changes.iter().any(|c| meet(c.1, c.2, at, end)) {
        return None;
    }
    Some(Reading {
        inner: ReadingInner::Slow(s.read(at, end)),
        _not_send: std::marker::PhantomData,
    })
}

pub fn title_memory_remapped(at: usize, len: usize) {
    crate::finals::remapped(at, len);
    #[cfg(feature = "diagnostics")]
    let _counted = crate::vmcalls::remapped(len);
    unguarded(at, len);
}

pub fn title_memory_view_again(at: usize, len: usize) {
    unguarded(at, len);
}

fn unguarded(at: usize, len: usize) {
    crate::titleviews::views_gone(at, len);
    if len == 0 {
        return;
    }
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    let range = first..last;
    #[cfg(feature = "diagnostics")]
    if crate::writers::observing() {
        OBSERVED.lock().unwrap_or_else(|e| e.into_inner()).retain(|block, _| !range.contains(block));
    }
    let mut g = guards();
    if first + 1 == last {
        g.absent.remove(first);
        g.views.remove(first);
        if !g.hot.is_empty() {
            g.hot.remove(&first);
        }
        if !g.guarded_at.is_empty() {
            g.guarded_at.remove(&first);
        }
        if g.protected.remove(first) {
            g.clean.remove(first);
            let _opened = release_aliases(&mut g, first);
            #[cfg(feature = "diagnostics")]
            crate::vmcalls::aliases_released(_opened);
        }
        if !g.alias.is_empty()
            && let Some(shown) = g.alias.remove(&first)
        {
            for block in shown {
                if let Some(set) = g.alias_of.get_mut(&block) {
                    set.remove(&first);
                    if set.is_empty() {
                        g.alias_of.remove(&block);
                    }
                }
            }
        }
        return;
    }
    g.absent.remove_range(first, last);
    g.views.remove_range(first, last);
    if !g.hot.is_empty() || !g.guarded_at.is_empty() {
        let gone: Vec<usize> = g.hot.range(range.clone()).map(|(&b, _)| b).collect();
        for block in gone {
            g.hot.remove(&block);
        }
        let gone: Vec<usize> = g.guarded_at.range(range.clone()).map(|(&b, _)| b).collect();
        for block in gone {
            g.guarded_at.remove(&block);
        }
    }
    if !g.protected.is_empty() {
        if g.alias_of.is_empty() {
            g.protected.remove_range(first, last);
            g.clean.remove_range(first, last);
        } else {
            let mut blocks = Vec::new();
            g.protected.for_each_in_range(first, last, |b| blocks.push(b));
            g.protected.remove_range(first, last);
            g.clean.remove_range(first, last);
            for block in blocks {
                let _opened = release_aliases(&mut g, block);
                #[cfg(feature = "diagnostics")]
                crate::vmcalls::aliases_released(_opened);
            }
        }
    }
    if !g.alias.is_empty() {
        let aliases: Vec<usize> = g.alias.range(range).map(|(&a, _)| a).collect();
        for a in aliases {
            for block in g.alias.remove(&a).unwrap_or_default() {
                if let Some(set) = g.alias_of.get_mut(&block) {
                    set.remove(&a);
                    if set.is_empty() {
                        g.alias_of.remove(&block);
                    }
                }
            }
        }
    }
}

static HANDLER_INSTALLED: AtomicBool = AtomicBool::new(false);

fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_write(info: *mut EXCEPTION_POINTERS) -> i32 {
        let r = unsafe { &*(*info).ExceptionRecord };
        const WRITE: usize = 1;
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || r.NumberParameters < 2
            || r.ExceptionInformation[0] != WRITE
        {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        #[cfg(target_arch = "x86_64")]
        if crate::safecopy::is_in_place_rip(unsafe { (*(*info).ContextRecord).Rip }) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let at = r.ExceptionInformation[1];
        let _noted = crate::stall::doing(crate::stall::Doing::Handler, at as u64);
        if crate::heapfeed::frozen_faulted(at) {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        let mut g = guards();
        #[cfg(feature = "diagnostics")]
        let observed = unobserve(at, at + 1);
        if open(&mut g, at, at + 1) {
            faulted(&mut g, at / BLOCK);
            crate::faultlog::guarded_write();
            drop(g);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::GuardFaults, 1);
            #[cfg(feature = "diagnostics")]
            {
                *FAULTED.lock().unwrap_or_else(|e| e.into_inner()).entry(at / BLOCK).or_insert(0) += 1;
                crate::writers::fault(unsafe { (*info).ContextRecord }, at);
            }
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        #[cfg(feature = "diagnostics")]
        if observed {
            drop(g);
            crate::writers::fault(unsafe { (*info).ContextRecord }, at);
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        if writable(at) {
            EXCEPTION_CONTINUE_EXECUTION
        } else {
            EXCEPTION_CONTINUE_SEARCH
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_write));
        HANDLER_INSTALLED.store(true, Ordering::Release);
    });
}

#[cfg(feature = "diagnostics")]
static OBSERVED: Mutex<BTreeMap<usize, u32>> = Mutex::new(BTreeMap::new());

#[cfg(feature = "diagnostics")]
pub(crate) fn observe(start: usize, end: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    if !crate::writers::observing() || start >= end {
        return;
    }
    let g = guards();
    let mut observed = OBSERVED.lock().unwrap_or_else(|e| e.into_inner());
    for block in start / BLOCK..end.div_ceil(BLOCK) {
        if g.protected.contains(block) || g.absent.contains(block) || g.views.contains(block) || observed.contains_key(&block) {
            continue;
        }
        let mut old = 0;
        if unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READONLY, &mut old) } == 0 {
            continue;
        }
        if old == PAGE_READWRITE {
            observed.insert(block, old);
        } else {
            unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
        }
    }
}

#[cfg(feature = "diagnostics")]
fn unobserve(start: usize, end: usize) -> bool {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    if !crate::writers::observing() {
        return false;
    }
    let mut observed = OBSERVED.lock().unwrap_or_else(|e| e.into_inner());
    let blocks: Vec<(usize, u32)> = observed.range(start / BLOCK..end.div_ceil(BLOCK)).map(|(&b, &p)| (b, p)).collect();
    for &(block, protection) in &blocks {
        observed.remove(&block);
        let mut old = 0;
        unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, protection, &mut old) };
    }
    !blocks.is_empty()
}

#[cfg(feature = "diagnostics")]
static FAULTED: Mutex<std::collections::BTreeMap<usize, u64>> = Mutex::new(std::collections::BTreeMap::new());

fn accessible(at: usize, write: bool) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READONLY, PAGE_READWRITE,
        VirtualQuery,
    };
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    let can = match info.Protect {
        PAGE_READWRITE | PAGE_EXECUTE_READWRITE => true,
        PAGE_READONLY | PAGE_EXECUTE_READ => !write,
        _ => false,
    };
    n != 0 && info.State == MEM_COMMIT && can
}

pub(crate) fn writable(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
    };
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0 && info.State == MEM_COMMIT && info.Protect == PAGE_READWRITE
}

#[cfg(feature = "diagnostics")]
pub(crate) mod calls {
    use std::collections::{BTreeSet, HashMap};
    use std::sync::Mutex;

    use super::PAGE;

    static CALLS: Mutex<Option<HashMap<(u8, usize, usize, bool), u64>>> = Mutex::new(None);

    type Covered = HashMap<(usize, usize), (BTreeSet<(usize, usize)>, bool)>;
    static COVERED: Mutex<Option<Covered>> = Mutex::new(None);

    const SPANS: usize = 4;

    pub(super) fn note(site: u8, first: usize, last: usize, failed: bool) {
        let mut map = CALLS.lock().unwrap_or_else(|e| e.into_inner());
        *map.get_or_insert_with(HashMap::new).entry((site, first, last, failed)).or_insert(0) += 1;
    }

    pub(super) fn covered(first: usize, last: usize, start: usize, end: usize) {
        let mut map = COVERED.lock().unwrap_or_else(|e| e.into_inner());
        let (spans, more) = map.get_or_insert_with(HashMap::new).entry((first, last)).or_default();
        if spans.len() < SPANS || spans.contains(&(start, end)) {
            spans.insert((start, end));
        } else {
            *more = true;
        }
    }

    pub(super) fn covering(ahead: &[(usize, usize)], ranges: &[(usize, usize)]) {
        for &(start, end) in ranges {
            if start >= end {
                continue;
            }
            let (first, last) = (start / PAGE, end.div_ceil(PAGE));
            if let Some(&(a, b)) = ahead.iter().find(|&&(a, b)| a <= first && last <= b) {
                covered(a, b, start, end);
            }
        }
    }

    fn span_words(start: usize, end: usize) -> String {
        let at = format!("{start:#x}+{:#x}", end - start);
        match crate::bufobj::seen::holding(start) {
            Some(d) if d.start == start && d.len == end - start => format!("{at}, the creation of {}", d.words()),
            Some(d) => format!("{at}, in the creation of {}", d.words()),
            None => format!("{at}, in no creation"),
        }
    }

    pub(crate) fn report(frames: f64) {
        let Some(map) = CALLS.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        let covered = COVERED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let total: u64 = map.values().sum();
        let mut rows: Vec<_> = map.into_iter().collect();
        rows.sort_by_key(|&(k, n)| (std::cmp::Reverse(n), k));
        let distinct = rows.len();
        let words: Vec<String> = rows
            .iter()
            .take(16)
            .map(|&((site, first, last, failed), n)| {
                let (start, len) = (first * PAGE, (last - first) * PAGE);
                let copies = match covered.get(&(first, last)) {
                    Some((spans, more)) if !spans.is_empty() => format!(
                        "copies {}{}",
                        spans.iter().map(|&(a, b)| span_words(a, b)).collect::<Vec<_>>().join(" | "),
                        if *more { " | and others" } else { "" },
                    ),
                    _ => "no copy named".to_owned(),
                };
                format!(
                    "{:.2} a frame {start:#x}+{len:#x} {} ({}{}; {copies})",
                    n as f64 / frames,
                    if site == 0 { "in the submission's one asking" } else { "by a refresh alone" },
                    crate::regions::describe(crate::regions::base_of(start)),
                    if failed { ", refused by the kernel" } else { "" },
                )
            })
            .collect();
        tracing::debug!(
            "  write watch calls by the range asked, per frame {:.1} over {distinct} distinct ranges; the most asked: {}",
            total as f64 / frames,
            words.join("; "),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_guards() -> Guards {
        Guards {
            protected: PageBits::new(),
            clean: PageBits::new(),
            absent: PageBits::new(),
            alias: BTreeMap::new(),
            alias_of: BTreeMap::new(),
            views: PageBits::new(),
            guarded_at: BTreeMap::new(),
            hot: BTreeMap::new(),
        }
    }

    fn bits(set: &BTreeSet<usize>) -> PageBits {
        let mut out = PageBits::new();
        for &b in set {
            out.insert(b);
        }
        out
    }

    #[test]
    fn small_pages_are_told_apart_by_the_asking_that_found_them() {
        let k = |page: usize| page * KERNEL_PAGE;
        let mut small = SmallPages::new();
        let mut runs = Vec::new();
        small.after(0, 3, 40, &mut runs);
        assert_eq!(runs, [(k(3), k(40))]);
        small.note([k(3), k(15), k(16), k(39)]);
        let mine = small.asked;
        small.after(mine, 3, 40, &mut runs);
        assert!(runs.is_empty());
        small.note([k(15), k(16), k(41)]);
        small.note([k(20)]);
        small.after(mine, 3, 40, &mut runs);
        assert_eq!(runs, [(k(15), k(17)), (k(20), k(21))]);
        small.after(mine, 16, 20, &mut runs);
        assert_eq!(runs, [(k(16), k(17))]);
        small.after(small.asked, 0, 64, &mut runs);
        assert!(runs.is_empty());
        small.after(mine, 5, 5, &mut runs);
        assert!(runs.is_empty());
        let before = small.asked;
        small.note(kernel_pages(k(30) + 100, KERNEL_PAGE));
        small.after(before, 0, 64, &mut runs);
        assert_eq!(runs, [(k(30), k(32))]);
        assert_eq!(kernel_pages(k(7), KERNEL_PAGE).collect::<Vec<_>>(), [k(7)]);
        assert_eq!(kernel_pages(k(7), 0).count(), 0);
    }

    #[test]
    fn pages_no_asking_can_answer_for_are_always_told() {
        let k = |page: usize| page * KERNEL_PAGE;
        let mut small = SmallPages::new();
        let mut runs = Vec::new();
        insert_ahead_run(&mut small.unsure, 10, 12);
        insert_ahead_run(&mut small.unsure, 30, 31);
        small.note([k(9), k(20)]);
        for _ in 0..3 {
            let now = small.asked;
            small.after(now, 0, 64, &mut runs);
            assert_eq!(runs, [(k(10), k(12)), (k(30), k(31))]);
            small.after(now, 11, 30, &mut runs);
            assert_eq!(runs, [(k(11), k(12))]);
            small.after(now, 12, 30, &mut runs);
            assert!(runs.is_empty());
            small.note([]);
        }
        small.note([k(9), k(20), k(31)]);
        small.after(small.asked - 1, 0, 64, &mut runs);
        assert_eq!(runs, [(k(9), k(12)), (k(20), k(21)), (k(30), k(32))]);
        kernel_writes_later(0x5000_0000, 1 << 20);
        assert!(journal_read().small.unsure.is_empty());
    }

    #[test]
    fn ranges_near_each_other_are_one_question() {
        assert_eq!(near_runs(&[]), []);
        let far = 40 + NEAR + 1;
        assert_eq!(
            near_runs(&[(0, 10), (2, 5), (10 + NEAR, 40), (far, far + 1)]),
            [(0, 40, 3), (far, far + 1, 1)]
        );
    }

    #[test]
    fn many_ranges_are_answered_by_one_call() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        let len = 100 * KERNEL_PAGE;
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as *mut u8;
        assert!(!at.is_null());
        let page = |n: usize| at as usize + n * KERNEL_PAGE;
        let write = |n: usize| unsafe { at.add(n * KERNEL_PAGE + 9).write_volatile(1) };
        let plain = vec![0u8; 3 * KERNEL_PAGE];
        let ask = |since: [u64; 3]| {
            let of = |start, end, since| Question { start, end, since, answer: Answered::NotAsked };
            let mut questions = vec![
                of(page(90), page(91), 0),
                of(page(4), page(9) - 7, since[1]),
                of(page(0) + 3, page(4) + 5, since[0]),
                of(page(40), page(60), since[2]),
                of(plain.as_ptr() as usize, plain.as_ptr() as usize + 2 * KERNEL_PAGE, 0),
            ];
            let calls = changed_in(&mut questions, 2 * KERNEL_PAGE).0;
            questions.retain(|q| q.start != plain.as_ptr() as usize || {
                assert_eq!(q.answer, Answered::Refused);
                false
            });
            assert!(questions.windows(2).all(|q| q[0].start <= q[1].start));
            assert_eq!(questions[3].answer, Answered::NotAsked);
            assert_eq!(calls, 3);
            let mut answers = questions[..3].iter().map(|q| match &q.answer {
                Answered::Pages(now, runs) => (*now, runs.clone()),
                other => panic!("{other:?}"),
            });
            [answers.next().unwrap(), answers.next().unwrap(), answers.next().unwrap()]
        };
        let first = ask([0; 3]);
        assert_eq!(first.each_ref().map(|a| a.1.clone()), [
            vec![(page(0), page(5))],
            vec![(page(4), page(9))],
            vec![(page(40), page(60))]
        ]);
        let mut since = first.map(|a| a.0);
        for n in [4, 7, 20, 41, 59, 60] {
            write(n);
        }
        let mut runs = Vec::new();
        changed_since(page(41), page(42), 0, &mut runs).unwrap();
        for want in [[vec![(page(4), page(5))], vec![(page(4), page(5)), (page(7), page(8))], vec![(page(41), page(42)), (page(59), page(60))]], [vec![], vec![], vec![]]] {
            let got = ask(since);
            assert_eq!(got.each_ref().map(|a| a.1.clone()), want);
            since = got.map(|a| a.0);
        }
        unsafe { VirtualFree(at.cast(), 0, MEM_RELEASE) };
    }

    #[test]
    fn the_kernel_names_the_pages_written_since_the_last_asking() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        let len = 40 * KERNEL_PAGE;
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as *mut u8;
        assert!(!at.is_null());
        let base = at as usize;
        let page = |n: usize| base + n * KERNEL_PAGE;
        let mut runs = Vec::new();
        let write = |n: usize| unsafe { at.add(n * KERNEL_PAGE + 9).write_volatile(0) };
        (0..40).for_each(write);
        let (first, told) = changed_since(base + 16, base + len - 16, 0, &mut runs).unwrap();
        assert_eq!((runs.as_slice(), told), (&[(base, base + len)][..], 40));
        let (second, told) = changed_since(base, base + len, first, &mut runs).unwrap();
        assert!(runs.is_empty() && told == 0 && second > first);
        for n in [5, 6, 30] {
            write(n);
        }
        unsafe { at.add(20 * KERNEL_PAGE).read_volatile() };
        let (third, _) = changed_since(base, page(20), second, &mut runs).unwrap();
        assert_eq!(runs, [(page(5), page(7))]);
        let (_, told) = changed_since(base, base + len, second, &mut runs).unwrap();
        assert_eq!((runs.as_slice(), told), (&[(page(5), page(7)), (page(30), page(31))][..], 1));
        changed_since(base, page(20), third, &mut runs).unwrap();
        assert!(runs.is_empty());
        unsafe { VirtualFree(at.cast(), 0, MEM_RELEASE) };
        let plain = vec![0u8; 3 * KERNEL_PAGE];
        assert!(changed_since(plain.as_ptr() as usize, plain.as_ptr() as usize + 100, 0, &mut runs).is_none());
    }

    #[test]
    fn asked_any_matches_asked_without_allocating() {
        let p = |page: usize| page * PAGE;
        let mut written = BTreeMap::new();
        written.insert(2usize, 7u64);
        written.insert(4usize, 9u64);
        let ahead = vec![(1usize, 5usize)];
        let predicate = |page: usize, write: u64| page == 4 && write > 8;

        assert_eq!(asked_any_in(&written, &ahead, p(1), p(5), predicate), Some(true));
        assert_eq!(
            asked_any_in(&written, &ahead, p(1), p(4), predicate),
            Some(false),
            "page 4 is outside [p(1), p(4))"
        );
        assert_eq!(asked_any_in(&written, &ahead, p(0), p(2), predicate), None);
        assert_eq!(asked_any_in(&written, &ahead, p(3), p(3), predicate), None);
        assert_eq!(asked_any_in(&written, &ahead, p(3), p(3) + 1, predicate), Some(false));
    }

    #[test]
    fn normalize_ahead_and_ahead_covers_match_page_union() {
        let mut ahead = Vec::new();
        normalize_ahead(&mut ahead);
        assert!(ahead.is_empty());
        assert!(!ahead_covers(&ahead, 0, 1));
        assert!(!ahead_covers(&ahead, 0, 0));

        let mut ahead = vec![(20, 30), (5, 10), (10, 15), (7, 12), (25, 40), (50, 55)];
        normalize_ahead(&mut ahead);
        assert_eq!(ahead, vec![(5, 15), (20, 40), (50, 55)]);

        assert!(ahead_covers(&ahead, 5, 15));
        assert!(ahead_covers(&ahead, 8, 12));
        assert!(ahead_covers(&ahead, 20, 40));
        assert!(ahead_covers(&ahead, 50, 55));
        assert!(!ahead_covers(&ahead, 4, 10));
        assert!(!ahead_covers(&ahead, 14, 16));
        assert!(!ahead_covers(&ahead, 15, 20));
        assert!(!ahead_covers(&ahead, 54, 56));
        assert!(ahead_covers(&ahead, 5, 5));
        assert!(ahead_covers(&ahead, 15, 15));
        assert!(!ahead_covers(&ahead, 16, 16));
        assert!(!ahead_covers(&ahead, 0, 0));
        assert!(!ahead_covers(&ahead, 12, 8));
        assert!(!ahead_covers(&ahead, 20, 19));
        assert!(!ahead_covers(&ahead, 4, 5));
        assert!(!ahead_covers(&ahead, 15, 16));
        assert!(!ahead_covers(&ahead, 4, 6));
        assert!(!ahead_covers(&ahead, 14, 16));
        assert!(!ahead_covers(&ahead, 19, 21));
        assert!(!ahead_covers(&ahead, 39, 41));
        assert!(ahead_covers(&ahead, 8, 12));
        assert!(ahead_covers(&ahead, 5, 15));
        assert!(!ahead_covers(&ahead, 14, 21));

        let max = usize::MAX;
        let mut hi = vec![(max - 20, max - 10), (max - 10, max), (max - 15, max - 5)];
        normalize_ahead(&mut hi);
        assert_eq!(hi, vec![(max - 20, max)]);
        assert!(ahead_covers(&hi, max - 20, max));
        assert!(ahead_covers(&hi, max - 1, max));
        assert!(ahead_covers(&hi, max, max));
        assert!(!ahead_covers(&hi, max - 21, max));
        assert!(!ahead_covers(&hi, max, max - 1));
        let hi_set: BTreeSet<usize> = (max - 4..max).collect();
        let mut hi_bits = bits(&hi_set);
        assert_eq!(first_missing(&hi_bits, max - 4, max), max);
        assert_eq!(missing_runs(&hi_bits, max - 4, max), Vec::new());
        hi_bits.remove(max - 2);
        assert_eq!(first_missing(&hi_bits, max - 4, max), max - 2);
        assert_eq!(missing_runs(&hi_bits, max - 4, max), vec![(max - 2, max - 1)]);
        assert_eq!(first_missing(&hi_bits, max, max), max);
        assert_eq!(missing_runs(&hi_bits, max, max), Vec::new());

        let mut seed = 0x5EED_CAFE_1234_5678u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..500 {
            let mut covered = [false; 128];
            let mut raw = Vec::new();
            let mut incremental = Vec::new();
            let count = (next() % 16) as usize;
            for _ in 0..count {
                let a = (next() % 120) as usize;
                let len = 1 + (next() % 16) as usize;
                let b = (a + len).min(128);
                raw.push((a, b));
                insert_ahead_run(&mut incremental, a, b);
                for slot in &mut covered[a..b] {
                    *slot = true;
                }
            }
            let mut norm = raw;
            normalize_ahead(&mut norm);
            assert_eq!(incremental, norm);
            for w in norm.windows(2) {
                assert!(w[0].0 < w[0].1);
                assert!(w[0].1 < w[1].0);
            }
            for _ in 0..64 {
                let a = (next() % 128) as usize;
                let b = (a + 1 + (next() % 20) as usize).min(128);
                let expected = covered[a..b].iter().all(|&c| c);
                assert_eq!(ahead_covers(&norm, a, b), expected, "norm={norm:?} query=({a},{b})");
            }
        }
    }

    #[test]
    fn ask_once_uncovered_normalizes_incrementally_and_counts_kernel_asks() {
        let p = |page: usize| page * PAGE;

        let mut ahead = Vec::new();
        let mut asks = 0usize;
        let added = ask_once_uncovered(
            &mut ahead,
            &[(p(10), p(20)), (p(20), p(30)), (p(15), p(25))],
            |_| false,
            |_, _| {
                asks += 1;
                true
            },
        );
        assert_eq!(ahead, vec![(10, 30)]);
        assert_eq!(asks, 2);
        assert_eq!(added, vec![(10, 20), (20, 30)]);

        let mut ahead = Vec::new();
        let mut asks = 0usize;
        let added = ask_once_uncovered(
            &mut ahead,
            &[(p(10), p(22)), (p(18), p(30)), (p(12), p(28))],
            |_| false,
            |_, _| {
                asks += 1;
                true
            },
        );
        assert_eq!(ahead, vec![(10, 30)]);
        assert_eq!(asks, 2);
        assert_eq!(added, vec![(10, 22), (18, 30)]);

        let mut ahead = vec![(100, 110)];
        let mut asks = 0usize;
        let mut views = 0usize;
        let added = ask_once_uncovered(
            &mut ahead,
            &[
                (p(50), p(50)),
                (p(60), p(55)),
                (p(102), p(108)),
                (p(40), p(50)),
                (p(42), p(48)),
                (p(10), p(20)),
                (p(70), p(75)),
                (p(110), p(120)),
                (p(105), p(115)),
                (p(200), p(210)),
            ],
            |first| {
                if first == 70 {
                    views += 1;
                    true
                } else {
                    false
                }
            },
            |first, _last| {
                asks += 1;
                first != 200
            },
        );
        assert_eq!(ahead, vec![(10, 20), (40, 50), (100, 120)]);
        assert_eq!(views, 1);
        assert_eq!(asks, 4);
        assert_eq!(added, vec![(40, 50), (10, 20), (110, 120)]);

        let mut ahead = Vec::new();
        let mut asks = 0usize;
        let top_start = usize::MAX - 2 * PAGE + 1;
        let added = ask_once_uncovered(
            &mut ahead,
            &[(top_start, usize::MAX)],
            |_| false,
            |_, _| {
                asks += 1;
                true
            },
        );
        assert_eq!(asks, 1);
        let expected_pair = (top_start / PAGE, usize::MAX.div_ceil(PAGE));
        assert_eq!(ahead, vec![expected_pair]);
        assert_eq!(added, vec![expected_pair]);
        assert!(ahead_covers(&ahead, expected_pair.0, expected_pair.1));
    }

    #[test]
    fn only_committed_memory_that_is_no_view_is_other_memory() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_FREE, MEM_MAPPED, MEM_PRIVATE, MEM_RESERVE};
        assert_eq!(piece_of(MEM_COMMIT, MEM_MAPPED), Piece::View);
        assert_eq!(piece_of(MEM_COMMIT, MEM_PRIVATE), Piece::Other);
        assert_eq!(piece_of(MEM_RESERVE, MEM_MAPPED), Piece::Hole);
        assert_eq!(piece_of(MEM_RESERVE, MEM_PRIVATE), Piece::Hole);
        assert_eq!(piece_of(MEM_FREE, 0), Piece::Hole);
    }

    #[test]
    fn a_block_with_a_page_of_other_memory_in_it_is_other_memory() {
        let b = BLOCK;
        let regions = [(10 * b, 12 * b, Piece::View), (12 * b, 14 * b, Piece::Other), (14 * b, 16 * b, Piece::View)];
        assert_eq!(block_runs(10, 16, &regions), [(10, 12, Piece::View), (12, 14, Piece::Other), (14, 16, Piece::View)]);
        let regions = [(10 * b, 11 * b + 4096, Piece::View), (11 * b + 4096, 13 * b, Piece::Other)];
        assert_eq!(block_runs(10, 13, &regions), [(10, 11, Piece::View), (11, 13, Piece::Other)]);
        let regions = [(10 * b, 10 * b + 4096, Piece::Hole), (10 * b + 4096, 11 * b, Piece::View)];
        assert_eq!(block_runs(10, 12, &regions), [(10, 11, Piece::View), (11, 12, Piece::Hole)]);
        assert_eq!(block_runs(10, 12, &[(0, 100 * b, Piece::View)]), [(10, 12, Piece::View)]);
        assert_eq!(block_runs(10, 10, &[]), []);
    }

    #[test]
    fn a_run_from_a_view_into_other_memory_guards_the_view_alone() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION,
            MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFileEx, PAGE_READONLY, PAGE_READWRITE, UnmapViewOfFile, VirtualAlloc,
            VirtualFree, VirtualQuery,
        };
        let half = 4 * BLOCK;
        let protection = |at: usize| {
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
            info.Protect
        };
        unsafe {
            let mapping =
                CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, half as u32, std::ptr::null());
            assert!(!mapping.is_null());
            let mut placed = None;
            for _ in 0..64 {
                let base = VirtualAlloc(std::ptr::null(), 2 * half, MEM_RESERVE, PAGE_READWRITE) as usize;
                assert_ne!(base, 0);
                VirtualFree(base as *mut _, 0, MEM_RELEASE);
                let view = MapViewOfFileEx(mapping, FILE_MAP_ALL_ACCESS, 0, 0, half, base as *const _);
                if view.Value.is_null() {
                    continue;
                }
                let other = VirtualAlloc((base + half) as *const _, half, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
                if other.is_null() {
                    UnmapViewOfFile(view);
                    continue;
                }
                placed = Some(base);
                break;
            }
            let base = placed.expect("a view with an allocation right behind it");
            let first = base / BLOCK;
            assert_eq!(pieces(first, first + 8), [(first, first + 4, Piece::View), (first + 4, first + 8, Piece::Other)]);

            let mut g = empty_guards();
            protect_views(&mut g, first, first + 8);
            let mut protected = Vec::new();
            g.protected.for_each_in_range(first, first + 8, |b| protected.push(b));
            assert_eq!(protected, (first..first + 4).collect::<Vec<_>>());
            for b in first..first + 8 {
                assert_eq!(g.clean.contains(b), g.protected.contains(b), "clean/protected differ at {b}");
            }
            assert!(g.absent.is_empty());
            assert_eq!(protection(base), PAGE_READONLY);
            assert_eq!(protection(base + half), PAGE_READWRITE);
            ((base + half) as *mut u8).write_volatile(1);

            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: base as *mut _ });
            VirtualFree((base + half) as *mut _, 0, MEM_RELEASE);
            CloseHandle(mapping);
        }
    }

    #[test]
    fn first_missing_and_missing_runs_match_reference() {
        let full_set: BTreeSet<usize> = (100..200).collect();
        let full = bits(&full_set);
        assert_eq!(first_missing(&full, 100, 200), 200);
        let runs = missing_runs(&full, 100, 200);
        assert!(runs.is_empty());
        assert_eq!(runs.capacity(), 0);

        assert_eq!(first_missing(&full, 150, 150), 150);
        assert_eq!(first_missing(&full, 160, 150), 150);
        assert_eq!(missing_runs(&full, 150, 150).capacity(), 0);
        assert_eq!(missing_runs(&full, 160, 150).capacity(), 0);

        let mut seed = 0xDEAD_BEEF_9876_5432u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..500 {
            let mut set = BTreeSet::new();
            let density = (next() % 101) as usize;
            for b in 0..128usize {
                if ((next() % 100) as usize) < density {
                    set.insert(b);
                }
            }
            let page_bits = bits(&set);
            let first = (next() % 128) as usize;
            let last = first + (next() % (129 - first) as u64) as usize;
            let expected_first = (first..last).find(|b| !set.contains(b)).unwrap_or(last);
            assert_eq!(first_missing(&page_bits, first, last), expected_first);

            let runs = missing_runs(&page_bits, first, last);
            let mut expanded = Vec::new();
            for &(a, b) in &runs {
                assert!(a < b);
                expanded.extend(a..b);
            }
            for w in runs.windows(2) {
                assert!(w[0].1 < w[1].0, "runs must be non-adjacent: {runs:?}");
            }
            let expected_missing: Vec<usize> = (first..last).filter(|b| !set.contains(b)).collect();
            assert_eq!(expanded, expected_missing);
            if expected_missing.is_empty() {
                assert_eq!(runs.capacity(), 0);
            }
        }
    }

    #[test]
    fn open_into_single_block_and_multi_block_match() {
        let mut g = empty_guards();
        let mut to_open = Vec::new();
        assert!(!open_into(&mut g, 4 * BLOCK, 5 * BLOCK, &mut to_open));
        assert!(to_open.is_empty());

        g.protected.insert_range(4, 7);
        g.clean.insert_range(4, 7);
        assert!(open_into(&mut g, 5 * BLOCK + 128, 5 * BLOCK + 129, &mut to_open));
        assert_eq!(to_open, vec![5]);
        assert!(!g.protected.contains(5));
        assert!(!g.clean.contains(5));
        assert!(g.protected.contains(4) && g.protected.contains(6));

        to_open.clear();
        assert!(!open_into(&mut g, 5 * BLOCK, 5 * BLOCK + 1, &mut to_open));
        assert!(to_open.is_empty());

        g.protected.insert(10);
        g.clean.insert(10);
        g.protected.insert(20);
        g.clean.insert(20);
        g.alias.entry(20).or_default().insert(10);
        g.alias_of.entry(10).or_default().insert(20);
        to_open.clear();
        assert!(open_into(&mut g, 20 * BLOCK, 20 * BLOCK + 1, &mut to_open));
        assert!(to_open.contains(&20));
        assert!(to_open.contains(&10));
        assert!(!g.protected.contains(10));
        assert!(!g.protected.contains(20));
        assert!(g.alias.is_empty());
        assert!(g.alias_of.is_empty());
    }

    #[test]
    #[ignore = "manual release benchmark"]
    fn benchmark_watch_clean_guard_and_ahead_bsearch() {
        use std::hint::black_box;
        use std::time::Instant;

        const BLOCKS: usize = 2_784;
        const ITERS_GUARD: usize = 20_000;
        let clean_all_set: BTreeSet<usize> = (0..BLOCKS).collect();
        let clean_all = bits(&clean_all_set);
        let mut clean_sparse_set = clean_all_set.clone();
        clean_sparse_set.remove(&10);
        clean_sparse_set.remove(&1_392);
        clean_sparse_set.remove(&2_780);
        let clean_sparse = bits(&clean_sparse_set);

        let old_guard_scan = |set: &BTreeSet<usize>| -> usize {
            let clean: Vec<usize> = set.range(0..BLOCKS).copied().collect();
            let mut next_clean = 0;
            let mut dirty = 0usize;
            for block in 0..=BLOCKS {
                while next_clean < clean.len() && clean[next_clean] < block {
                    next_clean += 1;
                }
                let is_clean = next_clean < clean.len() && clean[next_clean] == block;
                if block < BLOCKS && !is_clean {
                    dirty += 1;
                }
            }
            dirty
        };

        let t0 = Instant::now();
        let mut old_clean_sum = 0usize;
        for _ in 0..ITERS_GUARD {
            old_clean_sum += old_guard_scan(black_box(&clean_all_set));
        }
        let old_clean_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let mut new_clean_sum = 0usize;
        for _ in 0..ITERS_GUARD {
            let runs = missing_runs(black_box(&clean_all), 0, BLOCKS);
            new_clean_sum += runs.len();
        }
        let new_clean_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_clean_sum, 0);
        assert_eq!(new_clean_sum, 0);

        let t2 = Instant::now();
        let mut old_sparse_sum = 0usize;
        for _ in 0..ITERS_GUARD {
            old_sparse_sum += old_guard_scan(black_box(&clean_sparse_set));
        }
        let old_sparse_ms = t2.elapsed().as_secs_f64() * 1000.0;

        let t3 = Instant::now();
        let mut new_sparse_sum = 0usize;
        for _ in 0..ITERS_GUARD {
            let runs = missing_runs(black_box(&clean_sparse), 0, BLOCKS);
            for (a, b) in runs {
                new_sparse_sum += b - a;
            }
        }
        let new_sparse_ms = t3.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_sparse_sum, new_sparse_sum);

        let mut ahead: Vec<(usize, usize)> = (0..256).map(|i| (i * 100, i * 100 + 80)).collect();
        normalize_ahead(&mut ahead);
        let queries: Vec<(usize, usize)> = (0..1024)
            .map(|i| {
                let run = (i * 37) % 256;
                if i % 5 == 0 {
                    (run * 100 + 85, run * 100 + 90)
                } else {
                    (run * 100 + 10, run * 100 + 40)
                }
            })
            .collect();
        const ROUNDS: usize = 4_000;

        let t4 = Instant::now();
        let mut old_hits = 0usize;
        for _ in 0..ROUNDS {
            for &(first, last) in &queries {
                if black_box(&ahead).iter().any(|&(a, b)| a <= first && last <= b) {
                    old_hits += 1;
                }
            }
        }
        let old_ahead_ms = t4.elapsed().as_secs_f64() * 1000.0;

        let t5 = Instant::now();
        let mut new_hits = 0usize;
        for _ in 0..ROUNDS {
            for &(first, last) in &queries {
                if ahead_covers(black_box(&ahead), first, last) {
                    new_hits += 1;
                }
            }
        }
        let new_ahead_ms = t5.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_hits, new_hits);

        println!(
            "watch all-clean guard (2784 blks x {ITERS_GUARD}): old={old_clean_ms:.2} ms -> new={new_clean_ms:.2} ms ({:.2}x)",
            old_clean_ms / new_clean_ms
        );
        println!(
            "watch sparse-dirty guard (3/2784 dirty x {ITERS_GUARD}): old={old_sparse_ms:.2} ms -> new={new_sparse_ms:.2} ms ({:.2}x)",
            old_sparse_ms / new_sparse_ms
        );
        println!(
            "watch ahead lookup (256 runs x {} queries): old={old_ahead_ms:.2} ms -> new={new_ahead_ms:.2} ms ({:.2}x)",
            ROUNDS * queries.len(),
            old_ahead_ms / new_ahead_ms
        );
    }

    fn uploaded(sent: &[crate::heapfeed::Queued], from: u64, to: u64) -> Option<Vec<u8>> {
        use windows::Win32::Graphics::Direct3D12::D3D12_RANGE;
        let q = sent.iter().find(|q| q.at <= from && q.at + q.len >= to)?;
        let begin = (q.offset + (from - q.at)) as usize;
        let read = D3D12_RANGE { Begin: begin, End: begin + (to - from) as usize };
        let mut data = std::ptr::null_mut();
        unsafe {
            q.buffer.Map(0, Some(&read as *const D3D12_RANGE), Some(&mut data)).expect("the upload memory mapped");
            let bytes = std::slice::from_raw_parts((data as *const u8).add(begin), (to - from) as usize).to_vec();
            let none = D3D12_RANGE { Begin: 0, End: 0 };
            q.buffer.Unmap(0, Some(&none as *const D3D12_RANGE));
            Some(bytes)
        }
    }

    #[test]
    #[ignore = "requires a D3D12 adapter and a fresh process for the global fed heap"]
    fn title_writes_of_ours_go_up_to_the_fed_heap() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "title_writes_of_ours_go_up_to_the_fed_heap",
            &[],
            title_writes_of_ours_go_up_to_the_fed_heap_body,
        );
    }

    fn title_writes_of_ours_go_up_to_the_fed_heap_body() {
        use crate::heapfeed;
        if crate::host::host().is_none() {
            eprintln!("skipped: no host GPU here");
            return;
        }
        let heap = vec![0u8; 64 << 10].leak();
        let decoy = vec![0u8; 4 << 10].leak();
        let start = heap.as_ptr() as usize;
        heapfeed::hooked();
        let Some(fed) = crate::shadow::Shadow::test_fed(start as u64, 64 << 10) else {
            eprintln!("skipped: no fed heap buffer here");
            return;
        };
        assert!(heapfeed::fill(&fed));
        drop(heapfeed::take_for_send(1).expect("the first fill queued"));

        let at = decoy.as_ptr() as usize;
        kernel_write_begins(at, decoy.len());
        unsafe { std::ptr::write_bytes(at as *mut u8, 0xEE, 4 << 10) };
        kernel_wrote(at, 4 << 10);
        assert!(heapfeed::take_for_send(2).is_none(), "a write outside the fed heap queued a copy");

        kernel_write_begins(start + 0x100, 0x80);
        unsafe { std::ptr::write_bytes((start + 0x100) as *mut u8, 0xA5, 0x80) };
        kernel_wrote(start + 0x100, 0x80);
        let (sent, _) = heapfeed::take_for_send(3).expect("a runtime write into the fed heap queued no copy");
        assert_eq!(uploaded(&sent, 0x100, 0x180), Some(vec![0xA5; 0x80]), "the runtime's write went up as written");
        drop(sent);

        {
            let _w = writing(start + 0x400, 0x40);
            unsafe { std::ptr::write_bytes((start + 0x400) as *mut u8, 0x5C, 0x40) };
        }
        let (sent, _) = heapfeed::take_for_send(4).expect("a title copy into the fed heap queued no copy");
        assert_eq!(uploaded(&sent, 0x400, 0x440), Some(vec![0x5C; 0x40]), "the title copy went up as written");
    }
}

#[cfg(test)]
mod diagnostics_counter_tests {
    use super::{
        REMAPS, VIEWS_ALIVE, VIEW_CALLS, ViewShort, count_remapping, count_remapping_under_way,
        count_remapping_wait, title_memory_view_call, title_memory_view_cut, title_memory_view_short,
    };
    use std::sync::atomic::Ordering::Relaxed;

    #[test]
    fn mapping_counters_are_counted_only_in_diagnostics_builds() {
        let remaps = REMAPS.each_ref().map(|a| a.load(Relaxed));
        let views = VIEW_CALLS.each_ref().map(|a| a.load(Relaxed));
        let alive = VIEWS_ALIVE.load(Relaxed);
        count_remapping();
        count_remapping_wait(7);
        count_remapping_under_way(9);
        title_memory_view_call(true, 3, 5);
        title_memory_view_call(false, 2, 1);
        title_memory_view_cut(4);
        title_memory_view_short(ViewShort::Section, 2);
        title_memory_view_short(ViewShort::Place, 3);
        title_memory_view_short(ViewShort::Placeholders, 4);
        title_memory_view_short(ViewShort::Joined, 5);
        #[cfg(feature = "diagnostics")]
        {
            assert_eq!(REMAPS[0].load(Relaxed), remaps[0] + 1);
            assert_eq!(REMAPS[1].load(Relaxed), remaps[1] + 7);
            assert_eq!(REMAPS[2].load(Relaxed), remaps[2] + 9);
            assert_eq!(VIEW_CALLS[0].load(Relaxed), views[0] + 1);
            assert_eq!(VIEW_CALLS[1].load(Relaxed), views[1] + 3);
            assert_eq!(VIEW_CALLS[2].load(Relaxed), views[2] + 1);
            assert_eq!(VIEW_CALLS[3].load(Relaxed), views[3] + 2);
            assert_eq!(VIEW_CALLS[4].load(Relaxed), views[4] + 1);
            assert_eq!(VIEW_CALLS[5].load(Relaxed), views[5] + 4);
            assert_eq!(VIEW_CALLS[8].load(Relaxed), views[8] + 2);
            assert_eq!(VIEW_CALLS[9].load(Relaxed), views[9] + 3);
            assert_eq!(VIEW_CALLS[10].load(Relaxed), views[10] + 4);
            assert_eq!(VIEW_CALLS[11].load(Relaxed), views[11] + 5);
            assert_eq!(VIEWS_ALIVE.load(Relaxed), 1);
            let _ = alive;
        }
        #[cfg(not(feature = "diagnostics"))]
        {
            assert_eq!(REMAPS.each_ref().map(|a| a.load(Relaxed)), remaps);
            assert_eq!(VIEW_CALLS.each_ref().map(|a| a.load(Relaxed)), views);
            assert_eq!(VIEWS_ALIVE.load(Relaxed), alive);
        }
    }

    #[test]
    fn changed_bounds_widen_and_keep_bounds_already_covering_a_range() {
        use super::widen_changed;
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        let changed = [AtomicUsize::new(usize::MAX), AtomicUsize::new(0)];
        widen_changed(&changed, 0x1000, 0x2000);
        assert_eq!(changed[0].load(Relaxed), 0x1000);
        assert_eq!(changed[1].load(Relaxed), 0x2000);
        widen_changed(&changed, 0x1800, 0x1c00);
        assert_eq!(changed[0].load(Relaxed), 0x1000);
        assert_eq!(changed[1].load(Relaxed), 0x2000);
        widen_changed(&changed, 0x0800, 0x4000);
        assert_eq!(changed[0].load(Relaxed), 0x0800);
        assert_eq!(changed[1].load(Relaxed), 0x4000);
    }
}

#[cfg(test)]
mod vprotect_split_tests {
    use super::{VPROTECT_SPLIT_BLOCKS, next_protect_run, vprotect_split_asked};

    fn runs(from: usize, to: usize, max: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut at = from;
        while at < to {
            let (a, b) = next_protect_run(at, to, max);
            assert!(b > a && b - a <= max);
            out.push((a, b));
            at = b;
        }
        out
    }

    #[test]
    fn split_runs_cover_the_range_in_order_without_gaps() {
        assert_eq!(runs(10, 10, 4), []);
        assert_eq!(runs(10, 11, 4), [(10, 11)]);
        assert_eq!(runs(10, 14, 4), [(10, 14)]);
        assert_eq!(runs(10, 15, 4), [(10, 14), (14, 15)]);
        assert_eq!(runs(0, 10, 4), [(0, 4), (4, 8), (8, 10)]);
        let all = runs(100, 1000, VPROTECT_SPLIT_BLOCKS);
        assert_eq!(all.first(), Some(&(100, 104)));
        assert_eq!(all.last(), Some(&(996, 1000)));
        let mut at = 100;
        for (a, b) in all {
            assert_eq!(a, at);
            at = b;
        }
        assert_eq!(at, 1000);
    }

    #[test]
    fn split_switch_is_off_by_default_and_reads_on_words() {
        for off in [None, Some(""), Some("0"), Some(" off "), Some("false"), Some("no")] {
            assert!(!vprotect_split_asked(off), "{off:?}");
        }
        for on in [Some("1"), Some("on"), Some("TRUE"), Some(" yes ")] {
            assert!(vprotect_split_asked(on), "{on:?}");
        }
    }
}
