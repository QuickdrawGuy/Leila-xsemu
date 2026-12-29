use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{EXCEPTION_BREAKPOINT, GetLastError, SetLastError};
use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS;

type Code = (usize, &'static [u8]);

const POOL_BREAK: Code = (0x3_1F50, &[0xCC, 0x48, 0x89, 0xE9, 0xE8]);
const POOL_READ: Code =
    (0x3_1EE0, &[0x48, 0x8D, 0x05, 0x59, 0xC4, 0x77, 0x07, 0x4E, 0x8B, 0x34, 0xE0, 0x40, 0x84, 0xED, 0x0F, 0x84]);
const POOL_ON: usize = 0x3_1EF4;
const POOL_STATES: usize = 0x77A_E340;
const POOLS: u64 = 6;

const CONTEXT_BREAK: Code = (0x8F_67E7, &[0xCC]);
const CONTEXT_READ: Code = (
    0x8F_6607,
    &[0x48, 0x8B, 0x0D, 0x2A, 0x47, 0x0B, 0x09, 0x48, 0x8B, 0x41, 0x20, 0x3D, 0xFE, 0xFF, 0x01, 0, 0x0F, 0x84, 0xCA, 0x01, 0, 0],
);
const CONTEXT_POOL: usize = 0x99A_AD38;
const CONTEXT_FREE: usize = 0x20;
const NONE: u64 = 0x1_FFFE;
const NUMBER: u64 = 0x1_FFFF;
const FROM_READ: u64 = 0xFFFF_FFFF_0000_0000;

const POOL_WAIT: Duration = Duration::from_secs(10);
const CONTEXT_WAIT: Duration = Duration::from_secs(5);
const LINES: u32 = 8;

static BASE: AtomicUsize = AtomicUsize::new(0);

struct At {
    rva: usize,
    rax: u64,
    rsi: u64,
    r12: u64,
    r14: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Leave,
    On { rva: usize, r14: Option<u64> },
}

fn until<T>(most: Duration, mut ready: impl FnMut() -> Option<T>) -> Option<T> {
    let from = Instant::now();
    loop {
        if let Some(answer) = ready() {
            return Some(answer);
        }
        if from.elapsed() >= most {
            return None;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn next(at: &At, state: impl Fn(usize) -> u64, free: impl Fn() -> Option<u64>, most: (Duration, Duration)) -> Next {
    if at.rva == POOL_BREAK.0 && at.r14 == 0 && at.r12 < POOLS {
        let pool = at.r12 as usize;
        return match until(most.0, || Some(state(pool)).filter(|&word| word != 0)) {
            Some(word) => Next::On { rva: POOL_ON, r14: Some(word) },
            None => Next::Leave,
        };
    }
    if at.rva == CONTEXT_BREAK.0 && at.rax as u32 as u64 == NONE && at.rsi == FROM_READ && free().is_some() {
        return match until(most.1, || free().filter(|head| head & NUMBER != NONE)) {
            Some(_) => Next::On { rva: CONTEXT_READ.0, r14: None },
            None => Next::Leave,
        };
    }
    Next::Leave
}

pub(crate) unsafe fn answer(info: *mut EXCEPTION_POINTERS) -> bool {
    let base = BASE.load(Ordering::Relaxed);
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
    if base == 0 || record.ExceptionCode != EXCEPTION_BREAKPOINT {
        return false;
    }
    let rva = (record.ExceptionAddress as usize).wrapping_sub(base);
    if rva != POOL_BREAK.0 && rva != CONTEXT_BREAK.0 {
        return false;
    }
    let last = unsafe { GetLastError() };
    let from = Instant::now();
    let at = At { rva, rax: context.Rax, rsi: context.Rsi, r12: context.R12, r14: context.R14 };
    let state = |pool: usize| unsafe { AtomicU64::from_ptr((base + POOL_STATES + pool * 8) as *mut u64) }.load(Ordering::Acquire);
    let free = || {
        let list = unsafe { AtomicUsize::from_ptr((base + CONTEXT_POOL) as *mut usize) }.load(Ordering::Acquire);
        (list != 0).then(|| unsafe { AtomicU64::from_ptr((list + CONTEXT_FREE) as *mut u64) }.load(Ordering::Acquire))
    };
    let next = next(&at, state, free, (POOL_WAIT, CONTEXT_WAIT));
    if let Next::On { rva, r14 } = &next {
        context.Rip = (base + rva) as u64;
        if let Some(word) = r14 {
            context.R14 = *word;
        }
        static SAID: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
        let pool = at.rva == POOL_BREAK.0;
        let times = SAID[usize::from(pool)].fetch_add(1, Ordering::Relaxed) + 1;
        if times <= LINES {
            let what = if pool { "a frame pool was asked before it was set up" } else { "a frame's jobs found every context in use" };
            tracing::warn!("{what}: waited {:.1} ms, and the title goes on ({times} times)", from.elapsed().as_secs_f64() * 1e3);
        }
    }
    unsafe { SetLastError(last) };
    next != Next::Leave
}

pub unsafe fn wait_at_title_breaks(known: bool, base: usize) {
    if !known || leila_core::switch::off("LEILA_TITLE_WAITS") {
        return;
    }
    for (rva, code) in [POOL_BREAK, POOL_READ, CONTEXT_BREAK, CONTEXT_READ] {
        if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) } != code {
            tracing::warn!("title waits: other code at title+{rva:#x}; its two early stops stay");
            return;
        }
    }
    BASE.store(base, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const SHORT: (Duration, Duration) = (Duration::from_millis(3), Duration::from_millis(3));
    const LONG: (Duration, Duration) = (Duration::from_secs(20), Duration::from_secs(20));

    fn pool(r12: u64, r14: u64) -> At {
        At { rva: POOL_BREAK.0, rax: 0, rsi: 0, r12, r14 }
    }

    fn context(rax: u64, rsi: u64) -> At {
        At { rva: CONTEXT_BREAK.0, rax, rsi, r12: 0, r14: 0 }
    }

    fn rel(code: Code, at: usize) -> usize {
        let word = i32::from_le_bytes(code.1[at..at + 4].try_into().unwrap());
        (code.0 + at + 4).wrapping_add_signed(word as isize)
    }

    #[test]
    fn the_titles_code_names_these_places() {
        assert_eq!(rel(POOL_READ, 3), POOL_STATES);
        assert_eq!(POOL_READ.0 + POOL_READ.1.len() + 4, POOL_ON);
        assert_eq!(rel(CONTEXT_READ, 3), CONTEXT_POOL);
        assert_eq!(CONTEXT_READ.1[10] as usize, CONTEXT_FREE);
        assert_eq!(rel(CONTEXT_READ, 18), CONTEXT_BREAK.0);
    }

    #[test]
    fn a_pool_is_waited_for_only_while_it_was_never_set_up() {
        let asks = Cell::new(0);
        let written_later = |p: usize| {
            assert_eq!(p, 4);
            asks.set(asks.get() + 1);
            if asks.get() < 3 { 0 } else { 0x40_0000_0010 }
        };
        let none = || -> Option<u64> { panic!("the other place") };
        assert_eq!(next(&pool(4, 0), written_later, none, LONG), Next::On { rva: POOL_ON, r14: Some(0x40_0000_0010) });
        assert_eq!(asks.get(), 3);
        assert_eq!(next(&pool(4, 0), |_| 0, none, SHORT), Next::Leave);
        let unasked = |_: usize| -> u64 { panic!("not asked") };
        assert_eq!(next(&pool(4, 0x40_0000_0010), unasked, none, LONG), Next::Leave);
        assert_eq!(next(&pool(6, 0), unasked, none, LONG), Next::Leave);
    }

    #[test]
    fn a_context_is_waited_for_and_taken_by_the_titles_own_read() {
        let unasked = |_: usize| -> u64 { panic!("the other place") };
        let asks = Cell::new(0);
        let given_back = || {
            asks.set(asks.get() + 1);
            Some(if asks.get() < 4 { 0x7_0000_0000 | NONE } else { 0x8_0000_0000 | 5 })
        };
        let here = context(0x7_0000_0000 | NONE, FROM_READ);
        assert_eq!(next(&here, unasked, given_back, LONG), Next::On { rva: CONTEXT_READ.0, r14: None });
        assert_eq!(asks.get(), 4);
        assert_eq!(next(&here, unasked, || Some(NONE), SHORT), Next::Leave);
        assert_eq!(next(&here, unasked, || None, LONG), Next::Leave);
        assert_eq!(next(&context(NONE, 0), unasked, || Some(5), LONG), Next::Leave);
        assert_eq!(next(&context(5, FROM_READ), unasked, || Some(5), LONG), Next::Leave);
        let elsewhere = At { rva: CONTEXT_BREAK.0 + 1, ..here };
        assert_eq!(next(&elsewhere, unasked, || Some(5), LONG), Next::Leave);
    }
}
