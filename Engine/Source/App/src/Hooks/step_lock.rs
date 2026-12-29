use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::title_guards::{Code, all_or_none, as_known, counted};

const QUESTION: Code =
    (0x50E_49A0, &[0x48, 0x85, 0xC9, 0x74, 0x44, 0x48, 0x8B, 0x42, 0x38, 0x0F, 0xB6, 0x0D, 0xC8, 0xD9, 0x86, 0x05]);
const WHOLE: Code = (0x50E_477F, &[0xE8, 0x1C, 0x02, 0, 0]);
const FIRST_KIND: Code = (0x21_7E36, &[0xE8, 0x65, 0xCB, 0xEC, 0x04]);
const SECOND_KIND: Code = (0x50E_4B88, &[0xE8, 0x13, 0xFE, 0xFF, 0xFF]);
const FIRST_KIND_IN: Code =
    (0x21_7E10, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x50]);
const SECOND_KIND_IN: Code = (0x50E_4B70, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x40]);
const WAKE: Code = (0x62D0, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x89, 0xD6, 0x8B, 0x15, 0x4D, 0x28, 0xE0, 0x06]);
const NODE: usize = 0x50;
const STATE: usize = 0x60;
const LOCK: usize = 8;
const ONE: i64 = 1 << 32;

const PATIENCE: Duration = Duration::from_millis(100);
const STANDS: Duration = Duration::from_secs(15);
const FRAMES: usize = 0xAB5_D014;

static ASK: AtomicUsize = AtomicUsize::new(0);
static WAKE_AT: AtomicUsize = AtomicUsize::new(0);
static REPAIR: AtomicBool = AtomicBool::new(false);
static WAITING: AtomicU32 = AtomicU32::new(0);
static WITHOUT: Mutex<Option<HashSet<(usize, u8)>>> = Mutex::new(None);
static KEPT: AtomicU64 = AtomicU64::new(0);
static NEVER_TAKEN: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" {
    fn leila_step_whole();
    fn leila_step_first_kind();
    fn leila_step_second_kind();
}

std::arch::global_asm!(
    "
    .globl leila_step_whole
    .globl leila_step_first_kind
    .globl leila_step_second_kind
leila_step_whole:
    sub rsp, 0x28
    call qword ptr [rip + {ask}]
    add rsp, 0x28
    test al, al
    jnz 2f
    ret
2:
    mov rcx, rsi
    mov edx, r15d
    jmp {whole}
leila_step_first_kind:
    sub rsp, 0x28
    call qword ptr [rip + {ask}]
    add rsp, 0x28
    movzx r9d, al
    mov eax, r9d
    or eax, dword ptr [rip + {waiting}]
    jnz 2f
    ret
2:
    mov rcx, qword ptr [rsp + 0x70]
    mov rdx, rdi
    mov r8d, ebx
    jmp {first}
leila_step_second_kind:
    sub rsp, 0x28
    call qword ptr [rip + {ask}]
    add rsp, 0x28
    movzx r9d, al
    mov eax, r9d
    or eax, dword ptr [rip + {waiting}]
    jnz 2f
    ret
2:
    mov rcx, qword ptr [rsp + 0x58]
    mov rdx, rsi
    mov r8d, ebx
    jmp {second}
    ",
    ask = sym ASK,
    waiting = sym WAITING,
    whole = sym whole_left_out,
    first = sym half_of_first,
    second = sym half_of_second,
);

fn note(step: usize, kind: u8, without: bool) -> bool {
    let mut all = WITHOUT.lock().unwrap_or_else(|e| e.into_inner());
    let all = all.get_or_insert_default();
    let was = if without { !all.insert((step, kind)) } else { all.remove(&(step, kind)) };
    WAITING.store(all.len() as u32, Ordering::Release);
    was
}

fn give(lock: &AtomicI64, wake: impl Fn(&AtomicI64, &mut i64) -> bool) {
    let mut word = lock.load(Ordering::Acquire);
    loop {
        if word < 0 {
            if wake(lock, &mut word) {
                return;
            }
            continue;
        }
        match lock.compare_exchange_weak(word, word + ONE, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return,
            Err(now) => word = now,
        }
    }
}

