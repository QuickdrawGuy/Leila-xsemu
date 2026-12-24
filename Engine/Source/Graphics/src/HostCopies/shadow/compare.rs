#![cfg_attr(feature = "diagnostics", allow(dead_code))]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use super::{BUFOBJ_DIFF_BLOCK, Shadow};
use crate::flip;

pub(super) const WATCH_LEAST: usize = 64 << 10;
const FULL_MOST: u8 = 3;
const REST: u8 = 64;
const ONCE_STEP: usize = 2 << 10;
const _: () = assert!(ONCE_STEP.is_multiple_of(BUFOBJ_DIFF_BLOCK));
const LEAVE_LEAST: usize = 16 << 10;

fn watch_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_COMPARE_WATCH");
        if on {
            tracing::info!("buffer objects: only pages written since the last compare are compared (LEILA_COMPARE_WATCH=1)");
        }
        on
    });
    configured != flip::on(flip::COMPARE_WATCH)
}

pub(super) fn taken_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_TAKEN_WATCH");
        if on {
            tracing::info!("taken buffers: only pages written since the last close go up (LEILA_TAKEN_WATCH=1)");
        }
        on
    });
    configured != flip::on(flip::TAKEN_WATCH)
}

pub(super) fn once(start: usize, len: usize) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_COMPARE_ONCE");
        if on {
            tracing::info!("buffer objects: compared bytes are fetched as read once (LEILA_COMPARE_ONCE=1)");
        }
        on
    });
    configured != flip::on(flip::COMPARE_ONCE) && can_in_place() && crate::regions::in_committed_heap(start, len)
}

fn can_in_place() -> bool {
    #[cfg(target_arch = "x86_64")]
    return std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    false
}

fn may_leave_out(len: usize, bind: u16) -> bool {
    len >= LEAVE_LEAST && bind & !0x10B == 0
}

pub(super) fn left_out(len: usize, bind: u16) -> bool {
    if !flip::on(flip::NO_COMPARE) {
        return false;
    }
    let out = may_leave_out(len, bind);
    if out {
        note(&LEFT_OUT);
        count(Count::LeftOut, len as u64);
    } else {
        count(Count::Kept, len as u64);
    }
    out
}

static OWED: Mutex<BTreeMap<u64, Weak<Shadow>>> = Mutex::new(BTreeMap::new());
static ANY_OWED: AtomicBool = AtomicBool::new(false);

pub(super) fn owe(shadow: &Arc<Shadow>) {
    let mut owed = OWED.lock().unwrap_or_else(|e| e.into_inner());
    owed.insert(shadow.id(), Arc::downgrade(shadow));
    ANY_OWED.store(true, Relaxed);
}

pub(super) fn take_owed() -> Vec<Weak<Shadow>> {
    if !ANY_OWED.load(Relaxed) || flip::on(flip::NO_COMPARE) {
        return Vec::new();
    }
    let mut owed = OWED.lock().unwrap_or_else(|e| e.into_inner());
    ANY_OWED.store(false, Relaxed);
    std::mem::take(&mut *owed).into_values().collect()
}

#[derive(Default)]
pub(super) struct Watched {
    at: u64,
    full: u8,
    rest: u8,
    never: bool,
}

impl Watched {
    fn due(&mut self) -> bool {
        if self.never {
            return false;
        }
        if self.rest > 0 {
            self.rest -= 1;
            return false;
        }
        true
    }

    fn answered(&mut self, read: usize, len: usize) {
        if read * 4 < len * 3 {
            self.full = 0;
            return;
        }
        self.full += 1;
        if self.full == FULL_MOST {
            (self.full, self.rest) = (0, REST);
        }
    }

    pub(super) fn taken(&mut self, now: u64) {
        self.at = self.at.max(now);
    }

    pub(super) fn lost(&mut self) {
        self.at = 0;
    }
}

pub(super) enum Answer {
    Ask,
    Whole,
    Pages(u64, Vec<(usize, usize)>),
}

