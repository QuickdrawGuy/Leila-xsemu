use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::title_guards::{Code, all_or_none, as_known};

const SIZE_OF: Code = (0x50C_EF40, &[0x85, 0xD2, 0x74, 0x2A, 0x41, 0x89, 0xD2, 0x44, 0x89, 0xC0, 0x31, 0xD2, 0x41, 0xF7, 0xF2, 0x48]);
const NEAR: Code = (0x5BB_10E0, &[0xE8, 0x5B, 0xDE, 0x51, 0xFF]);
const NAMED: Code = (0x5DC_1020, &[0xE8, 0x1B, 0xDF, 0x30, 0xFF]);
const CONTEXTS: Code = (0x5AD_A160, &[0xE8, 0xDB, 0x4D, 0x5F, 0xFF]);

const NEAR_PLACES: u32 = 3_000;
const NAMED_PLACES: u32 = 60_000;
const _: () = assert!(NAMED_PLACES + 0x1000 < 0xFFFE);

type SizeOf = extern "system" fn(usize, u32, u32, u32) -> u32;

static SIZE: AtomicUsize = AtomicUsize::new(0);

fn own(settings: usize, how_many: u32, name: u32, none: u32) -> u32 {
    let title = unsafe { std::mem::transmute::<usize, SizeOf>(SIZE.load(Ordering::Relaxed)) };
    title(settings, how_many, name, none)
}

extern "system" fn near(settings: usize, how_many: u32, name: u32, none: u32) -> u32 {
    own(settings, how_many, name, none).max(NEAR_PLACES)
}

extern "system" fn named(settings: usize, how_many: u32, name: u32, none: u32) -> u32 {
    own(settings, how_many, name, none).max(NAMED_PLACES)
}

extern "system" fn contexts(settings: usize, how_many: u32, name: u32, none: u32) -> u32 {
    let own = own(settings, how_many, name, none);
    if own < 0x8000 { own * 2 } else { own }
}

unsafe fn put<const N: usize>(base: usize, places: [Code; N], hooks: [SizeOf; N], what: &str) -> bool {
    if !unsafe { as_known(what, base, &places) && as_known(what, base, &[SIZE_OF]) } {
        return false;
    }
    SIZE.store(base + SIZE_OF.0, Ordering::Relaxed);
    let done = unsafe {
        all_or_none(base, places, |i, at| leila_loader::call_site(at, places[i].1.try_into().expect("a call"), hooks[i] as usize))
    };
    match &done {
        Ok(()) => tracing::info!("{what}: more room"),
        Err(e) => tracing::warn!("{what}: the title's size kept ({e})"),
    }
    done.is_ok()
}

unsafe fn put_lists(base: usize) -> bool {
    unsafe { put(base, [NEAR, NAMED], [near, named], "title lists") }
}

unsafe fn put_contexts(base: usize) -> bool {
    unsafe { put(base, [CONTEXTS], [contexts], "job contexts") }
}

enum Counts {
    Counted,
    Flags,
}

const POOLS: [(&str, usize, Counts); 4] = [
    ("things near the player", 0x98F_1478, Counts::Counted),
    ("things known by name", 0x98D_26A0, Counts::Counted),
    ("job contexts", 0x99A_AD38, Counts::Counted),
    ("records of 32 bytes", 0x8F2_3650, Counts::Flags),
];

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn ReadProcessMemory(process: isize, at: *const u8, to: *mut u8, len: usize, read: *mut usize) -> i32;
}

fn read(at: usize, to: &mut [u8]) -> bool {
    let mut got = 0;
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const u8, to.as_mut_ptr(), to.len(), &mut got) };
    ok != 0 && got == to.len()
}

fn long(at: usize) -> Option<usize> {
    let mut word = [0; 8];
    read(at, &mut word).then(|| usize::from_le_bytes(word))
}

fn taken(pointer: usize, counts: &Counts) -> Option<(u32, u32)> {
    let pool = long(pointer).filter(|&pool| pool > 0x1_0000)?;
    let mut head = [0; 0x28];
    if !read(pool, &mut head) {
        return None;
    }
    let word = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().expect("four bytes"));
    match counts {
        Counts::Counted => Some((word(0x10), word(0xC))),
        Counts::Flags => {
            let places = word(0x24);
            let mut flags = vec![0; places.min(0x2_0000) as usize];
            let taken = read(usize::from_le_bytes(head[..8].try_into().expect("eight bytes")), &mut flags);
            taken.then(|| (flags.iter().filter(|&&flag| flag & 1 != 0).count() as u32, places))
        }
    }
}