fn take(lock: &AtomicI64, patience: Duration) -> bool {
    let from = Instant::now();
    loop {
        let word = lock.load(Ordering::Acquire);
        if word >= ONE {
            if lock.compare_exchange(word, word - ONE, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                return true;
            }
        } else if from.elapsed() >= patience {
            return false;
        } else {
            std::thread::yield_now();
        }
    }
}

fn wake(lock: &AtomicI64, word: &mut i64) -> bool {
    let title = unsafe {
        std::mem::transmute::<usize, extern "system" fn(*mut i64, u32, *mut i64) -> u8>(WAKE_AT.load(Ordering::Relaxed))
    };
    title(lock.as_ptr(), 1, word) != 0
}

fn lock_kept(lock: &AtomicI64) {
    let repair = REPAIR.load(Ordering::Relaxed);
    if repair {
        give(lock, wake);
    }
    if let Some(n) = counted(&KEPT) {
        tracing::warn!(count = n, repair, "a movement step was left out while it held its node's lock");
    }
}

extern "system" fn whole_left_out(step: usize, kind: u32) -> u8 {
    let (kind, bit) = if kind as u8 != 0 { (0, 1) } else { (1, 2) };
    let (state, lock) = unsafe {
        let node = ((step + NODE) as *const usize).read();
        (AtomicU8::from_ptr((step + STATE) as *mut u8), AtomicI64::from_ptr((node + LOCK) as *mut i64))
    };
    let between = state.load(Ordering::Relaxed) & bit == 0;
    let without = WAITING.load(Ordering::Acquire) != 0 && note(step, kind, false);
    if between && !without {
        lock_kept(lock);
        if REPAIR.load(Ordering::Relaxed) {
            state.fetch_or(bit, Ordering::Relaxed);
        }
    }
    1
}

extern "system" fn half_of_first(step: usize, node: usize, takes: u8, left_out: u8) -> u8 {
    half(step, 0, unsafe { AtomicI64::from_ptr((node + LOCK) as *mut i64) }, takes != 0, left_out != 0).into()
}

extern "system" fn half_of_second(step: usize, node: usize, takes: u8, left_out: u8) -> u8 {
    half(step, 1, unsafe { AtomicI64::from_ptr((node + LOCK) as *mut i64) }, takes != 0, left_out != 0).into()
}

fn half(step: usize, kind: u8, lock: &AtomicI64, takes: bool, left_out: bool) -> bool {
    if takes {
        note(step, kind, left_out);
        return left_out;
    }
    match (left_out, note(step, kind, false)) {
        (true, false) => lock_kept(lock),
        (false, true) => {
            let repair = REPAIR.load(Ordering::Relaxed);
            let taken = repair && take(lock, PATIENCE);
            if let Some(n) = counted(&NEVER_TAKEN) {
                tracing::warn!(count = n, repair, taken, "a movement step was to give back a lock it never took");
            }
            return repair && !taken;
        }
        _ => {}
    }
    left_out
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Off,
    Count,
    Repair,
}

fn asked(value: Option<&str>) -> Mode {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => Mode::Off,
        Some("1" | "on" | "true" | "yes") => Mode::Repair,
        _ => Mode::Count,
    }
}

unsafe fn put(base: usize) -> bool {
    let places = [WHOLE, FIRST_KIND, SECOND_KIND];
    if !unsafe {
        as_known("step locks", base, &places) && as_known("step locks", base, &[QUESTION, FIRST_KIND_IN, SECOND_KIND_IN, WAKE])
    } {
        return false;
    }
    ASK.store(base + QUESTION.0, Ordering::Release);
    WAKE_AT.store(base + WAKE.0, Ordering::Release);
    let hooks = [leila_step_whole, leila_step_first_kind, leila_step_second_kind].map(|f| f as *const () as usize);
    let done = unsafe {
        all_or_none(base, places, |i, at| leila_loader::call_site(at, places[i].1.try_into().expect("a call"), hooks[i]))
    };
    match &done {
        Ok(()) => tracing::info!(repair = REPAIR.load(Ordering::Relaxed), "step locks: watched"),
        Err(e) => tracing::warn!("step locks: not watched ({e})"),
    }
    done.is_ok()
}