pub(super) fn ask_together(shadows: &[&Shadow]) -> Vec<Answer> {
    use crate::watch::{Answered, Question};
    let mut answers: Vec<Answer> = shadows.iter().map(|_| Answer::Whole).collect();
    if !watch_on() {
        return answers;
    }
    let mut questions: Vec<(usize, Question)> = Vec::new();
    for (i, shadow) in shadows.iter().enumerate() {
        let mut watched = shadow.bufobj_watched.lock().unwrap_or_else(|e| e.into_inner());
        if watched.due() {
            let (start, len) = (shadow.start as usize, shadow.len as usize);
            questions.push((i, Question { start, end: start + len, since: watched.at, answer: Answered::NotAsked }));
        } else {
            count(Count::Resting, 1);
            count(Count::RestingBytes, shadow.len);
        }
    }
    questions.sort_by_key(|(_, q)| q.start);
    let (of, mut questions): (Vec<usize>, Vec<Question>) = questions.into_iter().unzip();
    let asking = counting().then(std::time::Instant::now);
    let (calls, pages) = crate::watch::changed_in(&mut questions, WATCH_LEAST);
    if let Some(asking) = asking {
        count(Count::Asks, calls as u64);
        count(Count::AskNs, asking.elapsed().as_nanos() as u64);
        count(Count::Pages, pages as u64);
    }
    for (i, question) in of.into_iter().zip(questions) {
        match question.answer {
            Answered::NotAsked => {}
            Answered::Refused => refused(&mut shadows[i].bufobj_watched.lock().unwrap_or_else(|e| e.into_inner())),
            Answered::Pages(now, runs) => {
                count(Count::Together, 1);
                answers[i] = Answer::Pages(now, runs);
            }
        }
    }
    answers
}

fn refused(watched: &mut Watched) {
    watched.never = true;
    note(&REFUSED);
    count(Count::Refused, 1);
}

pub(super) fn to_compare(
    watched: &mut Watched,
    start: usize,
    len: usize,
    answer: Answer,
    pages: &mut Vec<(usize, usize)>,
    runs: &mut Vec<(usize, usize)>,
) -> Option<u64> {
    runs.clear();
    runs.push((0, len));
    match answer {
        Answer::Ask => {}
        Answer::Whole => return None,
        Answer::Pages(now, written) => {
            spare(watched, &written, start, len, runs);
            if len < WATCH_LEAST && bytes(runs) < len {
                note(&SPARED_SMALL);
            }
            return Some(now);
        }
    }
    if !watch_on() || len < WATCH_LEAST {
        return None;
    }
    if !watched.due() {
        count(Count::Resting, 1);
        count(Count::RestingBytes, len as u64);
        return None;
    }
    let asking = counting().then(std::time::Instant::now);
    let answer = crate::watch::changed_since(start, start + len, watched.at, pages);
    if let Some(asking) = asking {
        count(Count::Asks, 1);
        count(Count::AskNs, asking.elapsed().as_nanos() as u64);
    }
    let Some((now, written)) = answer else {
        refused(watched);
        return None;
    };
    count(Count::Pages, written as u64);
    spare(watched, pages, start, len, runs);
    Some(now)
}

fn spare(watched: &mut Watched, written: &[(usize, usize)], start: usize, len: usize, runs: &mut Vec<(usize, usize)>) {
    blocks_in(written, start, len, runs);
    let read = bytes(runs);
    watched.answered(read, len);
    if read < len {
        note(&SPARED);
    }
}

pub(super) fn to_send(
    watched: &mut Watched,
    start: usize,
    len: usize,
    card_writes: bool,
    pages: &mut Vec<(usize, usize)>,
    runs: &mut Vec<(usize, usize)>,
) -> Option<u64> {
    count(Count::TakenCloses, 1);
    count(Count::TakenBytes, len as u64);
    if len < WATCH_LEAST || !watched.due() {
        return None;
    }
    let Some((now, _)) = crate::watch::changed_since(start, start + len, watched.at, pages) else {
        watched.never = true;
        note(&TAKEN_REFUSED);
        return None;
    };
    blocks_in(pages, start, len, runs);
    let read = bytes(runs);
    count(Count::TakenAsked, len as u64);
    count(Count::TakenUnwritten, (len - read) as u64);
    if card_writes {
        note(&TAKEN_CARDS);
        count(Count::TakenCards, (len - read) as u64);
        runs.clear();
        runs.push((0, len));
        watched.answered(len, len);
        return Some(now);
    }
    watched.answered(read, len);
    if read < len {
        note(&TAKEN_SPARED);
    }
    Some(now)
}

