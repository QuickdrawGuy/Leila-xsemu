use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Span,
    Point,
    Calls,
    Wait,
    Wake,
    Kernel,
    Sent,
    Frame,
    Told,
    Poll,
    Sample,
}

pub(super) const COPY_QUEUE: u64 = u64::MAX;

#[derive(Clone, Copy, Debug)]
pub(super) struct Event {
    pub(super) t0: u64,
    pub(super) t1: u64,
    pub(super) a: u64,
    pub(super) b: u64,
    pub(super) name: &'static str,
    pub(super) thread: u32,
    pub(super) stack: u32,
    pub(super) cpu: u16,
    pub(super) kind: Kind,
}

struct Slot {
    event: std::cell::UnsafeCell<std::mem::MaybeUninit<Event>>,
    written: AtomicBool,
}

const EVENTS: usize = 1 << 20;
const STACKS: usize = 1 << 16;
pub(super) const DEPTH: usize = 14;

static ON: AtomicBool = AtomicBool::new(false);
static SLOTS: AtomicPtr<Slot> = AtomicPtr::new(std::ptr::null_mut());
static NEXT: AtomicUsize = AtomicUsize::new(0);
static STACK: AtomicPtr<[usize; DEPTH]> = AtomicPtr::new(std::ptr::null_mut());
static NEXT_STACK: AtomicUsize = AtomicUsize::new(0);

pub(super) fn frequency() -> u64 {
    static TICKS: OnceLock<u64> = OnceLock::new();
    *TICKS.get_or_init(|| {
        let mut ticks = 0;
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut ticks) };
        ticks.max(1) as u64
    })
}

pub(crate) fn ticks() -> u64 {
    let mut ticks = 0;
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut ticks) };
    ticks as u64
}

pub(super) fn micros(ticks: u64) -> u64 {
    ticks.saturating_mul(1_000_000) / frequency()
}

#[inline(always)]
pub(crate) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

pub(super) fn thread() -> u32 {
    thread_local!(static ID: Cell<u32> = const { Cell::new(0) });
    ID.with(|id| {
        if id.get() == 0 {
            id.set(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() });
        }
        id.get()
    })
}

pub(super) fn put(kind: Kind, name: &'static str, t: (u64, u64), a: u64, b: u64, stack: u32) {
    put_of(thread(), kind, name, t, a, b, stack);
}

fn put_of(thread: u32, kind: Kind, name: &'static str, (t0, t1): (u64, u64), a: u64, b: u64, stack: u32) {
    if !on() {
        return;
    }
    let slots = SLOTS.load(Ordering::Acquire);
    if slots.is_null() {
        return;
    }
    let at = NEXT.fetch_add(1, Ordering::Relaxed);
    if at >= EVENTS {
        return;
    }
    let cpu = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessorNumber() } as u16;
    let event = Event { t0, t1, a, b, name, thread, stack, cpu, kind };
    unsafe {
        let slot = &*slots.add(at);
        (*slot.event.get()).write(event);
        slot.written.store(true, Ordering::Release);
    }
}

fn stack() -> u32 {
    if !on() {
        return 0;
    }
    let stacks = STACK.load(Ordering::Acquire);
    if stacks.is_null() {
        return 0;
    }
    let at = NEXT_STACK.fetch_add(1, Ordering::Relaxed);
    if at >= STACKS {
        return 0;
    }
    let mut frames = [0usize; DEPTH];
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(
            1,
            DEPTH as u32,
            frames.as_mut_ptr().cast(),
            std::ptr::null_mut(),
        );
        stacks.add(at).write(frames);
    }
    at as u32 + 1
}

const SHORTEST: u64 = 5;
const DEEP: u64 = 50;

pub struct Span {
    name: &'static str,
    began: u64,
}

#[inline(always)]
pub fn span(name: &'static str) -> Span {
    Span {
        name,
        began: if on() { ticks() } else { 0 },
    }
}

impl Span {
    #[inline(always)]
    pub fn next(&mut self, name: &'static str) {
        self.close();
        (self.name, self.began) = (name, if on() { ticks() } else { 0 });
    }

    #[inline(always)]
    pub fn end(self) {}

    fn close(&mut self) {
        let began = std::mem::take(&mut self.began);
        if began != 0 {
            let now = ticks();
            if micros(now - began) >= SHORTEST {
                put(Kind::Span, self.name, (began, now), 0, 0, 0);
            }
        }
    }
}

impl Drop for Span {
    #[inline(always)]
    fn drop(&mut self) {
        if self.began != 0 {
            self.close();
        }
    }
}

const RUN_GAP: u64 = 10;

