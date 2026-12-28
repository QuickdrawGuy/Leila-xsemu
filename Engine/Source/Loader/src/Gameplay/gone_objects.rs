use std::cell::Cell;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, GetLastError, SetLastError};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_POINTERS};

type Code = (usize, &'static [u8]);

const CALL: Code = (0x3DE_5CEA, &[0x49, 0x8B, 0x3F, 0x48, 0x89, 0xF9]);
const CALL_ON: Code = (0x3DE_5E47, &[0x4C, 0x8D, 0x25, 0xB2, 0xDA, 0x76, 0x02, 0xE9]);
const LIST: Code = (0x3DE_39F1, &[0x3B, 0x50, 0x08, 0x73, 0x11, 0x0F, 0xAF, 0x50, 0x10]);
const LIST_ON: Code = (0x3DE_82F7, &[0x49, 0x83, 0x45, 0x00, 0xF8]);
const SEARCH: Code = (0x4AA_D563, &[0x49, 0x8B, 0x4E, 0x08, 0xE8]);
const SEARCH_ON: Code = (0x4AA_D5E9, &[0x31, 0xED, 0x89, 0xE8, 0x48, 0x83, 0xC4, 0x78]);
const STEP: Code = (0x3DE_2671, &[0x69, 0xC0, 0x15, 0x33, 0x00, 0x00, 0x0F, 0xB7, 0xD8]);

const TOP: u64 = 0x90;
const FRAME: u64 = 0x48;
const LINES: u32 = 8;

const AGAIN: u32 = 64;
const TOO_SOON: Duration = Duration::from_millis(100);

type Last = (u64, Option<Instant>, u32);

fn again((was, since, times): Last, place: u64, now: Instant) -> (Last, bool) {
    match since {
        Some(first) if was == place && now.saturating_duration_since(first) < TOO_SOON => {
            ((was, since, times.saturating_add(1)), times < AGAIN)
        }
        _ => ((place, Some(now), 1), true),
    }
}

fn gets_on(place: u64) -> bool {
    thread_local! {
        static LAST: Cell<Last> = const { Cell::new((0, None, 0)) };
    }
    LAST.try_with(|last| {
        let (next, on) = again(last.get(), place, Instant::now());
        last.set(next);
        on
    })
    .unwrap_or(false)
}

static BASE: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, PartialEq, Eq)]
struct On {
    place: usize,
    rva: usize,
    top: Option<u64>,
}

fn tested(next: u64) -> bool {
    let step = |at: u32| ((next >> at) as u16).wrapping_mul(0x3315);
    match step(0) {
        0x9F..=0xA4 => true,
        0x21..=0x2B => (0xA5..=0xB5).contains(&step(16)),
        _ => false,
    }
}

fn way_on(rva: usize, address: u64, c: &CONTEXT, word: impl Fn(u64) -> Option<u64>) -> Option<On> {
    if rva == CALL.0 && address == 0 && c.R15 == 0 {
        let state = word(c.Rsp + 0x58)?;
        let top = word(c.R13)?;
        let first = top.checked_sub(c.R14.checked_mul(8)?)?;
        let sound = (1..=255).contains(&c.R14)
            && state.checked_add(TOP) == Some(c.R13)
            && word(word(state.checked_add(FRAME)?)?)? == c.Rsi
            && word(first)? == 0
            && tested(word(c.Rsi)?);
        return sound.then_some(On { place: 0, rva: CALL_ON.0, top: Some(first + 8) });
    }
    if rva == LIST.0 && address == 8 && c.Rax == 0 {
        let sound = word(c.R13)? == c.Rcx.checked_add(16)? && word(c.Rcx)? == 0;
        return sound.then_some(On { place: 1, rva: LIST_ON.0, top: None });
    }
    let first_turn = (c.R14, c.R15, c.Rbx, c.Rbp) == (0, 0x40, 0, 0);
    (rva == SEARCH.0 && address == 8 && first_turn).then_some(On { place: 2, rva: SEARCH_ON.0, top: None })
}

fn word(address: u64) -> Option<u64> {
    crate::crash::readable(address as usize, 8).then(|| unsafe { (address as *const u64).read_unaligned() })
}

pub(crate) unsafe fn answer(info: *mut EXCEPTION_POINTERS) -> bool {
    let base = BASE.load(Ordering::Relaxed);
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
    if base == 0
        || record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION
        || record.NumberParameters < 2
        || record.ExceptionInformation[0] != 0
    {
        return false;
    }
    let rva = (context.Rip as usize).wrapping_sub(base);
    if ![CALL.0, LIST.0, SEARCH.0].contains(&rva) {
        return false;
    }
    let last = unsafe { GetLastError() };
    let place = if rva == SEARCH.0 { word(context.Rsp + 0x60).unwrap_or(0) } else { context.Rsi };
    let on = way_on(rva, record.ExceptionInformation[1] as u64, context, word).filter(|_| gets_on(place));
    if let Some(on) = &on {
        let script = word(context.Rsp + 0x50).and_then(|program| word(program.checked_add(0x10)?)).unwrap_or(0) as u32;
        if let Some(top) = on.top {
            unsafe { (context.R13 as *mut u64).write(top) };
            context.Rbp = context.R13 - TOP;
        }
        context.Rip = (base + on.rva) as u64;
        static SAID: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
        let times = SAID[on.place].fetch_add(1, Ordering::Relaxed).saturating_add(1);
        if times <= LINES || times.is_power_of_two() {
            match on.place {
                0 => tracing::warn!("script {script:#010x} called an object that is gone: answered 0, and the title goes on ({times} times)"),
                1 => tracing::warn!("script {script:#010x} read a list that is gone: answered 0, and the title goes on ({times} times)"),
                _ => tracing::warn!("a search met an entity without a model: no match, and the title goes on ({times} times)"),
            }
        }
    }
    unsafe { SetLastError(last) };
    on.is_some()
}

