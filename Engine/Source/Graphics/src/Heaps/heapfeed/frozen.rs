use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use super::{COALESCE_GAP, Event, QUEUED, Queued, RANGE, coalesce_on, count, direct, feed, next_seq, outside, pending_conflicts};
use crate::staging::{Made, Want};

const BLOCK: usize = 64 << 10;
const LEAST: usize = 256 << 10;
const SECTION_MOST: u64 = 512 << 20;
const WAIT_MOST: Duration = Duration::from_millis(1000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Making,
    Queued,
    Taken,
    Went,
    Signalled(u64),
    Ran,
    Kept,
}

impl Stage {
    fn done(self, landed: impl Fn(u64) -> bool) -> bool {
        match self {
            Stage::Ran => true,
            Stage::Signalled(value) => landed(value),
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Frozen {
    from: usize,
    to: usize,
    copies: Vec<u64>,
    stage: Stage,
    steady: bool,
}

const KEEP_LEAST: usize = 4 * BLOCK;
const WRITABLE_FOR: u64 = 64;
const BACK_OFF: u32 = 5;
const LONG_KEPT: u64 = 1024;

const CARDS: u64 = u64::MAX;

struct Quiet {
    from: usize,
    turn: u64,
    blocks: Vec<BlockQuiet>,
}

#[derive(Clone, Copy, Default)]
struct BlockQuiet {
    until: u64,
    since: u64,
    faults: u32,
}

impl Quiet {
    const fn new() -> Self {
        Quiet { from: 0, turn: 0, blocks: Vec::new() }
    }

    fn turned(&mut self, from: usize, to: usize) {
        let n = (to - from) / BLOCK;
        if (self.from, self.blocks.len()) != (from, n) {
            (self.from, self.blocks) = (from, vec![BlockQuiet::default(); n]);
        }
        self.turn += 1;
    }

    fn cards(&mut self, written: impl Fn(usize, usize) -> bool) -> Vec<usize> {
        let from = self.from;
        let mut found = Vec::new();
        for (i, b) in self.blocks.iter_mut().enumerate().filter(|(_, b)| b.until != CARDS) {
            let at = from + i * BLOCK;
            if written(at, at + BLOCK) {
                b.until = CARDS;
                found.push(at);
            }
        }
        found
    }

    fn at(&mut self, at: usize) -> Option<&mut BlockQuiet> {
        self.blocks.get_mut(at.checked_sub(self.from)? / BLOCK)
    }

    fn keep(&mut self, from: usize, to: usize) -> Vec<(usize, usize)> {
        let turn = self.turn;
        let mut out: Vec<(usize, usize)> = Vec::new();
        for at in (from..to).step_by(BLOCK) {
            if self.at(at).is_none_or(|b| b.until > turn) {
                continue;
            }
            match out.last_mut() {
                Some(last) if last.1 == at => last.1 = at + BLOCK,
                _ => out.push((at, at + BLOCK)),
            }
        }
        out.retain(|(a, b)| b - a >= KEEP_LEAST);
        for &(a, b) in &out {
            (a..b).step_by(BLOCK).for_each(|at| {
                if let Some(b) = self.at(at) {
                    b.since = turn;
                }
            });
        }
        out
    }

    fn wrote(&mut self, from: usize, to: usize) {
        let turn = self.turn;
        for at in (from..to).step_by(BLOCK) {
            if let Some(b) = self.at(at) {
                if turn - b.since > LONG_KEPT {
                    b.faults = 0;
                }
                b.until = turn + (WRITABLE_FOR << b.faults);
                b.faults = (b.faults + 1).min(BACK_OFF);
            }
        }
    }
}

static QUIET: Mutex<Quiet> = Mutex::new(Quiet::new());
static STEADY: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static KEPT: AtomicBool = AtomicBool::new(false);
static LEFT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub fn steady(range: (usize, usize)) {
    STEADY[0].store(range.0, Ordering::Relaxed);
    STEADY[1].store(range.1, Ordering::Relaxed);
}

pub(super) fn idle_steady() -> Option<&'static str> {
    (!KEPT.load(Ordering::Relaxed)).then_some("nothing of the region written back whole each frame was kept (LEILA_HEAP_FROZEN=1 is needed)")
}

fn between(from: usize, to: usize, kept: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = from;
    for &(a, b) in kept.iter().chain(&[(to, to)]) {
        if a > at {
            out.push((at, a));
        }
        at = b;
    }
    out
}

fn beside(a: usize, b: usize, from: usize, to: usize) -> Vec<(usize, usize)> {
    let mut left = vec![(a, (from / BLOCK * BLOCK).max(a)), (to.next_multiple_of(BLOCK).min(b), b)];
    left.retain(|(a, b)| b.saturating_sub(*a) >= KEEP_LEAST);
    left
}

fn part(f: &Frozen, keep: Vec<(usize, usize)>, all: &mut Vec<Frozen>) {
    for (a, b) in between(f.from, f.to, &keep) {
        open_views(a, b);
    }
    LIVE.fetch_add(keep.len(), Ordering::AcqRel);
    LIVE.fetch_sub(1, Ordering::AcqRel);
    all.extend(keep.into_iter().map(|(from, to)| Frozen { from, to, copies: Vec::new(), stage: Stage::Kept, steady: true }));
}

fn open_kept(from: usize, to: usize, all: &mut Vec<Frozen>) {
    while let Some(i) = all.iter().position(|f| f.stage == Stage::Kept && f.from < to && f.to > from) {
        let f = all.swap_remove(i);
        part(&f, beside(f.from, f.to, from, to), all);
    }
}

fn settle(f: &Frozen, all: &mut Vec<Frozen>) {
    if !f.steady || f.stage == Stage::Ran || !crate::perf_flags::feed_lean() {
        return thaw(f);
    }
    let keep = QUIET.lock().unwrap_or_else(|e| e.into_inner()).keep(f.from, f.to);
    if !keep.is_empty() {
        KEPT.store(true, Ordering::Relaxed);
    }
    part(f, keep, all);
}

fn freeze_steady(from: usize, to: usize, event: Event) -> bool {
    let Some((a, b)) = blocks(from, to) else { return false };
    let cards = {
        let written = super::CARD_WRITTEN.read().unwrap_or_else(|e| e.into_inner());
        let mut quiet = QUIET.lock().unwrap_or_else(|e| e.into_inner());
        quiet.turned(a, b);
        quiet.cards(|from, to| written.meets(from, to))
    };
    if !cards.is_empty() {
        let mut all = frozen();
        for at in cards {
            open_kept(at, at + BLOCK, &mut all);
        }
    }
    let mut kept: Vec<_> =
        frozen().iter().filter(|f| f.stage == Stage::Kept && f.from >= a && f.to <= b).map(|f| (f.from, f.to)).collect();
    if kept.is_empty() {
        return freeze_piece(from, to, event, true);
    }
    kept.sort_unstable();
    LEFT[0].fetch_add(kept.iter().map(|(a, b)| (b - a) as u64).sum(), Ordering::Relaxed);
    for (a, b) in between(from, to, &kept) {
        if !freeze_piece(a, b, event, true) {
            super::written(a, b - a, event);
        }
    }
    true
}

static FROZEN: Mutex<Vec<Frozen>> = Mutex::new(Vec::new());
static EVER: AtomicBool = AtomicBool::new(false);
static FROZE: AtomicBool = AtomicBool::new(false);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static STOPPED: AtomicBool = AtomicBool::new(false);

struct Writes {
    now: Vec<(usize, usize)>,
    later: Vec<(usize, usize)>,
}

impl Writes {
    fn ends(&mut self, range: (usize, usize)) {
        if let Some(i) = self.now.iter().rposition(|&r| r == range) {
            self.now.swap_remove(i);
        }
    }

    fn later(&mut self, range: (usize, usize)) -> bool {
        if self.later.iter().any(|&(a, b)| a <= range.0 && b >= range.1) {
            return true;
        }
        self.later.push(range);
        self.later.len() < LATER_MOST
    }

    fn meet(&self, from: usize, to: usize) -> bool {
        self.now.iter().chain(&self.later).any(|&(a, b)| a < to && b > from)
    }
}

const LATER_MOST: usize = 256;
static WRITES: Mutex<Writes> = Mutex::new(Writes { now: Vec::new(), later: Vec::new() });

fn writes() -> MutexGuard<'static, Writes> {
    WRITES.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn write_begins(from: usize, to: usize) {
    if from < to && wanted() {
        writes().now.push((from, to));
    }
}

pub(crate) fn write_ends(from: usize, to: usize) {
    if from < to && wanted() {
        writes().ends((from, to));
    }
}

pub(crate) fn written_later(from: usize, to: usize) {
    if from < to && wanted() && !writes().later((from, to)) {
        stop("too many file reads complete later");
    }
}

static REFUSED: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const NOT_OPENED: usize = 0;
const TOO_LARGE: usize = 1;
const SHOWN_TWICE: usize = 2;
const GUARDED: usize = 3;
const NOT_FROZEN: usize = 4;
const BEING_WRITTEN: usize = 5;
const WHY: [&str; 6] = [
    "the host did not open the title's memory for the copy queue",
    "the title's memory section is too large to be held resident",
    "the title's pages are shown at a second address",
    "the title's pages are guarded for another reader",
    "the title's pages could not be made read-only",
    "the title's pages were being written",
];

static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

fn add(i: usize, n: u64) {
    COUNTS[i].fetch_add(n, Ordering::Relaxed);
}

fn frozen() -> MutexGuard<'static, Vec<Frozen>> {
    FROZEN.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_HEAP_FROZEN");
        if on {
            tracing::info!(
                "the fed graphics heap: large write-backs are made read-only and read in title memory by the copy queue (LEILA_HEAP_FROZEN)"
            );
        }
        on
    });
    configured != crate::flip::on(crate::flip::HEAP_FROZEN)
}

