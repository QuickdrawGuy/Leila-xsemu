use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use windows_sys::Win32::Foundation::{EXCEPTION_SINGLE_STEP, GetLastError, SetLastError};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, CONTEXT_DEBUG_REGISTERS_AMD64, EXCEPTION_POINTERS,
    GetThreadContext, SetThreadContext,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, TLS_OUT_OF_INDEXES, TlsAlloc, TlsGetValue, TlsSetValue,
};

use crate::crash::{Aligned16, locate};

const WORDS: [usize; 3] = [0x188, 0x198, 0x1a8];
const SMALL: u64 = 0x1_0000;
const LOGGED_SMALL: u32 = 16;

const DR7_OURS: u64 = 0b01_0101 | (0x999 << 16);
const DR7_MASK: u64 = 0b11_1111 | (0xfff << 16);
const DR6_STEP: u64 = 1 << 14;
const CONTEXT_DEBUG: u32 = 0x10;

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
const EXCEPTION_CONTINUE_EXECUTION: i32 = -1;

const STATE: usize = 0b111;
const NONE: usize = 0;
const TESTING: usize = 1;
const ARMED: usize = 2;
const NOT_SET: usize = 3;
const NOT_FIRING: usize = 4;
const SMALL_SEEN: usize = 1 << 3;
const COUNT_SHIFT: [u32; 3] = [4, 24, 44];
const COUNT_MAX: usize = 0xf_ffff;

static SLOT: OnceLock<u32> = OnceLock::new();

static THREADS_ARMED: AtomicU32 = AtomicU32::new(0);
static THREADS_NOT_SET: AtomicU32 = AtomicU32::new(0);
static THREADS_NOT_FIRING: AtomicU32 = AtomicU32::new(0);
static HITS: AtomicU64 = AtomicU64::new(0);
static SMALL_HITS: AtomicU64 = AtomicU64::new(0);
static LOGGED: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug)]
pub struct TlsWatchCounts {
    pub threads_armed: u32,
    pub threads_not_set: u32,
    pub threads_not_firing: u32,
    pub hits: u64,
    pub small_hits: u64,
}

pub fn tls_watch_counts() -> TlsWatchCounts {
    TlsWatchCounts {
        threads_armed: THREADS_ARMED.load(Ordering::Relaxed),
        threads_not_set: THREADS_NOT_SET.load(Ordering::Relaxed),
        threads_not_firing: THREADS_NOT_FIRING.load(Ordering::Relaxed),
        hits: HITS.load(Ordering::Relaxed),
        small_hits: SMALL_HITS.load(Ordering::Relaxed),
    }
}

pub(crate) fn install() {
    let slot = unsafe { TlsAlloc() };
    if slot == TLS_OUT_OF_INDEXES {
        tracing::debug!("TLS write watch: no TLS slot free, nothing is watched");
        return;
    }
    if SLOT.set(slot).is_ok() {
        unsafe { AddVectoredExceptionHandler(1, Some(on_exception)) };
    }
}

fn state(slot: u32) -> usize {
    unsafe {
        let error = GetLastError();
        let state = TlsGetValue(slot).addr();
        SetLastError(error);
        state
    }
}

fn set_state(slot: u32, state: usize) {
    unsafe {
        let error = GetLastError();
        TlsSetValue(slot, std::ptr::without_provenance(state));
        SetLastError(error);
    }
}

fn count(state: usize, word: usize) -> usize {
    (state >> COUNT_SHIFT[word]) & COUNT_MAX
}

fn bump(state: usize, word: usize) -> usize {
    if count(state, word) == COUNT_MAX {
        state
    } else {
        state + (1 << COUNT_SHIFT[word])
    }
}

fn title_block() -> Option<usize> {
    let index = crate::tls::title_tls_index()?;
    let array: usize;
    unsafe {
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags))
    };
    if array == 0 {
        return None;
    }
    let block = unsafe { ((array + index as usize * 8) as *const usize).read() };
    (block != 0).then_some(block)
}

fn debug_registers() -> Option<Aligned16> {
    unsafe {
        let mut context = Aligned16(std::mem::zeroed());
        context.0.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64;
        (GetThreadContext(GetCurrentThread(), &mut context.0) != 0).then_some(context)
    }
}