fn blocks_in(pages: &[(usize, usize)], start: usize, len: usize, runs: &mut Vec<(usize, usize)>) {
    runs.clear();
    for &(from, to) in pages {
        let a = from.saturating_sub(start) / BUFOBJ_DIFF_BLOCK * BUFOBJ_DIFF_BLOCK;
        let b = to.saturating_sub(start).next_multiple_of(BUFOBJ_DIFF_BLOCK).min(len);
        if a >= b {
            continue;
        }
        match runs.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => runs.push((a, b)),
        }
    }
}

pub(super) fn bytes(runs: &[(usize, usize)]) -> usize {
    runs.iter().map(|&(a, b)| b - a).sum()
}

#[inline]
fn ahead(at: *const u8, len: usize) {
    #[cfg(target_arch = "x86_64")]
    for line in (0..len).step_by(64) {
        use std::arch::x86_64::{_MM_HINT_NTA, _mm_prefetch};
        unsafe { _mm_prefetch::<_MM_HINT_NTA>(at.wrapping_add(line).cast()) };
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (at, len);
}

#[derive(Clone, Copy)]
pub(super) struct How {
    pub(super) step: usize,
    pub(super) in_place: bool,
    pub(super) once: bool,
}

impl How {
    pub(super) fn new(once: bool, step: usize, in_place: bool) -> How {
        if once { How { step: ONCE_STEP, in_place: true, once } } else { How { step, in_place, once } }
    }
}

pub(super) fn walk(
    start: usize,
    prev: &mut [u8],
    runs: &[(usize, usize)],
    how: How,
    beside: &mut Vec<u8>,
    spans: &mut Vec<(usize, usize)>,
) -> bool {
    if beside.len() < how.step {
        beside.resize(how.step, 0);
    }
    for &(from, to) in runs {
        let mut at = from;
        if how.once {
            let n = how.step.min(to - at);
            ahead((start + at) as *const u8, n);
            ahead(prev[at..].as_ptr(), n);
        }
        while at < to {
            let n = how.step.min(to - at);
            if how.once {
                let next = at + n;
                let n = how.step.min(to - next);
                ahead((start + next) as *const u8, n);
                ahead(prev[next..].as_ptr(), n);
            }
            #[cfg(target_arch = "x86_64")]
            if how.in_place
                && let Some(done) = crate::safecopy::take_changes(
                    (start + at) as *const u8,
                    &mut prev[at..at + n],
                    BUFOBJ_DIFF_BLOCK,
                    |a, b| super::add_span(spans, at + a, at + b),
                )
            {
                if !done {
                    super::in_place_fault();
                    return false;
                }
                note(if how.once { &READ_ONCE } else { &super::COMPARED_IN_PLACE });
                at += n;
                continue;
            }
            let cur = &mut beside[..n];
            if !crate::host::read_title((start + at) as *const u8, cur) {
                return false;
            }
            let was = &mut prev[at..at + n];
            let mut pos = 0usize;
            while pos < n {
                let Some(off) = super::first_difference(&was[pos..], &cur[pos..]) else {
                    break;
                };
                let diff = pos + off;
                let a = diff - diff % BUFOBJ_DIFF_BLOCK;
                let b = (a + BUFOBJ_DIFF_BLOCK).min(n);
                was[a..b].copy_from_slice(&cur[a..b]);
                super::add_span(spans, at + a, at + b);
                pos = b;
            }
            at += n;
        }
    }
    true
}

static SPARED: AtomicBool = AtomicBool::new(false);
static REFUSED: AtomicBool = AtomicBool::new(false);
static READ_ONCE: AtomicBool = AtomicBool::new(false);
static LEFT_OUT: AtomicBool = AtomicBool::new(false);
static LEFT: AtomicBool = AtomicBool::new(false);
static SPARED_SMALL: AtomicBool = AtomicBool::new(false);
static TAKEN_SPARED: AtomicBool = AtomicBool::new(false);
static TAKEN_REFUSED: AtomicBool = AtomicBool::new(false);
static TAKEN_CARDS: AtomicBool = AtomicBool::new(false);

pub(super) fn left(large: bool) {
    note(&LEFT);
    count(if large { Count::Left } else { Count::LeftSmall }, 1);
}

fn note(flag: &AtomicBool) {
    if !flag.load(Relaxed) {
        flag.store(true, Relaxed);
    }
}

pub(crate) fn idle(arm: u64) -> Option<&'static str> {
    if arm & flip::COMPARE_WATCH != 0 && !SPARED.load(Relaxed) {
        return Some(if REFUSED.load(Relaxed) {
            "the write watch left no byte of a buffer object out (it refused at least one: its memory is not watched)"
        } else {
            "the write watch left no byte of a buffer object out (LEILA_BUFOBJ_LEAN=1 is needed, and an object not written whole)"
        });
    }
    if arm & flip::COMPARE_ONCE != 0 && !READ_ONCE.load(Relaxed) {
        return Some("no buffer object was read once (LEILA_BUFOBJ_LEAN=1 and AVX2 are needed)");
    }
    if arm & flip::NO_COMPARE != 0 && !LEFT_OUT.load(Relaxed) {
        return Some("no buffer object's compare was left out (LEILA_BUFOBJ_LEAN=1 is needed)");
    }
    if arm & flip::COMPARE_LATER != 0 && !LEFT.load(Relaxed) {
        return Some("no close left its compare to the thread (LEILA_BUFOBJ_LEAN=1 is needed, and an object with a mirror)");
    }
    if arm & flip::COMPARE_SMALL != 0 && !SPARED_SMALL.load(Relaxed) {
        return Some(
            "no byte of a small buffer object was left out (LEILA_COMPARE_WATCH=1 and LEILA_COMPARE_LATER=1 are needed, or \
             their arms joined with this one, and small objects near others)",
        );
    }
    if arm & flip::TAKEN_WATCH != 0 && !TAKEN_SPARED.load(Relaxed) {
        return Some(if TAKEN_CARDS.load(Relaxed) {
            "every taken buffer asked about is one the card may write: all of it goes up at each close"
        } else if TAKEN_REFUSED.load(Relaxed) {
            "the write watch refused a taken buffer's memory, and left out no byte of another"
        } else {
            "no taken buffer of 64 KB or more was closed with a page not written"
        });
    }
    None
}