pub(crate) fn called(took: std::time::Duration) {
    if !on() {
        return;
    }
    let inside = (took.as_nanos() as u64).saturating_mul(frequency()) / 1_000_000_000;
    let t1 = ticks();
    let t0 = t1 - inside;
    thread_local! {
        static RUN: Cell<(u64, u64, u64, u64)> = const { Cell::new((0, 0, 0, 0)) };
    }
    RUN.with(|run| {
        let (from, to, calls, sum) = run.get();
        if calls > 0 && micros(t0.saturating_sub(to)) < RUN_GAP {
            run.set((from, t1, calls + 1, sum + inside));
            return;
        }
        if calls > 0 {
            put(Kind::Calls, "list calls", (from, to), calls, sum, 0);
        }
        run.set((t0, t1, 1, inside));
    });
    if micros(inside) >= DEEP {
        put(Kind::Span, "a long list call", (t0, t1), 0, 0, stack());
    }
}

thread_local! {
    static CARD: Cell<u64> = const { Cell::new(0) };
}

pub(crate) struct CardWait(());

pub(crate) fn card_wait(fence: Option<u64>) -> CardWait {
    CARD.with(|c| c.set(fence.unwrap_or(COPY_QUEUE)));
    CardWait(())
}

impl Drop for CardWait {
    fn drop(&mut self) {
        CARD.with(|c| c.set(0));
    }
}

pub(super) fn waited(name: &'static str, object: u64, t0: u64) {
    let t1 = ticks();
    let us = micros(t1 - t0);
    if us >= 2 {
        let stack = if us >= DEEP { stack() } else { 0 };
        put(Kind::Wait, name, (t0, t1), object, CARD.with(Cell::get), stack);
    }
}

pub(super) fn woken(name: &'static str, object: u64) {
    let t = ticks();
    put(Kind::Wake, name, (t, t), object, 0, 0);
}

pub(super) fn kernel(name: &'static str, bytes: u64, t0: u64) {
    let t1 = ticks();
    if micros(t1 - t0) >= 20 {
        put(Kind::Kernel, name, (t0, t1), bytes, 0, 0);
    }
}

pub(crate) fn sent(t0: u64, fence: u64, stamp: Option<usize>, compute: bool) {
    if on() {
        let b = stamp.map_or(0, |s| s as u64 + 1) | if compute { COMPUTE } else { 0 };
        put(Kind::Sent, "ExecuteCommandLists", (t0, ticks()), fence, b, 0);
    }
}

pub(super) const COMPUTE: u64 = 1 << 63;

#[inline(always)]
pub(crate) fn told(name: &'static str, at: usize, value: u64) {
    if on() {
        let t = ticks();
        put(Kind::Told, name, (t, t), at as u64, value, 0);
    }
}

#[inline(always)]
pub(crate) fn polled(at: usize, value: u64) {
    if !on() {
        return;
    }
    thread_local! {
        static SAME: Cell<(usize, u64, u64, u64)> = const { Cell::new((0, 0, 0, 0)) };
    }
    let t = ticks();
    SAME.with(|same| {
        let (fence, was, from, to) = same.get();
        if (fence, was) == (at, value) && micros(t.saturating_sub(to)) < 1000 {
            same.set((at, value, from, t));
            return;
        }
        if fence != 0 && micros(to.saturating_sub(from)) >= 100 {
            put(Kind::Poll, "asks a fence", (from, to), fence as u64, was, 0);
        }
        same.set((at, value, t, t));
    });
}

static TITLES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

#[inline(always)]
pub(crate) fn title_thread() {
    if !on() {
        return;
    }
    let id = thread();
    for place in &TITLES {
        match place.load(Ordering::Relaxed) {
            there if there == id => return,
            0 if place.compare_exchange(0, id, Ordering::Relaxed, Ordering::Relaxed).is_ok() => return,
            _ => {}
        }
    }
}

fn sample() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_CONTROL_AMD64, GetThreadContext};
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME,
    };
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);
    let mut open: Vec<(u32, *mut std::ffi::c_void)> = Vec::new();
    while on() {
        for place in &TITLES {
            let id = place.load(Ordering::Relaxed);
            if id == 0 {
                continue;
            }
            let thread = match open.iter().find(|o| o.0 == id) {
                Some(o) => o.1,
                None => {
                    let handle = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, id) };
                    open.push((id, handle));
                    handle
                }
            };
            if thread.is_null() {
                continue;
            }
            let mut words = [0usize; 64];
            let at = unsafe {
                let mut context = Aligned(std::mem::zeroed());
                context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
                if SuspendThread(thread) == u32::MAX {
                    continue;
                }
                let known = GetThreadContext(thread, &mut context.0) != 0;
                if known {
                    let sp = context.0.Rsp as usize & !7;
                    let n = ((sp | 0xfff) + 1 - sp) / 8;
                    for (i, word) in words.iter_mut().enumerate().take(n) {
                        *word = (sp as *const usize).add(i).read_volatile();
                    }
                }
                ResumeThread(thread);
                if known { context.0.Rip as usize } else { 0 }
            };
            let t = ticks();
            let mut frames = [0usize; DEPTH];
            let near = words.iter().copied().filter(|w| *w != 0 && (at >> 40 == 0x7f || w.abs_diff(at) < 0x1000_0000));
            for (frame, word) in frames.iter_mut().zip(near) {
                *frame = word;
            }
            put_of(id, Kind::Sample, "a sample", (t, t), at as u64, 0, keep(frames));
        }
        let until = ticks() + frequency() / 4000;
        while ticks() < until {
            std::hint::spin_loop();
        }
    }
    for (_, handle) in open {
        unsafe { CloseHandle(handle) };
    }
}