pub(super) fn wanted() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| !leila_core::switch::off("LEILA_HEAP_FROZEN") || crate::flip::switches(crate::flip::HEAP_FROZEN))
}

pub(super) fn idle() -> Option<&'static str> {
    if direct::in_use() {
        return Some("announcements are written in place (LEILA_HEAP_DIRECT)");
    }
    if STOPPED.load(Ordering::Relaxed) {
        return Some("stopped: a copy had not run a second after the title wrote its bytes again");
    }
    if FROZE.load(Ordering::Relaxed) {
        return None;
    }
    let most = (0..WHY.len()).max_by_key(|&i| REFUSED[i].load(Ordering::Relaxed)).unwrap_or(0);
    Some(if REFUSED[most].load(Ordering::Relaxed) != 0 { WHY[most] } else { "no large write-back was announced" })
}

pub(super) fn line(frames: f64) {
    let [left, opened] = LEFT.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    if left > 0.0 {
        tracing::info!(
            "traffic, fed heap kept, a frame: {:.2} MB of the region written back whole left alone, {opened:.2} pieces of it opened by a write",
            left / 1e6
        );
    }
    let c = COUNTS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    if c.iter().all(|&n| n == 0.0) {
        return;
    }
    tracing::info!(
        "traffic, fed heap frozen, a frame: {:.1} write-backs of {:.2} MB read-only and left in title memory for the card; \
         {:.2} writes into them faulted; {:.2} of {:.3} MB taken after all, {:.2} waits of {:.3} ms",
        c[0],
        c[1] / 1e6,
        c[2],
        c[3],
        c[4] / 1e6,
        c[5],
        c[6] / 1e3,
    );
}