pub(crate) fn arm_this_thread() {
    let Some(&slot) = SLOT.get() else { return };
    let Some(block) = title_block() else { return };
    let targets = WORDS.map(|word| (block + word) as u64);
    let set = block.is_multiple_of(8)
        && debug_registers().is_some_and(|mut context| {
            let c = &mut context.0;
            c.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64;
            [c.Dr0, c.Dr1, c.Dr2] = targets;
            c.Dr6 = 0;
            c.Dr7 = (c.Dr7 & !DR7_MASK) | DR7_OURS;
            unsafe { SetThreadContext(GetCurrentThread(), c) != 0 }
        })
        && debug_registers().is_some_and(|back| {
            let b = &back.0;
            [b.Dr0, b.Dr1, b.Dr2] == targets && b.Dr7 & DR7_MASK == DR7_OURS
        });
    let thread = unsafe { GetCurrentThreadId() };
    if !set {
        set_state(slot, NOT_SET);
        if THREADS_NOT_SET.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::debug!(
                thread,
                "TLS write watch: the debug registers did not read back as set, this thread is not watched"
            );
        }
        return;
    }
    set_state(slot, TESTING);
    for target in targets {
        let word = target as *mut u64;
        unsafe { word.write_volatile(word.read_volatile()) };
    }
    let tested = state(slot);
    if (0..WORDS.len()).all(|word| count(tested, word) == 1) {
        set_state(slot, ARMED);
        if THREADS_ARMED.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::debug!(thread, block, "TLS write watch: armed (the first thread)");
        }
    } else {
        set_state(slot, NOT_FIRING);
        if THREADS_NOT_FIRING.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::debug!(
                thread,
                "TLS write watch: the debug registers read back as set, but the test writes did not all fire"
            );
        }
    }
}

unsafe extern "system" fn on_exception(info: *mut EXCEPTION_POINTERS) -> i32 {
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
    if record.ExceptionCode != EXCEPTION_SINGLE_STEP {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let Some(&slot) = SLOT.get() else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    let mut state = state(slot);
    if matches!(state & STATE, NONE | NOT_SET) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let Some(block) = title_block() else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    if context.ContextFlags & CONTEXT_DEBUG == 0 {
        let Some(registers) = debug_registers() else {
            return EXCEPTION_CONTINUE_SEARCH;
        };
        let r = &registers.0;
        (context.Dr0, context.Dr1, context.Dr2, context.Dr3) = (r.Dr0, r.Dr1, r.Dr2, r.Dr3);
        (context.Dr6, context.Dr7) = (r.Dr6, r.Dr7);
        context.ContextFlags |= CONTEXT_DEBUG_REGISTERS_AMD64;
    }
    let registers = [context.Dr0, context.Dr1, context.Dr2];
    let mut ours = 0;
    for (i, word) in WORDS.into_iter().enumerate() {
        if context.Dr6 & (1 << i) == 0 || registers[i] != (block + word) as u64 {
            continue;
        }
        ours |= 1 << i;
        state = bump(state, i);
        if state & STATE == TESTING {
            continue;
        }
        HITS.fetch_add(1, Ordering::Relaxed);
        let value = unsafe { ((block + word) as *const u64).read_volatile() };
        if value != 0 && value < SMALL {
            state |= SMALL_SEEN;
            SMALL_HITS.fetch_add(1, Ordering::Relaxed);
            if LOGGED.fetch_add(1, Ordering::Relaxed) < LOGGED_SMALL {
                log_small(word, value, context);
            }
        }
    }
    if ours == 0 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    set_state(slot, state);
    context.Dr6 &= !ours;
    if context.Dr6 & DR6_STEP != 0 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    EXCEPTION_CONTINUE_EXECUTION
}

fn log_small(word: usize, value: u64, context: &CONTEXT) {
    let thread = unsafe { GetCurrentThreadId() };
    let frames: Vec<String> = crate::crash::unwind(*context)
        .into_iter()
        .skip(1)
        .map(|pc| locate(pc as usize))
        .collect();
    tracing::warn!(
        "TLS write watch: thread {thread} wrote {value:#x} to its title block +{word:#x}; \
         the writing instruction is the one before {} (a data breakpoint traps after the \
         write); return addresses: {}",
        locate(context.Rip as usize),
        frames.join(" ")
    );
}

pub(crate) fn at_assertion(block: usize) -> String {
    let Some(&slot) = SLOT.get() else {
        return "  TLS write watch: not installed".into();
    };
    let state = state(slot);
    let armed = match state & STATE {
        NONE => "this thread was never armed",
        TESTING => "this thread was armed, its test writes running",
        ARMED => "this thread was armed",
        NOT_SET => "this thread's debug registers did not read back as set",
        _ => "this thread's debug registers read back as set but its test writes did not fire",
    };
    let hits: Vec<String> = WORDS
        .iter()
        .enumerate()
        .map(|(i, word)| format!("+{word:#x} {}", count(state, i)))
        .collect();
    let seen = state & SMALL_SEEN != 0;
    let mut line = format!(
        "  TLS write watch: {armed}; hits on this thread: {}; small-value write recorded on this thread: {}",
        hits.join(", "),
        if seen { "yes" } else { "no" }
    );
    let small_now = WORDS.iter().any(|word| {
        let value = unsafe { ((block + word) as *const u64).read_volatile() };
        value != 0 && value < SMALL
    });
    if small_now && !seen {
        line.push_str(
            "; a word holds a small value no watched write on this thread left: it was written \
             by another thread, by the kernel during a system call (a hardware breakpoint set \
             this way does not fire on a kernel-mode write), or before this thread was armed",
        );
    }
    let c = tls_watch_counts();
    line.push_str(&format!(
        "; in the process: {} threads armed, {} not set, {} not firing, {} hits, {} small",
        c.threads_armed, c.threads_not_set, c.threads_not_firing, c.hits, c.small_hits
    ));
    line
}