fn keep(frames: [usize; DEPTH]) -> u32 {
    let stacks = STACK.load(Ordering::Acquire);
    let at = NEXT_STACK.fetch_add(1, Ordering::Relaxed);
    if stacks.is_null() || at >= STACKS {
        return 0;
    }
    unsafe { stacks.add(at).write(frames) };
    at as u32 + 1
}

struct Asked {
    file: std::path::PathBuf,
    after: Vec<f64>,
    frames: u64,
    stall: f64,
    started: std::time::Instant,
}

fn parse(text: &str) -> (Option<(Vec<f64>, u64)>, &str) {
    let mut parts = text.splitn(3, ',');
    let three = (parts.next(), parts.next(), parts.next());
    if let (Some(from), Some(frames), Some(file)) = three
        && let Ok(from) = from.split('+').map(|f| f.trim().parse::<f64>()).collect::<Result<Vec<f64>, _>>()
        && let Ok(frames) = frames.trim().parse::<u64>()
    {
        return (Some((from, frames)), file);
    }
    (None, text)
}

fn asked() -> Option<&'static Asked> {
    static ASKED: OnceLock<Option<Asked>> = OnceLock::new();
    ASKED
        .get_or_init(|| {
            let file = std::env::var_os("LEILA_TIMELINE").filter(|v| !v.is_empty())?;
            let number = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<f64>().ok());
            let text = file.to_string_lossy();
            let (when, file) = parse(&text);
            let (after, frames) = when.unwrap_or_else(|| {
                (
                    vec![number("LEILA_TIMELINE_AT").unwrap_or(60.0)],
                    number("LEILA_TIMELINE_FRAMES").map_or(3, |n| n as u64),
                )
            });
            Some(Asked {
                file: file.into(),
                after,
                frames: frames.clamp(1, 60),
                stall: number("LEILA_TIMELINE_STALL").unwrap_or(10.0).max(0.0),
                started: std::time::Instant::now(),
            })
        })
        .as_ref()
}

pub(super) fn wanted() -> bool {
    asked().is_some()
}

struct Stage {
    ready: bool,
    began: bool,
    frames: u64,
    made: usize,
    writing: bool,
    before: Option<super::report::Threads>,
}

static STAGE: Mutex<Stage> = Mutex::new(Stage {
    ready: false,
    began: false,
    frames: 0,
    made: 0,
    writing: false,
    before: None,
});

static LAST_PRESENT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn presented() {
    let Some(asked) = asked() else {
        return;
    };
    LAST_PRESENT.store(ticks(), Ordering::Relaxed);
    let mut stage = STAGE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(&after) = asked.after.get(stage.made) else {
        return;
    };
    if stage.writing || asked.started.elapsed().as_secs_f64() < after {
        return;
    }
    if !stage.ready {
        stage.ready = true;
        make_room();
        crate::host::timeline_ready();
        return;
    }
    if !stage.began {
        stage.began = true;
        stage.before = Some(super::report::Threads::now());
        tracing::info!(file = %asked.file.display(), frames = asked.frames, "the timeline begins (LEILA_TIMELINE)");
        begin();
        if std::thread::Builder::new().name("leila-sample".into()).spawn(sample).is_err() {
            tracing::warn!("the timeline is without samples of the title's threads");
        }
        if asked.stall > 0.0 && std::thread::Builder::new().name("leila-stall".into()).spawn(watch).is_err() {
            tracing::warn!("a hang will not write the timeline");
        }
        frame();
        return;
    }
    frame();
    stage.frames += 1;
    if stage.frames < asked.frames {
        return;
    }
    write(asked, stage, after, "");
}

