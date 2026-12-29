use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub(crate) enum Doing {
    Nothing = 0,
    Idle,
    GuardsLock,
    JournalLock,
    ReadingWait,
    ChangeWait,
    Handler,
    CardWait,
    LineWait,
    WideWait,
    PipelineWait,
    PipelineMake,
    MipsLock,
}

impl Doing {
    fn from(n: u32) -> Doing {
        const ALL: [Doing; 13] = [
            Doing::Nothing,
            Doing::Idle,
            Doing::GuardsLock,
            Doing::JournalLock,
            Doing::ReadingWait,
            Doing::ChangeWait,
            Doing::Handler,
            Doing::CardWait,
            Doing::LineWait,
            Doing::WideWait,
            Doing::PipelineWait,
            Doing::PipelineMake,
            Doing::MipsLock,
        ];
        ALL.get(n as usize).copied().unwrap_or(Doing::Nothing)
    }
}

const SLOTS: usize = 256;

#[repr(align(64))]
struct Slot {
    thread: AtomicU32,
    what: AtomicU32,
    arg: AtomicU64,
    since: AtomicU64,
    #[cfg(feature = "diagnostics")]
    counts: [AtomicU64; 2],
}

static SLOT: [Slot; SLOTS] = [const {
    Slot {
        thread: AtomicU32::new(0),
        what: AtomicU32::new(0),
        arg: AtomicU64::new(0),
        since: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        counts: [const { AtomicU64::new(0) }; 2],
    }
}; SLOTS];

#[repr(align(64))]
struct AlignedU64(AtomicU64);

static COARSE: AlignedU64 = AlignedU64(AtomicU64::new(0));

fn coarse() -> u64 {
    match COARSE.0.load(Relaxed) {
        0 => now_ms(),
        at => at,
    }
}
static TAKEN: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static MINE: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
    static TID: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

fn os_thread_id() -> u32 {
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

pub(crate) fn thread_id() -> u32 {
    TID.try_with(|cell| {
        let tid = cell.get();
        if tid != 0 {
            return tid;
        }
        let tid = os_thread_id();
        cell.set(tid);
        tid
    })
    .unwrap_or_else(|_| os_thread_id())
}

fn slot() -> Option<&'static Slot> {
    let i = MINE.try_with(|m| {
        if m.get() == u32::MAX {
            let i = TAKEN.fetch_add(1, Relaxed).min(SLOTS as u32);
            if (i as usize) < SLOTS {
                SLOT[i as usize].thread.store(thread_id(), Relaxed);
            }
            m.set(i);
        }
        m.get()
    });
    i.ok().and_then(|i| SLOT.get(i as usize))
}