pub unsafe fn answer_gone_objects(known: bool, base: usize) {
    if !known || !leila_core::switch::on("LEILA_GONE_OBJECTS") {
        return;
    }
    for (rva, code) in [CALL, CALL_ON, LIST, LIST_ON, SEARCH, SEARCH_ON, STEP] {
        if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) } != code {
            tracing::warn!("gone objects: other code at title+{rva:#x}; reads through them stay the title's end");
            return;
        }
    }
    BASE.store(base, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const PUSH_AND_JUMP: u64 = 0x4C45_1457;
    const JUMP: u64 = 0xA620;

    fn context() -> CONTEXT {
        unsafe { std::mem::zeroed() }
    }

    fn call() -> (CONTEXT, HashMap<u64, u64>) {
        let mut c = context();
        (c.Rsp, c.R13, c.R14, c.Rsi) = (0x1000, 0x2090, 3, 0x5000);
        let memory = [(0x1058, 0x2000), (0x2090, 0x3020), (0x2048, 0x4000), (0x4000, 0x5000), (0x3008, 0), (0x5000, PUSH_AND_JUMP)];
        (c, memory.into())
    }

    fn ask(rva: usize, address: u64, c: &CONTEXT, memory: &HashMap<u64, u64>) -> Option<On> {
        way_on(rva, address, c, |at| memory.get(&at).copied())
    }

    #[test]
    fn only_steps_that_branch_on_the_answer_count() {
        assert!(tested(PUSH_AND_JUMP) && tested(JUMP));
        assert!(!tested(0x1457_1457) && !tested(0x4C45) && !tested(0));
    }

    #[test]
    fn a_tested_call_is_answered_in_the_objects_place() {
        let (c, memory) = call();
        let on = Some(On { place: 0, rva: CALL_ON.0, top: Some(0x3010) });
        assert_eq!(ask(CALL.0, 0, &c, &memory), on);
        assert_eq!(ask(CALL.0, 8, &c, &memory), None);
        assert_eq!(ask(CALL.0 + 3, 0, &c, &memory), None);
        assert_eq!(ask(CALL.0, 0, &CONTEXT { R15: 0x10, ..c }, &memory), None);
        assert_eq!(ask(CALL.0, 0, &CONTEXT { R14: 0, ..c }, &memory), None);
        for at in memory.keys() {
            let mut other = memory.clone();
            other.insert(*at, 0x77);
            assert_eq!(ask(CALL.0, 0, &c, &other), None, "{at:#x}");
            other.remove(at);
            assert_eq!(ask(CALL.0, 0, &c, &other), None, "{at:#x}");
        }
    }

    #[test]
    fn a_place_asked_for_ever_is_not_answered_for_ever() {
        let start = Instant::now();
        let mut last: Last = (0, None, 0);
        let mut ask = |place, after| {
            let (next, on) = again(last, place, start + Duration::from_millis(after));
            last = next;
            on
        };
        assert!((0..AGAIN).all(|_| ask(7, 0)));
        assert!(!ask(7, 1) && !ask(7, 99), "again and again");
        assert!(ask(8, 99), "another place");
        assert!((0..500).all(|n| ask(7, 200 + n * 2)), "each tenth of a second anew");
    }

    #[test]
    fn a_list_that_is_gone_gives_0() {
        let mut c = context();
        (c.R13, c.Rcx, c.Rdx) = (0x2090, 0x3000, 7);
        let memory = HashMap::from([(0x2090, 0x3010), (0x3000, 0)]);
        assert_eq!(ask(LIST.0, 8, &c, &memory), Some(On { place: 1, rva: LIST_ON.0, top: None }));
        assert_eq!(ask(LIST.0, 0x10, &c, &memory), None);
        assert_eq!(ask(LIST.0, 8, &c, &HashMap::from([(0x2090, 0x3018), (0x3000, 0)])), None);
        assert_eq!(ask(LIST.0, 8, &c, &HashMap::from([(0x2090, 0x3010), (0x3000, 5)])), None);
    }

    #[test]
    fn a_search_ends_only_before_its_first_turn() {
        let c = CONTEXT { R15: 0x40, ..context() };
        let none = HashMap::new();
        assert_eq!(ask(SEARCH.0, 8, &c, &none), Some(On { place: 2, rva: SEARCH_ON.0, top: None }));
        assert_eq!(ask(SEARCH.0, 8, &CONTEXT { Rbx: 1, ..c }, &none), None);
        assert_eq!(ask(SEARCH.0, 0x20, &c, &none), None);
    }
}