fn watch() {
    let Some(asked) = asked() else {
        return;
    };
    let most = (asked.stall * frequency() as f64) as u64;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let stage = STAGE.lock().unwrap_or_else(|e| e.into_inner());
        if !stage.began || stage.writing {
            return;
        }
        let waited = ticks().saturating_sub(LAST_PRESENT.load(Ordering::Relaxed));
        if waited < most {
            continue;
        }
        let Some(&after) = asked.after.get(stage.made) else {
            return;
        };
        tracing::warn!(seconds = asked.stall, frames = stage.frames, "no present: the timeline is written as it stands");
        write(asked, stage, after, "stall.");
        return;
    }
}

fn write(asked: &Asked, mut stage: std::sync::MutexGuard<'_, Stage>, after: f64, mark: &str) {
    stage.writing = true;
    let before = stage.before.take().unwrap_or_default();
    let kind = asked.file.extension().map_or("json".into(), |e| e.to_string_lossy().into_owned());
    let file = match (asked.after.len(), mark) {
        (1, "") => asked.file.clone(),
        (1, _) => asked.file.with_extension(format!("{mark}{kind}")),
        _ => asked.file.with_extension(format!("{after:.0}.{mark}{kind}")),
    };
    drop(stage);
    let write = move || {
        let after = super::report::Threads::now();
        std::thread::sleep(std::time::Duration::from_millis(250));
        let data = end();
        super::report::write(&file, data, &before, &after, crate::host::timeline_stamps());
        crate::host::timeline_restart();
        let mut stage = STAGE.lock().unwrap_or_else(|e| e.into_inner());
        (stage.began, stage.frames, stage.writing) = (false, 0, false);
        stage.made += 1;
    };
    if std::thread::Builder::new().name("leila-timeline".into()).spawn(write).is_err() {
        tracing::warn!("no thread to write the timeline");
    }
}

pub(super) fn frame() {
    let t = ticks();
    put(Kind::Frame, "present", (t, t), 0, 0, 0);
}

pub(super) fn make_room() {
    if !SLOTS.load(Ordering::Acquire).is_null() {
        return;
    }
    fn zeroed<T>(n: usize) -> *mut T {
        let layout = std::alloc::Layout::array::<T>(n).expect("a small number");
        unsafe { std::alloc::alloc_zeroed(layout) }.cast()
    }
    STACK.store(zeroed(STACKS), Ordering::Release);
    SLOTS.store(zeroed(EVENTS), Ordering::Release);
}

pub(super) fn begin() {
    ON.store(true, Ordering::SeqCst);
}

pub(super) struct Data {
    pub(super) events: Vec<Event>,
    pub(super) stacks: Vec<[usize; DEPTH]>,
    pub(super) lost: usize,
}

pub(super) fn end() -> Data {
    ON.store(false, Ordering::SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let taken = NEXT.load(Ordering::SeqCst);
    TITLES.iter().for_each(|t| t.store(0, Ordering::SeqCst));
    let slots = SLOTS.load(Ordering::Acquire);
    let mut events = Vec::with_capacity(taken.min(EVENTS));
    for at in 0..taken.min(EVENTS) {
        unsafe {
            let slot = &*slots.add(at);
            if slot.written.load(Ordering::Acquire) {
                events.push((*slot.event.get()).assume_init());
                slot.written.store(false, Ordering::Release);
            }
        }
    }
    NEXT.store(0, Ordering::SeqCst);
    let count = NEXT_STACK.swap(0, Ordering::SeqCst).min(STACKS);
    let stacks = unsafe { std::slice::from_raw_parts(STACK.load(Ordering::Acquire), count) }.to_vec();
    Data {
        events,
        stacks,
        lost: taken.saturating_sub(EVENTS),
    }
}

static STOOD_AT: [AtomicU32; 4096] = [const { AtomicU32::new(0) }; 4096];

fn place(object: u64) -> &'static AtomicU32 {
    &STOOD_AT[(object.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize]
}

pub(super) fn standing(object: u64) -> Standing {
    place(object).fetch_add(1, Ordering::SeqCst);
    Standing(object)
}

pub(super) struct Standing(u64);

impl Drop for Standing {
    fn drop(&mut self) {
        place(self.0).fetch_sub(1, Ordering::SeqCst);
    }
}

pub(super) fn stood_at(object: u64) -> bool {
    place(object).load(Ordering::SeqCst) != 0
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn a_timeline_is_asked_for_by_seconds_frames_and_a_file() {
        assert_eq!(parse("120,20,D:/a.json"), (Some((vec![120.0], 20)), "D:/a.json"));
        assert_eq!(parse("120+130.5,20,D:/a,b.json"), (Some((vec![120.0, 130.5], 20)), "D:/a,b.json"));
        assert_eq!(parse("D:/a,1,2.json"), (None, "D:/a,1,2.json"));
        assert_eq!(parse("D:/a.json"), (None, "D:/a.json"));
    }
}