fn blocks(from: usize, to: usize) -> Option<(usize, usize)> {
    let (a, b) = (from.checked_next_multiple_of(BLOCK)?, to / BLOCK * BLOCK);
    (b > a && b - a >= LEAST).then_some((a, b))
}

fn protect(from: usize, to: usize, protection: u32) -> Option<u32> {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    let mut old = 0;
    let done = crate::vmcalls::timed(
        || unsafe { VirtualProtect(from as *const _, to - from, protection, &mut old) },
        |_| crate::vmcalls::Vm::Protect,
    );
    (done != 0).then_some(old)
}

fn all_writable(from: usize, to: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery};
    let mut at = from;
    while at < to {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if n == 0 || info.State != MEM_COMMIT || info.Protect != PAGE_READWRITE || next <= at {
            return false;
        }
        at = next;
    }
    true
}

fn close(views: &[(usize, usize)]) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE};
    for (i, &(a, b)) in views.iter().enumerate() {
        if all_writable(a, b) && protect(a, b, PAGE_READONLY) == Some(PAGE_READWRITE) {
            continue;
        }
        open(&views[..i]);
        return false;
    }
    true
}

fn open(views: &[(usize, usize)]) {
    for &(a, b) in views {
        protect(a, b, windows_sys::Win32::System::Memory::PAGE_READWRITE);
    }
}