#[derive(Clone, Copy)]
pub(super) enum Count {
    Compares,
    Open,
    Whole,
    Read,
    Changed,
    Once,
    Asks,
    AskNs,
    Pages,
    Refused,
    Resting,
    LeftOut,
    Kept,
    RestingBytes,
    Together,
    Left,
    LeftSmall,
    ByThread,
    ByLock,
    BySubmission,
    LockWaitNs,
    SubmissionWaitNs,
    TakenCloses,
    TakenBytes,
    TakenAsked,
    TakenUnwritten,
    TakenCards,
}
const COUNTS: usize = Count::TakenCards as usize + 1;
static COUNTED: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

const SIZES: [usize; 5] = [16 << 10, 64 << 10, 256 << 10, 1 << 20, usize::MAX];
const SIZE_NAMES: [&str; 5] = ["below 16 KB", "to 64 KB", "to 256 KB", "to 1 MB", "larger"];
static BY_SIZE: [[AtomicU64; 4]; 5] = [const { [const { AtomicU64::new(0) }; 4] }; 5];

#[inline]
pub(super) fn counting() -> bool {
    crate::feed::clock_log()
}

pub(super) fn count(what: Count, n: u64) {
    if counting() {
        COUNTED[what as usize].fetch_add(n, Relaxed);
    }
}

static BY_THREAD: Mutex<Vec<(u32, String, [u64; 2])>> = Mutex::new(Vec::new());
const THREADS: usize = 6;

pub(super) fn took(begun: Option<std::time::Instant>) {
    let Some(begun) = begun else { return };
    let ns = begun.elapsed().as_nanos() as u64;
    let id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    let mut by = BY_THREAD.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((.., sums)) = by.iter_mut().find(|t| t.0 == id) {
        sums[0] += 1;
        sums[1] += ns;
        return;
    }
    let name = crate::framewaits::thread_name(id);
    by.push((id, name, [1, ns]));
}

