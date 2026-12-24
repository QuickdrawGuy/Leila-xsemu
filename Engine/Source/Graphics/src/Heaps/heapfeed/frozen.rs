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
        let on = leila_core::switch::on("LEILA_HEAP_FROZEN");
        if on {
            tracing::info!(
                "the fed graphics heap: large write-backs are made read-only and read in title memory by the copy queue (LEILA_HEAP_FROZEN=1)"
            );
        }
        on
    });
    configured != crate::flip::on(crate::flip::HEAP_FROZEN)
}

pub(super) fn wanted() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| leila_core::switch::on("LEILA_HEAP_FROZEN") || crate::flip::switches(crate::flip::HEAP_FROZEN))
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
    let mut views = Vec::new();
    crate::titleviews::pieces(f.from, f.to - f.from, &mut views);
    crate::watch::thawing(f.from, f.to, || open(&views));
    LIVE.fetch_sub(1, Ordering::AcqRel);
}

fn sweep(all: &mut Vec<Frozen>, landed: impl Fn(u64) -> bool) {
    all.retain(|f| {
        let done = f.stage.done(&landed);
        if done {
            thaw(f);
        }
        !done
    });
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
        all.push(Frozen { from: a, to: b, copies: Vec::new(), stage: Stage::Making });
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
            if stage.done(crate::host::copies_ran) {
                let f = all.swap_remove(i);
                thaw(&f);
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
        let one = |from: usize, stage| Frozen { from, to: from + 0x1000, copies: vec![from as u64], stage };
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
        ];
        sweep(&mut all, landed);
        assert_eq!(all.iter().map(|f| f.from).collect::<Vec<_>>(), [0x1000, 0x2000, 0x3000, 0x4000, 0x5000]);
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
        assert!(!on() && !wanted());
        assert!(!release(0, usize::MAX) && !faulted(0x1000) && clear(0, usize::MAX));
        assert!(idle().is_some_and(|why| !why.contains(';')));
        assert!(WHY.iter().all(|why| !why.contains(';')));
    }
}