fn thaw(f: &Frozen) {
    open_views(f.from, f.to);
    LIVE.fetch_sub(1, Ordering::AcqRel);
}

fn open_views(from: usize, to: usize) {
    let mut views = Vec::new();
    crate::titleviews::pieces(from, to - from, &mut views);
    crate::watch::thawing(from, to, || open(&views));
}

fn sweep(all: &mut Vec<Frozen>, landed: impl Fn(u64) -> bool) {
    let ran: Vec<Frozen> = all.extract_if(.., |f| f.stage.done(&landed)).collect();
    for f in &ran {
        settle(f, all);
    }
}

pub(crate) fn clear(from: usize, to: usize) -> bool {
    if LIVE.load(Ordering::Acquire) == 0 {
        return true;
    }
    let all = match FROZEN.try_lock() {
        Ok(all) => all,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return false,
    };
    !all.iter().any(|f| f.from < to && f.to > from)
}

pub(crate) fn shown_again(aliases: impl FnOnce() -> Vec<usize>) {
    if LIVE.load(Ordering::Acquire) != 0 {
        for at in aliases() {
            release(at, at.saturating_add(BLOCK));
        }
    }
}

pub(super) fn freeze(from: usize, to: usize, event: Event) -> bool {
    let steady = from != 0 && STEADY.each_ref().map(|s| s.load(Ordering::Relaxed)) == [from, to];
    if steady && crate::perf_flags::feed_lean() {
        return freeze_steady(from, to, event);
    }
    if steady && KEPT.load(Ordering::Relaxed) {
        let mut all = frozen();
        let kept: Vec<Frozen> = all.extract_if(.., |f| f.stage == Stage::Kept).collect();
        kept.iter().for_each(thaw);
    }
    freeze_piece(from, to, event, false)
}

fn freeze_piece(from: usize, to: usize, event: Event, steady: bool) -> bool {
    let Some((a, b)) = blocks(from, to) else { return false };
    if direct::in_use() || super::check_active() || STOPPED.load(Ordering::Relaxed) {
        return false;
    }
    let refuse = |why: usize| {
        REFUSED[why].fetch_add(1, Ordering::Relaxed);
        false
    };
    match crate::inplace::largest_section(a, b - a) {
        None => return refuse(NOT_OPENED),
        Some(size) if size > SECTION_MOST => return refuse(TOO_LARGE),
        _ => {}
    }
    let Some(mapped) = crate::watch::title_memory_reading_now(a, b - a) else { return false };
    let (mut sources, mut views) = (Vec::new(), Vec::new());
    if !crate::inplace::sources(a, b - a, &mut sources) || !crate::titleviews::pieces(a, b - a, &mut views) {
        return refuse(NOT_OPENED);
    }
    catch_writes();
    {
        let mut all = frozen();
        if all.iter().any(|f| f.from < b && f.to > a) {
            return false;
        }
        all.push(Frozen { from: a, to: b, copies: Vec::new(), stage: Stage::Making, steady });
        LIVE.fetch_add(1, Ordering::AcqRel);
        EVER.store(true, Ordering::Release);
        if writes().meet(a, b) {
            all.pop();
            LIVE.fetch_sub(1, Ordering::AcqRel);
            return refuse(BEING_WRITTEN);
        }
        let closed = crate::watch::unguarded_then(a, b, || close(&views));
        if closed != Some(true) {
            all.pop();
            LIVE.fetch_sub(1, Ordering::AcqRel);
            return refuse(if closed.is_none() { GUARDED } else { NOT_FROZEN });
        }
        let mut twice = false;
        crate::titleviews::aliases_of_range(a, b - a, usize::MAX, |_| twice = true);
        if twice {
            if let Some(f) = all.pop() {
                thaw(&f);
            }
            return refuse(SHOWN_TWICE);
        }
    }
    drop(mapped);
    if !queue(a, b, &sources, event) {
        let mut all = frozen();
        if let Some(i) = all.iter().position(|f| f.from == a && f.stage == Stage::Making) {
            let f = all.swap_remove(i);
            thaw(&f);
        }
        return false;
    }
    FROZE.store(true, Ordering::Relaxed);
    add(0, 1);
    add(1, (b - a) as u64);
    crate::traffic::add(crate::traffic::IN_PLACE, (b - a) as u64);
    super::written(from, a - from, event);
    super::written(b, to - b, event);
    true
}

