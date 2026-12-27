use std::ffi::c_void;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};

use leila_gpu::{clear, flip};
use windows_sys::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, GetProcessAffinityMask, GetThreadId, GetThreadPriority,
    SetThreadAffinityMask, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST,
    THREAD_PRIORITY_LOWEST, WaitForSingleObject,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Plan {
    below: bool,
    spill: bool,
    room: bool,
    level: bool,
    over: bool,
    ready: bool,
}

fn parse(value: Option<&std::ffi::OsStr>) -> Plan {
    let words =
        ["0", "off", "below", "spill", "both", "room", "level", "room+level", "over", "ready", "ready+over"];
    let spill = Plan { spill: true, ..Plan::default() };
    match leila_core::switch::word_in("LEILA_JOB_CORES", value, &words) {
        Some("below") => Plan { below: true, ..Plan::default() },
        Some("spill") => spill,
        Some("both") => Plan { below: true, ..spill },
        Some("room") => Plan { room: true, ..spill },
        Some("level") => Plan { level: true, ..spill },
        Some("room+level") => Plan { room: true, level: true, ..spill },
        Some("over") => Plan { level: true, over: true, ..spill },
        Some("ready") => Plan { level: true, ready: true, ..spill },
        Some("ready+over") => Plan { level: true, over: true, ready: true, ..spill },
        _ => Plan::default(),
    }
}

fn configured() -> Plan {
    static PLAN: OnceLock<Plan> = OnceLock::new();
    *PLAN.get_or_init(|| parse(std::env::var_os("LEILA_JOB_CORES").as_deref()))
}

fn now() -> Plan {
    let plan = configured();
    Plan {
        below: plan.below != flip::on(flip::JOB_BELOW),
        spill: plan.spill != flip::on(flip::JOB_SPILL),
        room: plan.room || flip::on(flip::JOB_ROOM),
        level: plan.level || flip::on(flip::JOB_LEVEL),
        over: plan.over || flip::on(flip::LISTS_OVER),
        ready: plan.ready || flip::on(flip::LISTS_READY),
    }
}

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| configured() != Plan::default() || flip::switches(flip::JOB_BELOW | flip::CORES))
}

struct Made {
    id: u32,
    thread: usize,
    start: usize,
    job: bool,
    lowered: bool,
    spilled: usize,
    cleared: Option<clear::Home>,
}

static MADE: Mutex<Vec<Made>> = Mutex::new(Vec::new());
static RECORDING: Mutex<Vec<u32>> = Mutex::new(Vec::new());

pub(super) fn made(thread: *mut c_void, start: *const c_void) {
    if !on() || thread.is_null() {
        return;
    }
    let mut own: HANDLE = std::ptr::null_mut();
    let id = unsafe {
        let process = GetCurrentProcess();
        if DuplicateHandle(process, thread, process, &raw mut own, 0, 0, DUPLICATE_SAME_ACCESS) == 0 {
            return;
        }
        GetThreadId(own)
    };
    let made = Made {
        id,
        thread: own as usize,
        start: start as usize,
        job: false,
        lowered: false,
        spilled: 0,
        cleared: None,
    };
    MADE.lock().unwrap_or_else(|e| e.into_inner()).push(made);
}

pub(super) fn records() {
    if on() {
        let id = unsafe { GetCurrentThreadId() };
        RECORDING.lock().unwrap_or_else(|e| e.into_inner()).push(id);
    }
}

fn common_start(starts: impl Iterator<Item = usize>) -> usize {
    let mut counts = std::collections::HashMap::new();
    for start in starts {
        *counts.entry(start).or_insert(0usize) += 1;
    }
    counts.into_iter().max_by_key(|&(_, n)| n).map_or(0, |(start, _)| start)
}

fn allowed() -> usize {
    let (mut process, mut system) = (0, 0);
    let ok = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) };
    if ok == 0 { 0 } else { process }
}

fn wide(better: usize, all: usize, room: bool) -> usize {
    let mut slower = all & !better;
    if room {
        for _ in 0..slower.count_ones().div_ceil(2) {
            slower &= !(1 << slower.ilog2());
        }
    }
    better | slower
}

fn apply(plan: Plan) -> [usize; 3] {
    let cores = match super::places() {
        Some((better, None)) => Some((better, allowed())).filter(|&(_, all)| all != 0),
        _ => None,
    };
    let recording = RECORDING.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    made.retain(|t| {
        unsafe {
            let ended = WaitForSingleObject(t.thread as HANDLE, 0) == 0;
            if ended {
                CloseHandle(t.thread as HANDLE);
            }
            !ended
        }
    });
    let start = common_start(made.iter().map(|t| t.start));
    let mut counts = [0; 3];
    for t in made.iter_mut().filter(|t| t.start == start) {
        let thread = t.thread as HANDLE;
        let records = recording.contains(&t.id);
        let priority = unsafe { GetThreadPriority(thread) };
        t.job |= priority == THREAD_PRIORITY_HIGHEST && !records;
        if !t.job {
            continue;
        }
        let below = plan.below && !records;
        if below && priority == THREAD_PRIORITY_HIGHEST {
            t.lowered = unsafe { SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL) } != 0;
            flip::JOBS_MOVED[0].fetch_add(usize::from(t.lowered), Relaxed);
        } else if !below && t.lowered {
            if priority == THREAD_PRIORITY_ABOVE_NORMAL {
                unsafe { SetThreadPriority(thread, THREAD_PRIORITY_HIGHEST) };
            }
            t.lowered = false;
        }
        if let Some((better, all)) = cores {
            let wide = wide(better, all, plan.room);
            let wanted = if plan.spill && !records && wide != better { wide } else { 0 };
            if wanted != t.spilled
                && unsafe { SetThreadAffinityMask(thread, if wanted != 0 { wanted } else { better }) } != 0
            {
                t.spilled = wanted;
                flip::JOBS_MOVED[1].fetch_add(1, Relaxed);
            }
        }
        t.job = !records;
        counts[0] += usize::from(!records);
        counts[1] += usize::from(t.lowered);
        counts[2] += usize::from(t.spilled != 0);
    }
    flip::TRANSLATORS_OVER.store(plan.over, Relaxed);
    flip::TRANSLATORS_READY.store(plan.ready, Relaxed);
    let everywhere = counts[2] != 0 || (counts[0] != 0 && super::let_go());
    flip::TRANSLATORS_LEVEL.store(plan.level && everywhere, Relaxed);
    counts
}