pub(crate) struct Noted {
    before: Option<(&'static Slot, u32, u64, u64)>,
    #[allow(dead_code)]
    zone: leila_tracy::Zone,
}

fn zone(what: Doing) -> leila_tracy::Zone {
    use leila_tracy::location as at;
    if !leila_tracy::connected() {
        return leila_tracy::Zone::off();
    }
    leila_tracy::Zone::at(match what {
        Doing::Nothing => return leila_tracy::Zone::off(),
        Doing::Idle => at!("idle"),
        Doing::GuardsLock => at!("wait: the guards' lock"),
        Doing::JournalLock => at!("wait: the write-watch journal's lock"),
        Doing::ReadingWait => at!("wait: reading in place while the mapping changes"),
        Doing::ChangeWait => at!("wait: a mapping change until reads in place end"),
        Doing::Handler => at!("guard fault: a write to a guarded block"),
        Doing::CardWait => at!("wait: the card (a fence)"),
        Doing::LineWait => at!("wait: the line of flights"),
        Doing::WideWait => at!("wait: the other threads' refresh jobs"),
        Doing::PipelineWait => at!("pipeline: wait for another thread's"),
        Doing::PipelineMake => at!("pipeline: make here"),
        Doing::MipsLock => at!("wait: the streamed textures' lock"),
    })
}

impl Drop for Noted {
    fn drop(&mut self) {
        if let Some((s, what, arg, since)) = self.before {
            s.what.store(what, Relaxed);
            s.arg.store(arg, Relaxed);
            s.since.store(since, Relaxed);
        }
    }
}

pub(crate) fn doing(what: Doing, arg: u64) -> Noted {
    let zone = zone(what);
    let Some(s) = slot() else {
        return Noted { before: None, zone };
    };
    #[cfg(feature = "diagnostics")]
    s.counts[0].store(s.counts[0].load(Relaxed) + 1, Relaxed);
    let before = (s, s.what.load(Relaxed), s.arg.load(Relaxed), s.since.load(Relaxed));
    s.arg.store(arg, Relaxed);
    s.since.store(coarse(), Relaxed);
    s.what.store(what as u32, Relaxed);
    Noted { before: Some(before), zone }
}

pub(crate) fn waits_for(id: u32) -> Option<&'static str> {
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    let s = SLOT[..taken].iter().rev().find(|s| s.thread.load(Relaxed) == id)?;
    Some(match Doing::from(s.what.load(Relaxed)) {
        Doing::Nothing | Doing::Idle => return None,
        Doing::GuardsLock => "waits for the guards' lock",
        Doing::JournalLock => "waits for the journal's lock",
        Doing::ReadingWait => "waits to read while memory is mapped anew",
        Doing::ChangeWait => "waits to map memory until reads end",
        Doing::Handler => "in a write to guarded memory",
        Doing::CardWait => "waits for the card",
        Doing::LineWait => "waits for submissions sent ahead",
        Doing::WideWait => "waits for a wide refresh",
        Doing::PipelineWait => "waits for a pipeline",
        Doing::PipelineMake => "makes a pipeline",
        Doing::MipsLock => "waits for the streamed textures' lock",
    })
}