fn queue(a: usize, b: usize, sources: &[crate::inplace::Source], event: Event) -> bool {
    let mut feed = feed();
    let Some((start, end)) = feed.heap.as_ref().map(|h| (h.start, h.end)) else { return false };
    if a < start || b > end || outside(a, b, &feed.cards_own).into_iter().map(|(x, y)| y - x).sum::<usize>() != b - a {
        return false;
    }
    if coalesce_on() {
        feed.absorb_lanes();
        let pad = if feed.cards_own.is_empty() { 0 } else { COALESCE_GAP };
        let (x, y) = ((a - start) as u64, (b - start) as u64);
        if !feed.pending_small.is_empty()
            && pending_conflicts(&feed.pending_small, feed.pending_min_at, feed.pending_max_end, x, y, pad)
            && feed.flush_pending(&mut None).is_err()
        {
            return false;
        }
    }
    let mut copies = Vec::with_capacity(sources.len());
    for s in sources {
        let seq = next_seq();
        copies.push(seq);
        feed.window_queued((s.at - start) as u64, s.len, true);
        feed.queued.push(Queued {
            seq,
            buffer: s.buffer.clone(),
            offset: s.offset,
            arena: None,
            at: (s.at - start) as u64,
            len: s.len,
            pieces: 1,
        });
        crate::inplace::counted_in_place(s.len);
        if super::early_on() {
            super::QUEUED_BYTES.fetch_add(s.len, Ordering::Relaxed);
        }
    }
    count(2 * event as usize, 1);
    count(2 * event as usize + 1, (b - a) as u64);
    if let Some(f) = frozen().iter_mut().find(|f| f.from == a) {
        (f.copies, f.stage) = (copies, Stage::Queued);
    }
    QUEUED.store(true, Ordering::Release);
    true
}

fn step(from: Stage, to: Stage) {
    if LIVE.load(Ordering::Acquire) != 0 {
        frozen().iter_mut().filter(|f| f.stage == from).for_each(|f| f.stage = to);
    }
}

pub(super) fn taken() {
    step(Stage::Queued, Stage::Taken);
}

pub(crate) fn went() {
    step(Stage::Taken, Stage::Went);
}

pub(crate) fn signalled(value: u64) {
    if LIVE.load(Ordering::Acquire) == 0 {
        return;
    }
    step(Stage::Went, Stage::Signalled(value));
    sweep(&mut frozen(), crate::host::copies_ran);
}