fn threads(by: &mut Vec<(u32, String, [u64; 2])>, frames: f64) -> String {
    let mut all = std::mem::take(by);
    all.sort_by_key(|(id, _, [_, ns])| (std::cmp::Reverse(*ns), *id));
    let n = all.len();
    let mut said: Vec<String> = all
        .iter()
        .take(THREADS)
        .map(|(id, name, [compares, ns])| {
            let name = if name.is_empty() { "no name" } else { name };
            format!("{name} ({id}) {:.1} in {:.1} us", *compares as f64 / frames, *ns as f64 / 1e3 / frames)
        })
        .collect();
    if n > THREADS {
        let [compares, ns] = all[THREADS..].iter().fold([0; 2], |sum, t| [sum[0] + t.2[0], sum[1] + t.2[1]]);
        said.push(format!("{} others {:.1} in {:.1} us", n - THREADS, compares as f64 / frames, ns as f64 / 1e3 / frames));
    }
    said.join(", ")
}

fn size_of_object(len: usize) -> usize {
    SIZES.iter().position(|&most| len < most).unwrap_or(SIZES.len() - 1)
}

pub(super) fn compared(start: usize, len: usize, bind: u16, open: bool, read: usize, once: bool, spans: &[(usize, usize)]) {
    crate::traffic::add(crate::traffic::COMPARED, read as u64);
    if !counting() {
        return;
    }
    let changed = bytes(spans);
    count(Count::Compares, 1);
    count(Count::Open, u64::from(open));
    count(Count::Whole, len as u64);
    count(Count::Read, read as u64);
    count(Count::Changed, changed as u64);
    count(Count::Once, if once { read as u64 } else { 0 });
    let row = [1, len as u64, read as u64, changed as u64];
    for (sum, n) in BY_SIZE[size_of_object(len)].iter().zip(row) {
        sum.fetch_add(n, Relaxed);
    }
    if objects_on() {
        let key = (len, bind, title_frames());
        let mut objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
        let of = objects.get_or_insert_with(HashMap::new).entry(key).or_default();
        of.starts.insert(start);
        of.open += u64::from(open);
        of.found += u64::from(changed > 0);
        for (sum, n) in of.sums.iter_mut().zip(row) {
            *sum += n;
        }
    }
}

fn objects_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_COMPARE_OBJECTS"))
}

const FRAMES: usize = 3;
type Key = (usize, u16, [usize; FRAMES]);

#[derive(Default)]
struct Of {
    starts: BTreeSet<usize>,
    open: u64,
    found: u64,
    sums: [u64; 4],
}

static OBJECTS: Mutex<Option<HashMap<Key, Of>>> = Mutex::new(None);
const ROWS: usize = 16;

fn title_frames() -> [usize; FRAMES] {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW,
        GetModuleHandleW,
    };
    static NOT_THE_TITLES: OnceLock<[usize; 3]> = OnceLock::new();
    let not = NOT_THE_TITLES.get_or_init(|| {
        let named = |name: &str| {
            let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
            unsafe { GetModuleHandleW(name.as_ptr()) as usize }
        };
        [unsafe { GetModuleHandleW(std::ptr::null()) } as usize, named("ntdll.dll"), named("kernel32.dll")]
    });
    let module = |at: usize| {
        let mut module = std::ptr::null_mut();
        unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                at as *const u16,
                &mut module,
            )
        };
        module as usize
    };
    let mut frames = [std::ptr::null_mut(); 32];
    let n = unsafe { RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
    let mut found = [0; FRAMES];
    let title = frames[..usize::from(n)].iter().map(|&f| f as usize).filter(|&f| !not.contains(&module(f)));
    found.iter_mut().zip(title).for_each(|(to, f)| *to = f);
    found
}