pub(crate) fn holder(id: u32) -> Option<u32> {
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    let s = SLOT[..taken].iter().rev().find(|s| s.thread.load(Relaxed) == id)?;
    let lock = match Doing::from(s.what.load(Relaxed)) {
        Doing::GuardsLock => 0,
        Doing::JournalLock => 1,
        Doing::MipsLock => MIPS_LOCK,
        _ => return None,
    };
    let holder = TAKER[lock].thread.load(Relaxed) as u32;
    (holder != 0 && holder != id).then_some(holder)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn notes() -> [u64; 2] {
    static LAST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    std::array::from_fn(|i| {
        let all: u64 = SLOT[..taken].iter().map(|s| s.counts[i].load(Relaxed)).sum();
        all.saturating_sub(LAST[i].swap(all, Relaxed))
    })
}

#[repr(align(64))]
pub(crate) struct Taker {
    thread: AtomicU64,
    at: AtomicU64,
}

const _: () = {
    assert!(std::mem::size_of::<Taker>() == 64);
    assert!(std::mem::align_of::<Taker>() == 64);
    assert!(std::mem::align_of::<AlignedU64>() == 64);
};

pub(crate) const MIPS_LOCK: usize = 2;

pub(crate) static TAKER: [Taker; 3] = [const {
    Taker {
        thread: AtomicU64::new(0),
        at: AtomicU64::new(0),
    }
}; 3];

pub(crate) fn took(which: usize) {
    #[cfg(feature = "diagnostics")]
    if let Some(s) = slot() {
        s.counts[1].store(s.counts[1].load(Relaxed) + 1, Relaxed);
    }
    let (thread, at) = (u64::from(thread_id()), coarse());
    let taker = &TAKER[which];
    if taker.thread.load(Relaxed) != thread {
        taker.thread.store(thread, Relaxed);
    }
    if taker.at.load(Relaxed) != at {
        taker.at.store(at, Relaxed);
    }
}

fn after_s() -> u64 {
    static S: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *S.get_or_init(|| parse_stall_s(std::env::var("LEILA_STALL_S").ok().as_deref()))
}

fn parse_stall_s(value: Option<&str>) -> u64 {
    value.and_then(|v| v.trim().parse().ok()).unwrap_or(20)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_thread_id_matches_the_system_on_each_thread() {
        use super::thread_id;
        let direct = || {
            unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
        };
        let main = thread_id();
        assert_eq!(main, direct());
        let child = std::thread::spawn(|| {
            let first = thread_id();
            assert_eq!(first, unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() });
            assert_eq!(thread_id(), first);
            first
        })
        .join()
        .unwrap();
        assert_ne!(child, main);
        assert_eq!(thread_id(), main);
    }

    #[test]
    fn a_note_puts_the_slot_back_as_it_was() {
        use super::{Doing, doing, slot};
        use std::sync::atomic::Ordering::Relaxed;
        let s = slot().expect("a slot for the test thread");
        let before = (s.what.load(Relaxed), s.arg.load(Relaxed), s.since.load(Relaxed));
        {
            let _noted = doing(Doing::LineWait, 0xabc);
            assert_eq!(s.what.load(Relaxed), Doing::LineWait as u32);
            assert_eq!(s.arg.load(Relaxed), 0xabc);
        }
        assert_eq!((s.what.load(Relaxed), s.arg.load(Relaxed), s.since.load(Relaxed)), before);
    }

    #[test]
    fn parse_stall_s_reads_a_padded_number_and_defaults_to_20() {
        assert_eq!(parse_stall_s(None), 20);
        assert_eq!(parse_stall_s(Some("30")), 30);
        assert_eq!(parse_stall_s(Some(" 30 ")), 30);
        assert_eq!(parse_stall_s(Some("0 ")), 0);
        assert_eq!(parse_stall_s(Some("soon")), 20);
        assert_eq!(parse_stall_s(Some("-1")), 20);
    }

    #[test]
    fn taker_slots_and_coarse_occupy_distinct_cache_lines() {
        let t0 = std::ptr::from_ref(&TAKER[0]) as usize;
        let t1 = std::ptr::from_ref(&TAKER[1]) as usize;
        let c = std::ptr::from_ref(&COARSE) as usize;
        assert_eq!(t0 % 64, 0);
        assert_eq!(t1 % 64, 0);
        assert_eq!(c % 64, 0);
        assert_eq!(t1 - t0, 64);
        assert_ne!(c / 64, t0 / 64);
        assert_ne!(c / 64, t1 / 64);
    }

    #[test]
    fn cached_thread_id_matches_os_across_threads() {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    let expected = os_thread_id();
                    assert_ne!(expected, 0);
                    assert_eq!(thread_id(), expected);
                    assert_eq!(thread_id(), expected);
                    expected
                })
            })
            .collect();
        let mut tids = Vec::new();
        for h in handles {
            tids.push(h.join().unwrap());
        }
        tids.sort_unstable();
        tids.dedup();
        assert_eq!(tids.len(), 4);
    }

    #[test]
    fn doing_restores_nested_slot_state_and_took_records_tid() {
        let outer = doing(Doing::CardWait, 0x1111);
        let s = slot().expect("test thread gets a stall slot");
        assert_eq!(Doing::from(s.what.load(Relaxed)), Doing::CardWait);
        assert_eq!(s.arg.load(Relaxed), 0x1111);
        {
            let _inner = doing(Doing::PipelineWait, 0x2222);
            assert_eq!(Doing::from(s.what.load(Relaxed)), Doing::PipelineWait);
            assert_eq!(s.arg.load(Relaxed), 0x2222);
        }
        assert_eq!(Doing::from(s.what.load(Relaxed)), Doing::CardWait);
        assert_eq!(s.arg.load(Relaxed), 0x1111);
        drop(outer);
        assert_eq!(Doing::from(s.what.load(Relaxed)), Doing::Nothing);

        took(0);
        assert_eq!(TAKER[0].thread.load(Relaxed), u64::from(thread_id()));
    }
}