pub(crate) fn release(from: usize, to: usize) -> bool {
    if LIVE.load(Ordering::Acquire) == 0 || from >= to {
        return false;
    }
    let mut made: Option<Made> = None;
    let mut since: Option<Instant> = None;
    let mut found = false;
    loop {
        let stage = {
            let mut all = frozen();
            let Some(i) = all.iter().position(|f| f.from < to && f.to > from) else { break };
            found = true;
            let stage = all[i].stage;
            if stage == Stage::Kept {
                let f = all.swap_remove(i);
                QUIET.lock().unwrap_or_else(|e| e.into_inner()).wrote(from.max(f.from) / BLOCK * BLOCK, to.min(f.to));
                LEFT[1].fetch_add(1, Ordering::Relaxed);
                part(&f, beside(f.from, f.to, from, to), &mut all);
                continue;
            }
            if stage.done(crate::host::copies_ran) {
                let f = all.swap_remove(i);
                settle(&f, &mut all);
                continue;
            }
            stage
        };
        if stage == Stage::Queued {
            match take(from, to, &mut made) {
                Ok(()) => {}
                Err(want) => {
                    drop(made.take());
                    made = want.make();
                    if made.is_none() {
                        super::no_upload_memory();
                        stop("no upload memory for bytes the title writes again");
                        give_up(from, to);
                    }
                }
            }
            continue;
        }
        let waited = since.get_or_insert_with(Instant::now).elapsed();
        if waited > WAIT_MOST {
            stop("a copy has not run a second after the title wrote its bytes again");
            give_up(from, to);
        } else if waited < Duration::from_micros(50) {
            std::hint::spin_loop();
        } else {
            std::thread::sleep(Duration::from_micros(100));
        }
    }
    if let Some(since) = since {
        add(5, 1);
        add(6, since.elapsed().as_micros() as u64);
    }
    found
}

fn take(from: usize, to: usize, made: &mut Option<Made>) -> Result<(), Want> {
    let mut feed = feed();
    let mut all = frozen();
    let Some(f) = all.iter_mut().find(|f| f.from < to && f.to > from && f.stage == Stage::Queued) else { return Ok(()) };
    while let Some(&seq) = f.copies.last() {
        feed.take_lent(seq, made)?;
        f.copies.pop();
    }
    f.stage = Stage::Ran;
    add(3, 1);
    add(4, (f.to - f.from) as u64);
    Ok(())
}

fn give_up(from: usize, to: usize) {
    frozen().retain(|f| {
        let meets = f.from < to && f.to > from;
        if meets {
            thaw(f);
        }
        !meets
    });
}

fn stop(why: &str) {
    if !STOPPED.swap(true, Ordering::AcqRel) {
        tracing::warn!("the fed graphics heap: {why}; write-backs are copied into upload memory from now on (LEILA_HEAP_FROZEN)");
    }
}

pub(crate) fn faulted(at: usize) -> bool {
    if !EVER.load(Ordering::Acquire) {
        return false;
    }
    if release(at, at + 1) {
        add(2, 1);
        return true;
    }
    at >= RANGE[0].load(Ordering::Acquire) as usize && at < RANGE[1].load(Ordering::Acquire) as usize && crate::watch::writable(at)
}