pub(crate) fn line(frames: f64) {
    let c = COUNTED.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let n = |what: Count| c[what as usize];
    let mb = |what: Count| n(what) / 1e6;
    let sizes: Vec<String> = BY_SIZE
        .iter()
        .zip(SIZE_NAMES)
        .map(|(row, name)| (row.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames), name))
        .filter(|(row, _)| row[0] > 0.0)
        .map(|([n, all, read, changed], name)| {
            format!("{name} {n:.1} of {:.2} MB, {:.2} read, {:.3} changed", all / 1e6, read / 1e6, changed / 1e6)
        })
        .collect();
    if n(Count::Compares) + n(Count::LeftOut) + n(Count::Kept) > 0.0 {
        tracing::info!(
            "traffic, buffer objects' compares a frame: {:.1} ({:.1} of them under an open lock) of {:.2} MB of objects, {:.2} MB \
             read in title memory and as much of the mirrors ({:.2} of it as read once), {:.3} MB in blocks that differ; by \
             size: {}; the write watch: asked {:.1} times, {:.1} us in all, {:.1} pages reported written (each a page fault \
             at its next write), {:.2} refused, {:.1} compares of objects left alone as written whole; no_compare: {:.2} MB \
             of objects left out, {:.2} kept",
            n(Count::Compares),
            n(Count::Open),
            mb(Count::Whole),
            mb(Count::Read),
            mb(Count::Once),
            mb(Count::Changed),
            sizes.join("; "),
            n(Count::Asks),
            n(Count::AskNs) / 1e3,
            n(Count::Pages),
            n(Count::Refused),
            n(Count::Resting),
            mb(Count::LeftOut),
            mb(Count::Kept),
        );
    }
    let [waited, kernel] = crate::watch::small_ask_ns().map(|ns| ns as f64 / 1e3 / frames);
    if n(Count::Compares) > 0.0 {
        tracing::info!(
            "traffic, who compares buffer objects, a frame: {}; askings for written pages waited {waited:.1} us for \
             each other and {kernel:.1} us for the system; objects written whole three times in a row and left alone, \
             read whole: {:.2} MB; asked together: {:.1} objects; left by their close: {:.1}, small ones {:.1}, compared by \
             the thread {:.1}, at the next lock {:.1} ({:.1} us waited), by a submission {:.1} ({:.1} us waited)",
            threads(&mut BY_THREAD.lock().unwrap_or_else(|e| e.into_inner()), frames),
            mb(Count::RestingBytes),
            n(Count::Together),
            n(Count::Left),
            n(Count::LeftSmall),
            n(Count::ByThread),
            n(Count::ByLock),
            n(Count::LockWaitNs) / 1e3,
            n(Count::BySubmission),
            n(Count::SubmissionWaitNs) / 1e3,
        );
    }
    if n(Count::TakenCloses) > 0.0 {
        tracing::info!(
            "traffic, taken buffers (LEILA_TAKEN_WATCH), a frame: {:.1} closes of {:.2} MB, {:.2} MB of them asked about, \
             {:.2} of that in no page written since the last close; {:.2} of those sent all the same, as the card may write \
             the copy",
            n(Count::TakenCloses),
            mb(Count::TakenBytes),
            mb(Count::TakenAsked),
            mb(Count::TakenUnwritten),
            mb(Count::TakenCards),
        );
    }
    if objects_on()
        && let Some(objects) = OBJECTS.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
    {
        let mut rows: Vec<(Key, Of)> = objects.drain().collect();
        rows.sort_unstable_by_key(|(key, of)| (std::cmp::Reverse(of.sums[1]), *key));
        let all = rows.len();
        for ((len, bind, title), of) in rows.into_iter().take(ROWS) {
            let [n, whole, read, changed] = of.sums.map(|n| n as f64 / frames);
            let by: Vec<String> = title.iter().take_while(|&&f| f != 0).map(|f| format!("{f:#x}")).collect();
            tracing::info!(
                "compared buffer objects (LEILA_COMPARE_OBJECTS), one of {all} kinds: {len} bytes, bind {bind:#x}, {} of \
                 them, a frame {n:.2} compares ({:.2} under an open lock, {:.2} found a change), {:.3} MB, {:.3} read, \
                 {:.4} changed; closed by {}",
                of.starts.len(),
                of.open as f64 / frames,
                of.found as f64 / frames,
                whole / 1e6,
                read / 1e6,
                changed / 1e6,
                if by.is_empty() { "a submission".to_owned() } else { by.join(" < ") },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: usize = BUFOBJ_DIFF_BLOCK;

    fn numbers(mut seed: u64) -> impl FnMut() -> usize {
        move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 1) as usize
        }
    }

    #[test]
    fn unset_the_whole_object_is_compared_and_nothing_is_asked() {
        let mut watched = Watched::default();
        let (mut pages, mut runs) = (Vec::new(), Vec::new());
        assert_eq!(to_compare(&mut watched, 0x1_0010, 1 << 20, Answer::Ask, &mut pages, &mut runs), None);
        assert_eq!(runs, [(0, 1 << 20)]);
        assert!(!watched.never && watched.at == 0);
        assert!(!once(0x1_0000, 4096) && !left_out(1 << 20, 8));
        assert!(!taken_on());
        for bit in [flip::COMPARE_WATCH, flip::COMPARE_ONCE, flip::NO_COMPARE, flip::COMPARE_LATER, flip::COMPARE_SMALL] {
            assert!(idle(bit).is_some_and(|why| !why.contains(';')));
        }
        assert_eq!(idle(flip::LANES_FREE), None);

        let start = 0x1_0000;
        let mut with = |watched: &mut Watched, answer| {
            let now = to_compare(watched, start, 0x4000, answer, &mut pages, &mut runs);
            (now, runs.clone())
        };
        assert_eq!(with(&mut watched, Answer::Whole), (None, vec![(0, 0x4000)]));
        let written = vec![(0x1_1000, 0x1_2000)];
        assert_eq!(with(&mut watched, Answer::Pages(7, written)), (Some(7), vec![(0x1000, 0x2000)]));
        watched.taken(7);
        watched.taken(5);
        assert_eq!(watched.at, 7);
        assert_eq!(with(&mut watched, Answer::Pages(8, Vec::new())), (Some(8), vec![]));
        watched.lost();
        assert_eq!(watched.at, 0);
        assert!(ask_together(&[]).is_empty());
    }

    #[test]
    fn a_taken_buffer_sends_its_written_pages_unless_the_card_writes_it() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        let len = 2 * WATCH_LEAST;
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as *mut u8;
        assert!(!at.is_null());
        let start = at as usize;
        let mut watched = Watched::default();
        let (mut pages, mut runs) = (Vec::new(), Vec::new());
        let now = to_send(&mut watched, start, len, false, &mut pages, &mut runs).unwrap();
        assert_eq!(runs, [(0, len)]);
        watched.taken(now);
        unsafe { at.add(0x5123).write_volatile(1) };
        let now = to_send(&mut watched, start, len, false, &mut pages, &mut runs).unwrap();
        assert_eq!(runs, [(0x5000, 0x6000)]);
        watched.taken(now);
        let now = to_send(&mut watched, start, len, false, &mut pages, &mut runs).unwrap();
        assert!(runs.is_empty());
        watched.taken(now);
        watched.lost();
        let now = to_send(&mut watched, start, len, false, &mut pages, &mut runs).unwrap();
        assert_eq!(runs, [(0, len)]);
        watched.taken(now);
        to_send(&mut watched, start, len, true, &mut pages, &mut runs).unwrap();
        assert_eq!(runs, [(0, len)]);
        assert_eq!(to_send(&mut watched, start, WATCH_LEAST - 1, false, &mut pages, &mut runs), None);
        unsafe { VirtualFree(at.cast(), 0, MEM_RELEASE) };
        let plain = vec![0u8; len];
        let mut watched = Watched::default();
        assert_eq!(to_send(&mut watched, plain.as_ptr() as usize, len, false, &mut pages, &mut runs), None);
        assert!(watched.never);
    }

    #[test]
    fn the_threads_that_took_longest_are_named_first() {
        let mut by: Vec<_> = (0..8u32).map(|i| (i, if i == 3 { String::new() } else { format!("job {i}") }, [2, u64::from(i) * 1000])).collect();
        let said = threads(&mut by, 2.0);
        assert!(said.starts_with("job 7 (7) 1.0 in 3.5 us, job 6 (6)"), "{said}");
        assert!(said.contains("no name (3)") && said.ends_with("2 others 2.0 in 0.5 us"), "{said}");
        assert!(by.is_empty() && threads(&mut by, 2.0).is_empty());
    }

    #[test]
    fn written_pages_become_whole_blocks_of_the_object() {
        let start = 0x1_0010;
        let mut runs = Vec::new();
        blocks_in(&[(0x1_0000, 0x1_1000), (0x1_3000, 0x1_4000)], start, 0x8000, &mut runs);
        assert_eq!(runs, [(0, 0x1000), (0x2F00, 0x4000)]);
        blocks_in(&[(0x1_1000, 0x1_2000), (0x1_2000, 0x1_3000), (0x1_8000, 0x1_9000)], start, 0x8005, &mut runs);
        assert_eq!(runs, [(0xF00, 0x3000), (0x7F00, 0x8005)]);
        blocks_in(&[], start, 0x8000, &mut runs);
        assert!(runs.is_empty());
    }

    #[test]
    fn the_written_pages_alone_give_the_same_spans_and_mirror() {
        let mut next = numbers(0x9E37_79B9_7F4A_7C15);
        for case in 0..60 {
            let len = 4096 + next() % 200_000;
            let mirror: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            let mut title = mirror.clone();
            let start = title.as_ptr() as usize;
            let mut written = BTreeSet::new();
            for _ in 0..next() % 12 {
                let at = next() % len;
                let n = (1 + next() % 900).min(len - at);
                let same = next() % 2 == 0;
                for byte in &mut title[at..at + n] {
                    *byte ^= if same { 0 } else { next() as u8 | 1 };
                }
                written.extend((start + at) / 4096..=(start + at + n - 1) / 4096);
            }
            let pages: Vec<_> = written.iter().map(|p| (p * 4096, (p + 1) * 4096)).collect();
            let mut runs = Vec::new();
            blocks_in(&pages, start, len, &mut runs);
            let mut beside = Vec::new();
            let mut got = |runs: &[(usize, usize)], how: How| {
                let (mut prev, mut spans) = (mirror.clone(), Vec::new());
                assert!(walk(start, &mut prev, runs, how, &mut beside, &mut spans));
                (prev, spans)
            };
            let whole = got(&[(0, len)], How::new(false, 64 << 10, false));
            assert_eq!(whole.0, title);
            for (once, step) in [(false, 64 << 10), (false, 4 << 10), (true, 64 << 10)] {
                assert!(got(&runs, How::new(once, step, false)) == whole, "case {case} once {once} step {step}");
                assert!(got(&[(0, len)], How::new(once, step, false)) == whole, "case {case} once {once} step {step}");
            }
        }
    }

    #[test]
    fn an_object_written_whole_is_left_alone_for_a_while() {
        let mut watched = Watched::default();
        for _ in 0..FULL_MOST {
            assert!(watched.due());
            watched.answered(1000, 1000);
        }
        for _ in 0..REST {
            assert!(!watched.due());
        }
        assert!(watched.due());
        watched.answered(1000, 1000);
        watched.answered(700, 1000);
        assert_eq!((watched.full, watched.rest), (0, 0));
        watched.never = true;
        assert!(!watched.due());
    }

    #[test]
    fn only_large_buffers_the_card_reads_plainly_are_left_out() {
        for bind in [0, 1, 2, 8, 9, 0x100, 0x108] {
            assert!(may_leave_out(LEAVE_LEAST, bind), "{bind:#x}");
            assert!(!may_leave_out(LEAVE_LEAST - 1, bind));
        }
        for bind in [4, 0xC, 0x10, 0x18, 0x88] {
            assert!(!may_leave_out(1 << 20, bind), "{bind:#x}");
        }
    }

    #[test]
    fn a_close_by_a_thread_of_ours_names_no_code_of_the_title() {
        assert_eq!(title_frames(), [0; FRAMES]);
    }

    #[test]
    fn sizes_are_told_apart() {
        let of = [1, (16 << 10) - 1, 16 << 10, 64 << 10, 300 << 10, 1 << 20, 8 << 20].map(size_of_object);
        assert_eq!(of, [0, 0, 1, 2, 3, 4, 4]);
        assert_eq!(bytes(&[(0, BLOCK), (1024, 1030)]), BLOCK + 6);
    }
}