fn is_low(priority: i32, jobs: bool) -> bool {
    priority < 0 && !(jobs && priority == THREAD_PRIORITY_LOWEST)
}

fn clear_low(slower: usize) -> usize {
    let low = flip::on(flip::CLEAR_LOW);
    let recording = RECORDING.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    let start = common_start(made.iter().map(|t| t.start));
    for t in made.iter_mut() {
        let off = low
            && t.spilled == 0
            && !recording.contains(&t.id)
            && is_low(unsafe { GetThreadPriority(t.thread as HANDLE) }, t.start == start);
        match t.cleared {
            None if off => {
                t.cleared = clear::Home::leave(t.thread, slower);
                flip::CLEARED[0].fetch_add(usize::from(t.cleared.is_some()), Relaxed);
            }
            Some(home) if !off && home.back(t.thread) => t.cleared = None,
            _ => {}
        }
    }
    made.iter().filter(|t| t.cleared.is_some()).count()
}

fn clear_line() {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    if !flip::switches(flip::CORES) {
        return;
    }
    let Some((better, None)) = super::places() else { return };
    let slower = allowed() & !better;
    if slower == 0 {
        return;
    }
    let title = clear_low(slower);
    let lists = clear::translators(slower);
    let ran = clear::ran();
    let now = std::time::Instant::now();
    if let Some(last) = LAST.lock().unwrap_or_else(|e| e.into_inner()).replace(now) {
        let all = ran.iter().sum::<u64>() as f64;
        let share = |cycles: u64| 100.0 * cycles as f64 / all.max(1.0);
        tracing::info!(
            "translators' cores (LEILA_FLIP): {:.0} M cycles a second since the last line, {:.1}% on the better \
             cores, {:.1}% on the slower, {:.1}% from one to the other; from now {title} low threads of the title's \
             and {lists} translators are kept on the slower",
            all / 1e6 / (now - last).as_secs_f64(),
            share(ran[0]),
            share(ran[1]),
            share(ran[2]),
        );
    }
}

pub(super) fn line() {
    static SAID: Mutex<[usize; 3]> = Mutex::new([0; 3]);
    clear_line();
    let counts = apply(now());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if *said != counts {
        *said = counts;
        tracing::info!(
            "job threads (LEILA_JOB_CORES): {} of the title's; from now {} run one level lower and {} on slower cores too",
            counts[0],
            counts[1],
            counts[2],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Plan, common_start, is_low, parse, wide};
    use std::ffi::OsStr;

    #[test]
    fn off_unless_a_plan_is_named() {
        for value in [None, Some(""), Some("0"), Some("off"), Some("1"), Some("spil")] {
            assert_eq!(parse(value.map(OsStr::new)), Plan::default(), "{value:?}");
        }
        let plan = |v: &str| parse(Some(OsStr::new(v)));
        let spill = Plan { spill: true, ..Plan::default() };
        assert_eq!(plan("below"), Plan { below: true, ..Plan::default() });
        assert_eq!(plan(" Spill "), spill);
        assert_eq!(plan("both"), Plan { below: true, ..spill });
        assert_eq!(plan("room"), Plan { room: true, ..spill });
        assert_eq!(plan("level"), Plan { level: true, ..spill });
        assert_eq!(plan("room+level"), Plan { room: true, level: true, ..spill });
        assert_eq!(plan("over"), Plan { level: true, over: true, ..spill });
        assert_eq!(plan("ready"), Plan { level: true, ready: true, ..spill });
        assert_eq!(plan("ready+over"), Plan { level: true, over: true, ready: true, ..spill });
    }

    #[test]
    fn room_keeps_half_of_the_slower_cores_free() {
        assert_eq!(wide(0x0FFF, 0xFFFF, false), 0xFFFF);
        assert_eq!(wide(0x0FFF, 0xFFFF, true), 0x3FFF);
        assert_eq!(wide(0x0F, 0x7F, true), 0x1F);
        assert_eq!(wide(0x0F, 0x1F, true), 0x0F);
        assert_eq!(wide(0x0F, 0x0F, true), 0x0F);
    }

    #[test]
    fn the_low_job_worker_is_not_cleared() {
        assert!(is_low(-15, true) && is_low(-1, true) && is_low(-2, false));
        assert!(!is_low(-2, true) && !is_low(0, false) && !is_low(2, true) && !is_low(i32::MAX, false));
    }

    #[test]
    fn a_librarys_threads_are_not_the_titles() {
        assert_eq!(common_start([7, 9, 7, 7, 9].into_iter()), 7);
        assert_eq!(common_start(std::iter::empty()), 0);
    }
}