fn catch_writes() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
        const WRITE: usize = 1;
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            && r.NumberParameters >= 2
            && r.ExceptionInformation[0] == WRITE
            && faulted(r.ExceptionInformation[1])
        {
            EXCEPTION_CONTINUE_EXECUTION
        } else {
            EXCEPTION_CONTINUE_SEARCH
        }
    }
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_fault));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_blocks_are_frozen_and_only_enough_of_them() {
        assert_eq!(blocks(0x10_0000, 0x10_0000 + LEAST), Some((0x10_0000, 0x10_0000 + LEAST)));
        assert_eq!(blocks(0x10_0001, 0x10_0000 + LEAST), None);
        assert_eq!(blocks(0x10_1000, 0x10_1000 + LEAST), None);
        assert_eq!(blocks(0x10_0001, 0x11_ffff + LEAST), Some((0x11_0000, 0x11_0000 + LEAST)));
        assert_eq!(blocks(0x10_0000, 0x10_0000), None);
        assert_eq!(blocks(0x10_0001, 0x10_0002), None);
        assert_eq!(blocks(usize::MAX - 5, usize::MAX), None);
    }

    #[test]
    fn pages_are_closed_together_or_not_at_all() {
        const PAGE: usize = 4096;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READONLY, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let at = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        let views = [(at, at + PAGE), (at + PAGE, at + 3 * PAGE)];
        assert!(crate::watch::writable(at));
        assert!(close(&views));
        assert!(!crate::watch::writable(at) && !crate::watch::writable(at + 2 * PAGE) && crate::watch::writable(at + 3 * PAGE));
        open(&views[..1]);
        assert!(!close(&views));
        assert!(crate::watch::writable(at) && !crate::watch::writable(at + PAGE));
        assert_eq!(protect(at + PAGE, at + 3 * PAGE, PAGE_READWRITE), Some(PAGE_READONLY));
        assert_eq!(protect(at + PAGE, at + 2 * PAGE, PAGE_READONLY), Some(PAGE_READWRITE));
        assert!(!close(&[(at, at + 3 * PAGE)]));
        assert!(crate::watch::writable(at) && !crate::watch::writable(at + PAGE) && crate::watch::writable(at + 2 * PAGE));
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn a_range_is_free_only_behind_its_own_signal() {
        let one = |from: usize, stage| Frozen { from, to: from + 0x1000, copies: vec![from as u64], stage, steady: false };
        let landed = |value| value <= 5;
        LIVE.fetch_add(2, Ordering::AcqRel);
        let mut all = vec![
            one(0x1000, Stage::Making),
            one(0x2000, Stage::Queued),
            one(0x3000, Stage::Taken),
            one(0x4000, Stage::Went),
            one(0x5000, Stage::Signalled(6)),
            one(0x6000, Stage::Signalled(5)),
            one(0x7000, Stage::Ran),
            one(0x8000, Stage::Kept),
        ];
        sweep(&mut all, landed);
        assert_eq!(all.iter().map(|f| f.from).collect::<Vec<_>>(), [0x1000, 0x2000, 0x3000, 0x4000, 0x5000, 0x8000]);
    }

    #[test]
    fn pieces_beside_and_between_what_is_kept() {
        assert_eq!(between(5, 100, &[]), [(5, 100)]);
        assert_eq!(between(5, 100, &[(5, 20), (30, 40)]), [(20, 30), (40, 100)]);
        assert_eq!(between(5, 100, &[(10, 100)]), [(5, 10)]);
        assert!(between(5, 100, &[(5, 100)]).is_empty());
        let (a, b) = (0x10_0000, 0x10_0000 + 16 * BLOCK);
        assert_eq!(beside(a, b, a + 5 * BLOCK + 7, a + 5 * BLOCK + 8), [(a, a + 5 * BLOCK), (a + 6 * BLOCK, b)]);
        assert_eq!(beside(a, b, a + 2 * BLOCK, a + 2 * BLOCK + 1), [(a + 3 * BLOCK, b)]);
        assert_eq!(beside(a, b, a + 5 * BLOCK - 1, a + 5 * BLOCK + 1), [(a, a + 4 * BLOCK), (a + 6 * BLOCK, b)]);
        assert!(beside(a, b, a - 9, b + 9).is_empty());
    }

    #[test]
    fn a_kept_piece_is_cut_at_the_block_written() {
        LIVE.fetch_add(1, Ordering::AcqRel);
        let (a, b) = (0x10_0000, 0x10_0000 + 16 * BLOCK);
        let f = Frozen { from: a, to: b, copies: vec![3], stage: Stage::Signalled(1), steady: true };
        let mut all = Vec::new();
        part(&f, vec![(a, b)], &mut all);
        assert_eq!(all, [Frozen { from: a, to: b, copies: Vec::new(), stage: Stage::Kept, steady: true }]);
        let f = all.pop().unwrap();
        part(&f, beside(a, b, a + 8 * BLOCK, a + 8 * BLOCK + 8), &mut all);
        assert_eq!(all.iter().map(|f| (f.from, f.to)).collect::<Vec<_>>(), [(a, a + 8 * BLOCK), (a + 9 * BLOCK, b)]);
        for f in std::mem::take(&mut all) {
            part(&f, Vec::new(), &mut all);
        }
        assert!(all.is_empty());
    }

    #[test]
    fn a_block_written_often_is_tried_less_and_less() {
        let (a, b) = (0x10_0000, 0x10_0000 + 16 * BLOCK);
        let mut q = Quiet::new();
        let mut faults = 0;
        for _ in 0..8192 {
            q.turned(a, b);
            let kept = q.keep(a, b);
            if kept == [(a, b)] {
                faults += 1;
                q.wrote(a + 6 * BLOCK, a + 6 * BLOCK + 1);
            } else {
                assert_eq!(kept, [(a, a + 6 * BLOCK), (a + 7 * BLOCK, b)]);
            }
        }
        assert!((5..=9).contains(&faults), "{faults}");
        q.wrote(a, a + 1);
        let until = q.turn + WRITABLE_FOR;
        assert_eq!(q.at(a).unwrap().until, until);
        q.turned(a, b - BLOCK);
        assert_eq!(q.keep(a, b - BLOCK), [(a, b - BLOCK)]);
        assert!(q.keep(b, b + BLOCK).is_empty());
    }

    #[test]
    fn a_block_the_card_was_given_to_write_is_kept_no_more() {
        let (a, b) = (0x10_0000, 0x10_0000 + 16 * BLOCK);
        let mut q = Quiet::new();
        q.turned(a, b);
        assert!(q.cards(|_, _| false).is_empty());
        assert_eq!(q.keep(a, b), [(a, b)]);
        let written = |from: usize, to: usize| from < a + 6 * BLOCK + 8 && to > a + 6 * BLOCK - 32;
        assert_eq!(q.cards(written), [a + 5 * BLOCK, a + 6 * BLOCK]);
        assert!(q.cards(written).is_empty(), "told once");
        for _ in 0..3000 {
            q.turned(a, b);
        }
        assert_eq!(q.keep(a, b), [(a, a + 5 * BLOCK), (a + 7 * BLOCK, b)]);
        LIVE.fetch_add(1, Ordering::AcqRel);
        let mut all = vec![Frozen { from: a, to: b, copies: Vec::new(), stage: Stage::Kept, steady: true }];
        for at in [a + 5 * BLOCK, a + 6 * BLOCK] {
            open_kept(at, at + BLOCK, &mut all);
        }
        let mut left: Vec<_> = all.iter().map(|f| (f.from, f.to)).collect();
        left.sort_unstable();
        assert_eq!(left, [(a, a + 5 * BLOCK), (a + 7 * BLOCK, b)]);
        open_kept(a, b, &mut all);
        assert!(all.is_empty());
    }

    #[test]
    fn what_is_being_written_is_not_frozen() {
        let mut w = Writes { now: vec![(0x1000, 0x2000), (0x1000, 0x2000), (0x8000, 0x9000)], later: Vec::new() };
        assert!(w.meet(0x1fff, 0x3000) && !w.meet(0x2000, 0x8000) && !w.meet(0, 0x1000));
        w.ends((0x1000, 0x2000));
        assert!(w.meet(0x1000, 0x1001));
        w.ends((0x1000, 0x2000));
        w.ends((0x1000, 0x2000));
        assert!(!w.meet(0x1000, 0x2000) && w.meet(0x8000, 0x8001));
        assert!(w.later((0x4000, 0x6000)) && w.later((0x5000, 0x6000)));
        assert!(w.later.len() == 1 && w.meet(0x5fff, 0x7000));
        assert!((0..LATER_MOST).any(|i| !w.later((i << 20, (i << 20) + 1))));
    }

    #[test]
    fn without_it_nothing_is_frozen_and_the_arm_says_so() {
        crate::host::alone_in_process::alone(module_path!(), "without_it_nothing_is_frozen_and_the_arm_says_so", &[("LEILA_HEAP_FROZEN", "0")], without_it_nothing_is_frozen_and_the_arm_says_so_body);
    }

    fn without_it_nothing_is_frozen_and_the_arm_says_so_body() {
        assert!(!on() && !wanted());
        assert!(!release(0, usize::MAX) && !faulted(0x1000) && clear(0, usize::MAX));
        assert!(idle().is_some_and(|why| !why.contains(';')));
        assert!(WHY.iter().all(|why| !why.contains(';')));
    }
}