#[derive(Default)]
struct Peak(Option<u32>);

impl Peak {
    fn rises(&mut self, taken: u32, places: u32) -> Option<bool> {
        if places == 0 {
            return None;
        }
        let tenths = (u64::from(taken) * 10 / u64::from(places)).min(10) as u32;
        let line = match self.0 {
            None => true,
            Some(before) => tenths > before && tenths >= 5,
        };
        let warn = tenths >= 9 && self.0.is_none_or(|before| before < 9);
        self.0 = Some(self.0.unwrap_or(0).max(tenths));
        line.then_some(warn)
    }
}

fn watch(base: usize) {
    let mut peaks: [Peak; POOLS.len()] = Default::default();
    loop {
        std::thread::sleep(Duration::from_millis(500));
        for ((name, pointer, counts), peak) in POOLS.iter().zip(&mut peaks) {
            let Some((taken, places)) = taken(base + pointer, counts) else { continue };
            match peak.rises(taken, places) {
                Some(true) => tracing::warn!("title list nearly full: {name}, {taken} of {places}"),
                Some(false) => tracing::info!("title list: {name}, {taken} of {places}"),
                None => {}
            }
        }
    }
}

pub(crate) fn install(hash: &str, base: usize) {
    if hash != crate::hooks::RETAIL_BUILD {
        return;
    }
    unsafe {
        if !leila_core::switch::off("LEILA_TITLE_LISTS") {
            put_lists(base);
        }
        if leila_core::switch::on("LEILA_JOB_CONTEXTS") {
            put_contexts(base);
        }
    }
    if let Err(e) = std::thread::Builder::new().name("title lists".into()).spawn(move || watch(base)) {
        tracing::warn!("title lists: not watched ({e})");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::title_guards::copied;

    #[test]
    fn both_lists_or_none() {
        copied::refuses_any_other_byte(&[NEAR, NAMED, SIZE_OF], put_lists);
        copied::refuses_any_other_byte(&[CONTEXTS, SIZE_OF], put_contexts);
        for (rva, code) in [NEAR, NAMED, CONTEXTS] {
            let to = i32::from_le_bytes(code[1..].try_into().unwrap());
            assert_eq!((rva + 5).wrapping_add_signed(to as isize), SIZE_OF.0);
        }
    }

    #[test]
    fn the_titles_number_stays_where_it_is_larger() {
        extern "system" fn title(settings: usize, _: u32, _: u32, none: u32) -> u32 {
            if settings == 0 { none } else { settings as u32 }
        }
        SIZE.store(title as *const () as usize, Ordering::Relaxed);
        assert_eq!([near(1_500, 1, 2, 3), near(0, 0, 2, 7), near(4_000, 1, 2, 3)], [3_000, 3_000, 4_000]);
        assert_eq!([named(40_000, 1, 2, 3), named(61_000, 1, 2, 3)], [60_000, 61_000]);
        assert_eq!([contexts(300, 1, 2, 3), contexts(0x9000, 1, 2, 3)], [600, 0x9000]);
    }

    #[test]
    fn a_line_for_each_new_tenth_and_one_warning() {
        let mut peak = Peak::default();
        assert_eq!(peak.rises(5, 0), None);
        let lines: Vec<_> = [0, 10, 49, 50, 55, 40, 60, 89, 90, 95, 100, 100].map(|taken| peak.rises(taken, 100)).into();
        let (yes, warn) = (Some(false), Some(true));
        assert_eq!(lines, [yes, None, None, yes, None, None, yes, yes, warn, None, yes, None]);
    }

    #[test]
    fn a_pools_places_are_read() {
        let flags: Vec<u8> = (0..100u8).map(|i| if i < 30 { 0x81 } else { 0x80 }).collect();
        let mut pool = [0u8; 0x28];
        pool[..8].copy_from_slice(&(flags.as_ptr() as usize).to_le_bytes());
        pool[0xC..0x10].copy_from_slice(&3_000u32.to_le_bytes());
        pool[0x10..0x14].copy_from_slice(&12u32.to_le_bytes());
        pool[0x24..0x28].copy_from_slice(&100u32.to_le_bytes());
        let pointer = pool.as_ptr() as usize;
        assert_eq!(taken((&raw const pointer) as usize, &Counts::Counted), Some((12, 3_000)));
        assert_eq!(taken((&raw const pointer) as usize, &Counts::Flags), Some((30, 100)));
        let gone = 0x7FFF_0000_0000usize;
        assert_eq!(taken((&raw const gone) as usize, &Counts::Flags), None);
        assert_eq!(taken(0, &Counts::Counted), None);
    }
}