pub(crate) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if after_s() == 0 {
        return;
    }
    ONCE.call_once(|| {
        COARSE.0.store(now_ms(), Relaxed);
        let _ = std::thread::Builder::new().name("leila-stall".into()).spawn(|| {
            let mut frame = crate::frame::current();
            let mut since = std::time::Instant::now();
            let mut said = 0;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(100));
                COARSE.0.store(now_ms(), Relaxed);
                crate::host::tick();
                let now = crate::frame::current();
                if now != frame {
                    (frame, since, said) = (now, std::time::Instant::now(), 0);
                    continue;
                }
                let s = since.elapsed().as_secs();
                if (said == 0 && s >= after_s()) || (said == 1 && s >= 3 * after_s()) {
                    said += 1;
                    say(&format!("no frame begun for {s} s (frame {frame})"));
                    if said == 2 {
                        stacks("still no frame");
                    }
                }
            }
        });
    });
}

static STACKS: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

pub(crate) fn stacks_with(dump: fn()) {
    let _ = STACKS.set(dump);
}

fn stacks(why: &str) {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let Some(dump) = STACKS.get() else { return };
    if DONE.swap(true, Relaxed) {
        return;
    }
    tracing::warn!("stall: {why}; every thread's stack follows (said once)");
    dump();
}

fn name_of(thread: u32) -> String {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{GetThreadDescription, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    unsafe {
        let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, thread);
        if handle.is_null() {
            return String::new();
        }
        let mut text: *mut u16 = std::ptr::null_mut();
        let ok = GetThreadDescription(handle, &mut text) >= 0 && !text.is_null();
        let mut name = String::new();
        if ok {
            let mut n = 0;
            while *text.add(n) != 0 && n < 256 {
                n += 1;
            }
            name = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            windows_sys::Win32::Foundation::LocalFree(text.cast());
        }
        CloseHandle(handle);
        name
    }
}

pub(crate) fn say(why: &str) {
    let now = now_ms();
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    let mut lines = Vec::new();
    let mut idle = 0;
    for s in &SLOT[..taken] {
        let what = Doing::from(s.what.load(Relaxed));
        match what {
            Doing::Nothing => continue,
            Doing::Idle => {
                idle += 1;
                continue;
            }
            _ => {}
        }
        let thread = s.thread.load(Relaxed);
        let arg = s.arg.load(Relaxed);
        let at = format!("at {arg:#x}");
        lines.push(format!(
            "thread {thread} \"{}\": {what:?} {at} for {} ms",
            name_of(thread),
            now.saturating_sub(s.since.load(Relaxed))
        ));
    }
    let queues = crate::queue::held_report();
    let locks = crate::watch::locks_state();
    let taker = |w: usize| {
        let (t, at) = (TAKER[w].thread.load(Relaxed), TAKER[w].at.load(Relaxed));
        format!("last taken by thread {t} \"{}\" {} ms ago", name_of(t as u32), now.saturating_sub(at))
    };
    let head = format!(
        "stall: {why}; {}; {} threads of ours noted a wait ({idle} more idle); guards' lock {} ({}), journal's {} ({}); {}",
        crate::host::submitting_now(),
        lines.len(),
        if locks.0 { "held" } else { "free" },
        taker(0),
        if locks.1 { "held" } else { "free" },
        taker(1),
        locks.2
    );
    if let Some(dir) = std::env::var_os("LEILA_DATA_DIR") {
        use std::io::Write;
        if let Ok(mut file) =
            std::fs::OpenOptions::new().create(true).append(true).open(std::path::Path::new(&dir).join("stalls.log"))
        {
            let _ = writeln!(file, "{head}");
            for line in lines.iter().chain(&queues) {
                let _ = writeln!(file, "  {line}");
            }
        }
    }
    tracing::warn!("{head}");
    for line in lines.iter().chain(&queues) {
        tracing::warn!("  stall: {line}");
    }
}