#[derive(Default)]
struct Still {
    frame: u32,
    seconds: u64,
}

impl Still {
    fn second(&mut self, frame: u32) -> bool {
        if frame != self.frame || frame == 0 {
            *self = Still { frame, seconds: 0 };
            return false;
        }
        self.seconds += 1;
        self.seconds == STANDS.as_secs()
    }
}

#[repr(C)]
struct ThreadEntry {
    size: u32,
    usage: u32,
    thread: u32,
    process: u32,
    rest: [u32; 3],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(what: u32, process: u32) -> isize;
    fn Thread32First(snapshot: isize, entry: *mut ThreadEntry) -> i32;
    fn Thread32Next(snapshot: isize, entry: *mut ThreadEntry) -> i32;
    fn CloseHandle(handle: isize) -> i32;
    fn GetCurrentThreadId() -> u32;
}

fn threads() -> Vec<u32> {
    const THREADS: u32 = 4;
    let mut ids = Vec::new();
    let mut entry = ThreadEntry { size: size_of::<ThreadEntry>() as u32, usage: 0, thread: 0, process: 0, rest: [0; 3] };
    unsafe {
        let me = GetCurrentThreadId();
        let list = CreateToolhelp32Snapshot(THREADS, 0);
        if list == -1 {
            return ids;
        }
        let mut more = Thread32First(list, &mut entry);
        while more != 0 {
            if entry.process == std::process::id() && entry.thread != me {
                ids.push(entry.thread);
            }
            more = Thread32Next(list, &mut entry);
        }
        CloseHandle(list);
    }
    ids
}

fn stacks(title: std::ops::Range<usize>) -> String {
    let mut all: Vec<(Vec<String>, Vec<u32>)> = Vec::new();
    for id in threads() {
        let stack = leila_loader::stack_of(id, title.clone());
        match all.iter_mut().find(|(known, _)| *known == stack) {
            Some((_, ids)) => ids.push(id),
            None => all.push((stack, vec![id])),
        }
    }
    let mut text = String::new();
    for (stack, ids) in all {
        text += &format!("  {} threads {ids:?}\n", ids.len());
        for (i, place) in stack.iter().enumerate() {
            text += &format!("    #{i:<2} {place}\n");
        }
    }
    text
}

fn watch(title: std::ops::Range<usize>) {
    const MOST: u32 = 3;
    let (mut still, mut written) = (Still::default(), 0);
    while written < MOST {
        std::thread::sleep(Duration::from_secs(1));
        let frame = unsafe { AtomicU32::from_ptr((title.start + FRAMES) as *mut u32) }.load(Ordering::Relaxed);
        if still.second(frame) {
            written += 1;
            leila_loader::log_crash(&format!(
                "standstill: no new frame for {} s (frame {frame}); locks kept {}, never taken {}\n{}",
                STANDS.as_secs(),
                KEPT.load(Ordering::Relaxed),
                NEVER_TAKEN.load(Ordering::Relaxed),
                stacks(title.clone())
            ));
        }
    }
}

pub(crate) fn install(hash: &str, base: usize, size: usize) {
    let mode = asked(std::env::var("LEILA_STEP_LOCK").ok().as_deref());
    if hash != crate::hooks::RETAIL_BUILD || mode == Mode::Off {
        return;
    }
    REPAIR.store(mode == Mode::Repair, Ordering::Relaxed);
    unsafe { put(base) };
    if let Err(e) = std::thread::Builder::new().name("standstill".into()).spawn(move || watch(base..base + size)) {
        tracing::warn!("standstill: not watched ({e})");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::title_guards::copied;

    static ALONE: Mutex<()> = Mutex::new(());
    const LOW: i64 = 0x1234_5678;

    fn upper(lock: &AtomicI64) -> i64 {
        assert_eq!(lock.load(Ordering::Relaxed) & 0xFFFF_FFFF, LOW);
        lock.load(Ordering::Relaxed) >> 32
    }

    extern "system" fn a_wake(lock: *mut i64, by: u32, word: *mut i64) -> u8 {
        let (lock, word) = unsafe { (AtomicI64::from_ptr(lock), &mut *word) };
        assert_eq!(by, 1);
        match lock.compare_exchange(*word, *word + ONE, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {
                WOKEN.fetch_add(1, Ordering::Relaxed);
                1
            }
            Err(now) => {
                *word = now;
                0
            }
        }
    }
    static WOKEN: AtomicU64 = AtomicU64::new(0);

    fn counts() -> [u64; 3] {
        [&KEPT, &NEVER_TAKEN, &WOKEN].map(|c| c.load(Ordering::Relaxed))
    }

    #[test]
    fn a_lock_left_behind_is_given_back_and_one_sleeper_woken() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        WAKE_AT.store(a_wake as *const () as usize, Ordering::Relaxed);
        for (repair, sleepers) in [(false, 0), (true, 0), (true, 2)] {
            REPAIR.store(repair, Ordering::Relaxed);
            let lock = AtomicI64::new(LOW + ONE);
            let before = counts();
            assert!(!half(0x1000, 0, &lock, true, false));
            assert!(take(&lock, Duration::ZERO));
            lock.fetch_sub(sleepers * ONE, Ordering::Relaxed);
            assert!(half(0x1000, 0, &lock, false, true));
            assert_eq!(upper(&lock), if repair { 1 - sleepers } else { 0 });
            assert_eq!(counts(), [before[0] + 1, before[1], before[2] + u64::from(sleepers > 0)]);
        }
        let lock = AtomicI64::new(LOW + ONE);
        let before = counts();
        for left_out in [false, true] {
            assert_eq!(half(0x1000, 1, &lock, true, left_out), left_out);
            assert_eq!(half(0x1000, 1, &lock, false, left_out), left_out);
        }
        assert_eq!((counts(), upper(&lock), WAITING.load(Ordering::Relaxed)), (before, 1, 0));
    }

    #[test]
    fn a_second_half_without_the_lock_takes_it_first_or_is_left_out() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        REPAIR.store(false, Ordering::Relaxed);
        let lock = AtomicI64::new(LOW + ONE);
        assert!(half(0x2000, 0, &lock, true, true));
        assert!(!half(0x2000, 0, &lock, false, false), "counting changes no answer");
        assert_eq!(upper(&lock), 1);

        REPAIR.store(true, Ordering::Relaxed);
        assert!(half(0x2000, 0, &lock, true, true));
        assert!(!half(0x3000, 0, &lock, false, false));
        assert!(!half(0x2000, 0, &lock, false, false));
        assert_eq!(upper(&lock), 0, "taken, for the title to give back");

        assert!(half(0x2000, 0, &lock, true, true));
        let from = Instant::now();
        assert!(half(0x2000, 0, &lock, false, false));
        assert!(from.elapsed() >= PATIENCE);
        assert_eq!(upper(&lock), 0);
        REPAIR.store(false, Ordering::Relaxed);
    }

    #[test]
    fn a_whole_step_left_out_between_its_halves() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        WAKE_AT.store(a_wake as *const () as usize, Ordering::Relaxed);
        let node = [0i64, LOW];
        let mut step = [0u64; 16];
        step[NODE / 8] = node.as_ptr() as u64;
        let at = step.as_mut_ptr() as usize;
        let lock = unsafe { AtomicI64::from_ptr((node.as_ptr() as usize + LOCK) as *mut i64) };
        let state = || unsafe { ((at + STATE) as *const u8).read_volatile() };
        for (kind, bit) in [(1, 1), (0, 2)] {
            REPAIR.store(true, Ordering::Relaxed);
            lock.store(LOW, Ordering::Relaxed);
            unsafe { ((at + STATE) as *mut u8).write_volatile(3 & !bit) };
            let before = counts();
            assert_eq!(whole_left_out(at, kind), 1);
            assert_eq!((upper(lock), state(), counts()[0]), (1, 3, before[0] + 1));
            assert_eq!(whole_left_out(at, kind), 1);
            assert_eq!((upper(lock), counts()[0]), (1, before[0] + 1));
        }
        REPAIR.store(false, Ordering::Relaxed);
    }

    #[test]
    fn the_calls_find_step_node_and_half() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        extern "system" fn question(answer: usize, _: usize) -> u8 {
            answer as u8
        }
        ASK.store(question as *const () as usize, Ordering::Relaxed);
        REPAIR.store(false, Ordering::Relaxed);
        let node = [0i64, LOW];
        let mut step = [0u64; 16];
        step[NODE / 8] = node.as_ptr() as u64;
        let make = |inner: &[u8], node_in: &[u8], hook: unsafe extern "C" fn(), stack: u8, pops: &[u8]| {
            let mut code = vec![0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20];
            code.extend([0x48, 0x89, 0xD6, 0xE8, 8, 0, 0, 0]);
            code.extend([0x48, 0x83, 0xC4, 0x20, 0x5B, 0x5F, 0x5E, 0xC3]);
            code.extend(inner);
            code.extend(node_in);
            code.extend([0x44, 0x89, 0xCB, 0x48, 0xB8]);
            code.extend((hook as *const () as u64).to_le_bytes());
            code.extend([0xFF, 0xD0, 0x48, 0x83, 0xC4, stack]);
            code.extend(pops);
            let base = copied::image(&[(0, code.leak())]);
            unsafe { std::mem::transmute::<usize, extern "system" fn(usize, usize, usize, u32) -> u8>(base) }
        };
        let first = make(FIRST_KIND_IN.1, &[0x4C, 0x89, 0xC7], leila_step_first_kind, 0x50, &[0x5B, 0x5D, 0x5F, 0x5E, 0x41, 0x5C, 0x41, 0x5E, 0x41, 0x5F, 0xC3]);
        let second = make(SECOND_KIND_IN.1, &[0x4C, 0x89, 0xC6], leila_step_second_kind, 0x40, &[0x5B, 0x5F, 0x5E, 0x41, 0x5E, 0x41, 0x5F, 0xC3]);
        let (at, node_at) = (step.as_mut_ptr() as usize, node.as_ptr() as usize);
        for (f, kind) in [(first, 0u8), (second, 1)] {
            let before = counts();
            assert_eq!(f(0, at, node_at, 1), 0);
            assert_eq!(f(1, at, node_at, 0x100), 1);
            assert_eq!(counts()[0], before[0] + 1);
            assert_eq!(f(1, at, node_at, 1), 1);
            assert!(WITHOUT.lock().unwrap().as_ref().unwrap().contains(&(at, kind)));
            assert_eq!(f(0, at, node_at, 0), 0);
            assert_eq!(counts()[1], before[1] + 1);
            assert_eq!(WAITING.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn all_three_questions_or_none() {
        copied::refuses_any_other_byte(&[WHOLE, FIRST_KIND, SECOND_KIND, QUESTION, FIRST_KIND_IN, SECOND_KIND_IN, WAKE], put);
        for (rva, code) in [WHOLE, FIRST_KIND, SECOND_KIND] {
            let to = i32::from_le_bytes(code[1..].try_into().unwrap());
            assert_eq!((rva + 5).wrapping_add_signed(to as isize), QUESTION.0);
        }
    }

    #[test]
    fn the_switch_counts_unless_told() {
        assert_eq!([None, Some(""), Some("count")].map(asked), [Mode::Count; 3]);
        assert_eq!([Some("0"), Some("Off ")].map(asked), [Mode::Off; 2]);
        assert_eq!(asked(Some("1")), Mode::Repair);
    }

    #[test]
    fn a_standstill_is_written_once() {
        let mut still = Still::default();
        assert!((0..100).all(|_| !still.second(0)), "before the first frame");
        assert!(!still.second(7));
        let written: Vec<_> = (1..=60).filter(|_| still.second(7)).collect();
        assert_eq!(written, [15]);
        assert!(!still.second(8));
        assert_eq!((1..=20).filter(|_| still.second(8)).count(), 1);
    }

    #[test]
    fn the_threads_stacks_are_written() {
        let (stop, wait) = std::sync::mpsc::channel::<()>();
        let sleeper = std::thread::spawn(move || drop(wait.recv()));
        std::thread::sleep(Duration::from_millis(50));
        let text = stacks(0..0);
        assert!(text.contains("threads [") && text.contains("#0 "), "{text}");
        drop(stop);
        sleeper.join().unwrap();
    }
}
