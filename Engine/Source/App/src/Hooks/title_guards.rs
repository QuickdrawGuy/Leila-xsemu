use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use leila_loader::DetourError;

pub(crate) type Code = (usize, &'static [u8]);

pub(crate) unsafe fn as_known(what: &str, base: usize, places: &[Code]) -> bool {
    let other = places.iter().find(|(rva, code)| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) } != *code);
    if let Some((rva, _)) = other {
        tracing::warn!("{what}: other code at title+{rva:#x}; nothing changed");
    }
    other.is_none()
}

pub(crate) unsafe fn all_or_none<const N: usize>(
    base: usize,
    places: [Code; N],
    write: impl Fn(usize, usize) -> Result<(), DetourError>,
) -> Result<(), DetourError> {
    for (i, (rva, _)) in places.iter().enumerate() {
        let Err(e) = write(i, base + rva) else { continue };
        for (rva, code) in &places[..i] {
            unsafe {
                let now = std::slice::from_raw_parts((base + rva) as *const u8, code.len()).to_vec();
                let _ = leila_loader::patch(base + rva, &now, code);
            }
        }
        return Err(e);
    }
    Ok(())
}

pub(crate) fn counted(count: &AtomicU64) -> Option<u64> {
    Some(count.fetch_add(1, Ordering::Relaxed) + 1).filter(|n| n.is_power_of_two())
}

const ELEMENT_EMPTY: Code = (0xC3_25DE, &[0x3D, 0xFE, 0xFF, 0x01, 0x00, 0x74, 0x5D]);
const ELEMENT_NO_MEMORY: Code = (0xC3_261C, &[0x48, 0x85, 0xFF, 0x74, 0x21]);
const ELEMENT_NONE: Code = (0xC3_263B, &[0x31, 0xFF, 0xE9, 0xA6, 0, 0, 0, 0xCC]);

unsafe fn element_none(base: usize) -> bool {
    if !unsafe { as_known("interface elements", base, &[ELEMENT_EMPTY, ELEMENT_NO_MEMORY, ELEMENT_NONE]) } {
        return false;
    }
    let done = unsafe {
        all_or_none(base, [ELEMENT_EMPTY, ELEMENT_NO_MEMORY], |i, at| {
            let (rva, code) = [ELEMENT_EMPTY, ELEMENT_NO_MEMORY][i];
            let mut new = code.to_vec();
            new[code.len() - 1] = (ELEMENT_NONE.0 - (rva + code.len())) as u8;
            leila_loader::patch(at, code, &new)
        })
    };
    said("interface elements: an empty pool answers \"none\"", done)
}

fn said(what: &str, done: Result<(), DetourError>) -> bool {
    match &done {
        Ok(()) => tracing::info!("{what}"),
        Err(e) => tracing::warn!("{what}: not in place, the title's code stays ({e})"),
    }
    done.is_ok()
}

const PART_MOVED: Code = (0xDA_B0EE, &[0x49, 0x8B, 0x07, 0xFF, 0x50, 0x28]);
const PART_MOVED_ON: Code = (0xDA_B11F, &[0x8B, 0x86, 0x6C, 0x01, 0, 0, 0x48, 0x39, 0xC7]);
const PART_ASKED: Code = (0xDA_B157, &[0xBA, 0x90, 0x82, 0x45, 0x1D, 0x48, 0x8B, 0x07]);
const PART_ASKED_ON: Code = (0xDA_B196, &[0x49, 0x83, 0xC7, 0x08, 0x4C, 0x39, 0xFB]);

static PARTS_GONE: AtomicU64 = AtomicU64::new(0);

extern "system" fn part_gone() {
    if let Some(n) = counted(&PARTS_GONE) {
        tracing::warn!(count = n, "a part of an object was gone; left out, where the title would have ended");
    }
}

fn leave_out(stub: &mut Vec<u8>, behind: usize) {
    stub.extend([0x48, 0x83, 0xEC, 0x28, 0x48, 0xB8]);
    stub.extend((part_gone as *const () as u64).to_le_bytes());
    stub.extend([0xFF, 0xD0, 0x48, 0x83, 0xC4, 0x28, 0x48, 0x83, 0x04, 0x24, behind as u8, 0xC3]);
}

fn moved_stub() -> Vec<u8> {
    let mut stub = vec![
        0x4D, 0x85, 0xFF, 0x74, 11,
        0x49, 0x8B, 0x07, 0x48, 0x85, 0xC0, 0x74, 3,
        0xFF, 0x60, 0x28,
    ];
    leave_out(&mut stub, PART_MOVED_ON.0 - PART_MOVED.0 - PART_MOVED.1.len());
    stub
}

fn asked_stub() -> Vec<u8> {
    let mut stub = vec![
        0x48, 0x85, 0xFF, 0x74, 14,
        0x48, 0x8B, 0x07, 0x48, 0x85, 0xC0, 0x74, 6,
        0xBA, 0x90, 0x82, 0x45, 0x1D, 0xC3,
    ];
    leave_out(&mut stub, PART_ASKED_ON.0 - PART_ASKED.0 - PART_ASKED.1.len());
    stub
}

unsafe fn gone_child(base: usize) -> bool {
    if !unsafe { as_known("gone parts", base, &[PART_MOVED, PART_MOVED_ON, PART_ASKED, PART_ASKED_ON]) } {
        return false;
    }
    let stubs = [moved_stub(), asked_stub()];
    let done = unsafe {
        all_or_none(base, [PART_MOVED, PART_ASKED], |i, at| leila_loader::call_stub(at, [PART_MOVED, PART_ASKED][i].1, &stubs[i]))
    };
    said("gone parts: left out", done)
}

const GROW_CALLS: [Code; 3] = [
    (0x4DA_2DAB, &[0xE8, 0x80, 0, 0, 0]),
    (0x4FB_2182, &[0xE8, 0xA9, 0x0C, 0xDF, 0xFF]),
    (0x504_EAE0, &[0xE8, 0x4B, 0x43, 0xD5, 0xFF]),
];
const SIZE_CALL: Code = (0x4DA_2E6B, &[0xE8, 0x30, 0x01, 0, 0]);
const GROW: Code = (0x4DA_2E30, &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x0F, 0xB7, 0x69, 0x26, 0x0F, 0xB7, 0x41, 0x28]);
const SIZE: Code = (0x4DA_2FA0, &[0x56, 0x48, 0x83, 0xEC, 0x20, 0x89, 0xD6, 0xE8, 0x14, 0, 0, 0, 0x39, 0xF0, 0x0F, 0x47, 0xF0]);
const TIDY: Code = (0x529_6600, &[0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x18]);
const RETIRE: Code = (0x4E4_E790, &[0x56, 0x48, 0x83, 0xEC, 0x20, 0x0F, 0xB7, 0x41, 0x0C, 0xA9, 0, 0x10, 0, 0, 0x75, 0x1A]);

const MOST_LIVE: usize = 0xFF00;
const MOST_ROOM: u32 = 0xFFE0;

struct SetCode {
    grow: extern "system" fn(*mut u8, u32),
    size: extern "system" fn(u32, u32) -> u32,
    tidy: extern "system" fn(*mut u8),
    retire: extern "system" fn(*mut u8),
}

static SET_CODE: OnceLock<SetCode> = OnceLock::new();
static SETS_FULL: AtomicU64 = AtomicU64::new(0);
static SETS_ODD: AtomicU64 = AtomicU64::new(0);

struct Set {
    records: *mut u8,
    count: usize,
    used: usize,
    room: usize,
}

impl Set {
    unsafe fn of(set: *const u8) -> Set {
        unsafe {
            let half = |at: usize| usize::from(set.add(at).cast::<u16>().read());
            let (count, used, room) = (half(0x24), half(0x26), half(0x28));
            let memory = set.add(8).cast::<*mut u8>().read();
            Set { records: memory.wrapping_add(room).wrapping_sub(used), count, used, room }
        }
    }

    unsafe fn live(&self) -> Option<(Vec<(usize, usize)>, usize)> {
        if self.used > self.room {
            return None;
        }
        let (mut at, mut all, mut live) = (0, Vec::new(), 0);
        for _ in 0..self.count {
            if at + 16 > self.used {
                return None;
            }
            let (size, kind) = unsafe { (usize::from(*self.records.add(at + 0xE)), *self.records.add(at + 0xF)) };
            if size < 16 {
                return None;
            }
            if kind != 0 {
                all.push((at, size));
                live += size;
            }
            at += size;
        }
        (at == self.used).then_some((all, live))
    }
}

unsafe fn make_room(set: *mut u8, need: usize, code: &SetCode) -> Option<usize> {
    unsafe {
        let now = Set::of(set);
        let (records, mut live) = now.live()?;
        let mut retired = 0;
        for &(at, size) in records.iter().rev() {
            if live + need <= MOST_LIVE {
                break;
            }
            (code.retire)(now.records.add(at));
            live -= size;
            retired += 1;
        }
        if live < MOST_LIVE {
            (code.tidy)(set);
        }
        Some(retired)
    }
}

extern "system" fn grow(set: *mut u8, need: u32) {
    let Some(code) = SET_CODE.get() else { return };
    unsafe {
        if Set::of(set).used + need as usize > MOST_LIVE {
            match make_room(set, need as usize, code) {
                Some(retired) => {
                    if let Some(n) = counted(&SETS_FULL) {
                        tracing::warn!(count = n, retired, "a set of records would have outgrown its 16 bits; tidied");
                    }
                }
                None => {
                    if let Some(n) = counted(&SETS_ODD) {
                        tracing::warn!(count = n, "a set of records does not add up; left as the title has it");
                    }
                }
            }
        }
    }
    (code.grow)(set, need);
}

extern "system" fn size(now: u32, need: u32) -> u32 {
    let Some(code) = SET_CODE.get() else { return need };
    let wanted = (code.size)(now, need);
    if need <= MOST_ROOM { wanted.min(MOST_ROOM) } else { wanted }
}

unsafe fn record_set(base: usize) -> bool {
    let [a, b, c] = GROW_CALLS;
    let places = [SIZE_CALL, a, b, c];
    if !unsafe { as_known("record sets", base, &places) && as_known("record sets", base, &[GROW, SIZE, TIDY, RETIRE]) } {
        return false;
    }
    let code = unsafe {
        SetCode {
            grow: std::mem::transmute::<usize, extern "system" fn(*mut u8, u32)>(base + GROW.0),
            size: std::mem::transmute::<usize, extern "system" fn(u32, u32) -> u32>(base + SIZE.0),
            tidy: std::mem::transmute::<usize, extern "system" fn(*mut u8)>(base + TIDY.0),
            retire: std::mem::transmute::<usize, extern "system" fn(*mut u8)>(base + RETIRE.0),
        }
    };
    if SET_CODE.set(code).is_err() {
        return false;
    }
    let done = unsafe {
        all_or_none(base, places, |i, at| {
            let hook = if i == 0 { size as *const () as usize } else { grow as *const () as usize };
            leila_loader::call_site(at, places[i].1.try_into().expect("a call"), hook)
        })
    };
    said("record sets: kept inside their 16 bits", done)
}

pub(crate) fn install(hash: &str, base: usize) {
    if hash != crate::hooks::RETAIL_BUILD {
        return;
    }
    type Guard = (&'static str, unsafe fn(usize) -> bool);
    let guards: [Guard; 3] =
        [("LEILA_ELEMENT_NONE", element_none), ("LEILA_GONE_CHILD", gone_child), ("LEILA_RECORD_SET_GUARD", record_set)];
    for (name, guard) in guards {
        if !leila_core::switch::off(name) {
            unsafe { guard(base) };
        }
    }
}

#[cfg(test)]
pub(crate) mod copied {
    use super::Code;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(at: *const u8, bytes: usize, how: u32, protect: u32) -> *mut u8;
    }

    pub(crate) fn image(places: &[Code]) -> usize {
        const RESERVE: u32 = 0x2000;
        const COMMIT: u32 = 0x1000;
        let end = places.iter().map(|(rva, code)| rva + code.len()).max().unwrap() + 0x1000;
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), end, RESERVE, 1);
            assert!(!base.is_null());
            for (rva, code) in places {
                assert!(!VirtualAlloc(base.add(*rva), code.len(), COMMIT, 0x40).is_null());
                std::ptr::copy_nonoverlapping(code.as_ptr(), base.add(*rva), code.len());
            }
            base as usize
        }
    }

    pub(crate) fn code(base: usize, (rva, code): Code) -> &'static [u8] {
        unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) }
    }

    pub(crate) fn refuses_any_other_byte(places: &[Code], put: unsafe fn(usize) -> bool) {
        for (i, (rva, bytes)) in places.iter().enumerate() {
            let base = image(places);
            let at = (base + rva + bytes.len() - 1) as *mut u8;
            unsafe { *at ^= 0x40 };
            let before: Vec<Vec<u8>> = places.iter().map(|&p| code(base, p).to_vec()).collect();
            assert!(!unsafe { put(base) }, "place {i}");
            for (p, was) in places.iter().zip(before) {
                assert_eq!(code(base, *p), was, "place {i}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_element_pool_goes_to_the_titles_own_none() {
        let places = [ELEMENT_EMPTY, ELEMENT_NO_MEMORY, ELEMENT_NONE];
        let base = copied::image(&places);
        assert!(unsafe { element_none(base) });
        for (place, was, now) in [(ELEMENT_EMPTY, 0x5D, 0x56), (ELEMENT_NO_MEMORY, 0x21, 0x1A)] {
            let last = place.1.len() - 1;
            assert_eq!(place.1[last], was);
            assert_eq!(copied::code(base, place)[last], now);
            assert_eq!(copied::code(base, place)[..last], place.1[..last]);
        }
        copied::refuses_any_other_byte(&places, element_none);
    }

    #[test]
    fn the_changed_jumps_run() {
        let mut code = vec![0xCC; 0x80];
        let start = 0x10;
        code[start..start + 7].copy_from_slice(ELEMENT_EMPTY.1);
        code[start + 6] = 0x56;
        let memory = start + 0x3E;
        code[start + 7..memory].fill(0x90);
        code[memory..memory + 5].copy_from_slice(ELEMENT_NO_MEMORY.1);
        code[memory + 4] = 0x1A;
        code[memory + 5..memory + 9].copy_from_slice(&[0x48, 0x89, 0xF8, 0xEB]);
        let none = start + 0x5D;
        code[none..none + 5].copy_from_slice(&[0x31, 0xFF, 0x48, 0x89, 0xF8]);
        code[none + 5..none + 7].copy_from_slice(&[0x5F, 0xC3]);
        code[memory + 9] = (none + 5 - (memory + 10)) as u8;
        code[..6].copy_from_slice(&[0x57, 0x89, 0xC8, 0x48, 0x89, 0xD7]);
        code[6..start].fill(0x90);
        let base = copied::image(&[(0, code.leak())]);
        let run: extern "system" fn(u32, usize) -> usize = unsafe { std::mem::transmute(base) };
        assert_eq!(run(0x1_FFFE, 0x1000), 0);
        assert_eq!(run(3, 0), 0);
        assert_eq!(run(3, 0x1000), 0x1000);
    }

    extern "system" fn a_part(_: usize) {
        HEARD.fetch_add(1, Ordering::Relaxed);
    }
    static HEARD: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn a_gone_part_in_the_middle_is_left_out() {
        let places = [PART_MOVED, PART_MOVED_ON, PART_ASKED, PART_ASKED_ON];
        copied::refuses_any_other_byte(&places, gone_child);
        for stub in [moved_stub(), asked_stub()] {
            assert!(stub.len() <= 48, "{}", stub.len());
        }
        assert_eq!(PART_MOVED.0 + 6 + 0x2B, PART_MOVED_ON.0);
        assert_eq!(PART_ASKED.0 + 8 + 0x37, PART_ASKED_ON.0);

        const IN: [u8; 17] = [0x41, 0x57, 0x57, 0x56, 0x48, 0x83, 0xEC, 0x20, 0x49, 0x89, 0xCF, 0x48, 0x89, 0xCF, 0x48, 0x89, 0xD6];
        const OUT: [u8; 9] = [0x48, 0x83, 0xC4, 0x20, 0x5E, 0x5F, 0x41, 0x5F, 0xC3];
        let mut table = [0usize; 6];
        table[5] = a_part as *const () as usize;
        let part = [table.as_ptr() as usize];
        let without_table = [0usize];
        for (site, on, stub, seen) in [
            (PART_MOVED, PART_MOVED_ON, moved_stub(), vec![0xC6, 0x06, 0x01]),
            (PART_ASKED, PART_ASKED_ON, asked_stub(), vec![0x89, 0x16, 0x48, 0x89, 0x46, 0x08]),
        ] {
            let mut code = IN.to_vec();
            code.extend(site.1);
            code.extend(&seen);
            code.resize(IN.len() + on.0 - site.0, 0x90);
            code.extend(OUT);
            let base = copied::image(&[(0, code.leak())]);
            unsafe { leila_loader::call_stub(base + IN.len(), site.1, &stub) }.unwrap();
            let run: extern "system" fn(usize, *mut u64) = unsafe { std::mem::transmute(base) };
            for (part, there) in [(part.as_ptr() as usize, true), (0, false), (without_table.as_ptr() as usize, false), (part.as_ptr() as usize, true)] {
                let (mut out, gone) = ([0u64; 2], PARTS_GONE.load(Ordering::Relaxed));
                run(part, out.as_mut_ptr());
                assert_eq!(out[0] != 0, there);
                assert_eq!(PARTS_GONE.load(Ordering::Relaxed), gone + u64::from(!there));
                if there && site.0 == PART_ASKED.0 {
                    assert_eq!((out[0], out[1]), (0x1D45_8290, table.as_ptr() as u64));
                }
            }
        }
        assert_eq!(HEARD.load(Ordering::Relaxed), 2);
    }

    #[repr(C)]
    struct Model {
        head: u64,
        memory: *mut u8,
        rest: [u32; 5],
        count: u16,
        used: u16,
        room: u16,
        flags: u16,
    }

    const _: () = assert!(std::mem::offset_of!(Model, count) == 0x24 && std::mem::offset_of!(Model, room) == 0x28);

    fn memory(bytes: usize) -> *mut u8 {
        Box::leak(vec![0u8; bytes + 0x4_0000].into_boxed_slice())[0x2_0000..].as_mut_ptr()
    }

    extern "system" fn m_size(now: u32, need: u32) -> u32 {
        need.max(if now > 0x3FF { now + 0x100 } else { now * 2 })
    }

    extern "system" fn m_full(now: u32, need: u32) -> u32 {
        m_size(now, need).min(0xFFF0)
    }

    extern "system" fn m_tidy(set: *mut u8) {
        unsafe {
            let live = Set::of(set).live().unwrap();
            let now = Set::of(set);
            let set = &mut *set.cast::<Model>();
            if live.1 == now.used {
                return;
            }
            let room = (live.1 & !0xFF) + 0x100;
            let new = memory(room);
            let mut to = room - live.1;
            for &(at, size) in &live.0 {
                std::ptr::copy_nonoverlapping(now.records.add(at), new.add(to), size);
                to += size;
            }
            (set.memory, set.room, set.used, set.count) = (new, room as u16, live.1 as u16, live.0.len() as u16);
        }
    }

    extern "system" fn m_retire(record: *mut u8) {
        unsafe { *record.add(0xF) = 0 };
    }

    fn m_grow_with(set: *mut u8, need: u32, size: extern "system" fn(u32, u32) -> u32) {
        unsafe {
            let count = (*set.cast::<Model>()).count;
            let now = Set::of(set);
            if now.used + need as usize > usize::from((*set.cast::<Model>()).room) && count >= 0x41 {
                m_tidy(set);
            }
            let now = Set::of(set);
            let set = &mut *set.cast::<Model>();
            let wanted = now.used as u32 + need;
            if wanted > u32::from(set.room) {
                let room = size(u32::from(set.room), wanted);
                let new = memory(room as usize);
                std::ptr::copy_nonoverlapping(now.records, new.add(room as usize - now.used), now.used);
                (set.memory, set.room) = (new, room as u16);
            }
            set.used = wanted as u16;
        }
    }

    extern "system" fn m_grow(set: *mut u8, need: u32) {
        m_grow_with(set, need, size);
    }

    fn add(set: &mut Model, name: u32, bytes: u8, grow: impl Fn(*mut u8, u32)) {
        grow((set as *mut Model).cast(), u32::from(bytes));
        set.count += 1;
        unsafe {
            let at = Set::of((set as *const Model).cast()).records;
            at.cast::<u32>().write(name);
            *at.add(0xE) = bytes;
            *at.add(0xF) = 0x1A;
        }
    }

    fn names(set: &Model) -> Vec<u32> {
        unsafe {
            let now = Set::of((set as *const Model).cast());
            let (live, _) = now.live().expect("a set that adds up");
            live.iter().map(|&(at, _)| now.records.add(at).cast::<u32>().read()).collect()
        }
    }

    fn filled(bytes: usize) -> Model {
        ready();
        let mut set = Model { head: 0, memory: std::ptr::null_mut(), rest: [0; 5], count: 0, used: 0, room: 0, flags: 0 };
        for i in 0..bytes / 0x30 {
            add(&mut set, i as u32, 0x30, |s, n| m_grow_with(s, n, m_full));
        }
        let left = bytes % 0x30;
        if left > 0 {
            assert!(left >= 16);
            add(&mut set, 9_999, left as u8, |s, n| m_grow_with(s, n, m_full));
        }
        set
    }

    fn ready() {
        let _ = SET_CODE.set(SetCode { grow: m_grow, size: m_size, tidy: m_tidy, retire: m_retire });
    }

    #[test]
    fn a_set_stays_inside_its_sixteen_bits() {
        for full in [0xFEF0, 0xFF00] {
            let mut set = filled(full);
            assert_eq!(usize::from(set.used), full);
            for more in 0..200 {
                add(&mut set, 10_000 + more, 0x30, |s, n| grow(s, n));
                let now = names(&set);
                assert!(usize::from(set.used) <= MOST_LIVE && set.used <= set.room, "{:x} {:x}", set.used, set.room);
                assert!((0..=more).all(|i| now[i as usize] == 10_000 + more - i));
                assert!(now.len() * 0x30 + 0x60 > MOST_LIVE - 0x30);
            }
            assert!(!names(&set).contains(&0));
        }
        let mut set = filled(0xFF00);
        let more = (0..10).find(|&more| {
            add(&mut set, more, 0x30, |s, n| m_grow_with(s, n, m_size));
            set.used > set.room
        });
        assert!(more.is_some());
    }

    #[test]
    fn dead_records_go_before_live_ones_do() {
        let mut set = filled(0xFEF0);
        unsafe {
            let now = Set::of((&raw const set).cast());
            let (live, _) = now.live().unwrap();
            for &(at, _) in live.iter().take(100) {
                m_retire(now.records.add(at));
            }
        }
        let before = names(&set);
        add(&mut set, 77, 0x30, |s, n| grow(s, n));
        assert_eq!(names(&set)[1..], before);
    }

    #[test]
    fn a_set_that_does_not_add_up_is_not_touched() {
        let mut set = filled(0xFFF0);
        unsafe {
            let now = Set::of((&raw const set).cast());
            *now.records.add(0xE) = 0x20;
            let was = std::slice::from_raw_parts(now.records, now.used).to_vec();
            assert_eq!(make_room((&raw mut set).cast(), 0x30, SET_CODE.get().unwrap()), None);
            assert_eq!(std::slice::from_raw_parts(now.records, now.used), was);
            *now.records.add(0xE) = 0;
            assert_eq!(make_room((&raw mut set).cast(), 0x30, SET_CODE.get().unwrap()), None);
        }
        let mut set = filled(0xFFF0);
        set.room = 0xE0;
        assert_eq!(unsafe { make_room((&raw mut set).cast(), 0x30, SET_CODE.get().unwrap()) }, None);
        let mut set = filled(0xFFF0);
        add(&mut set, 1, 0x30, |s, n| grow(s, n));
        assert!(usize::from(set.used) <= MOST_LIVE);
        names(&set);
    }

    #[test]
    fn two_large_sets_joined_keep_the_newer() {
        let (mut to, from) = (filled(0xFE10), filled(0x3000));
        grow((&raw mut to).cast(), u32::from(from.used));
        assert!(usize::from(to.used) <= MOST_LIVE && to.used <= to.room);
    }

    #[test]
    fn the_set_guard_is_put_in_every_place_or_none() {
        let [a, b, c] = GROW_CALLS;
        let places = [SIZE_CALL, a, b, c, GROW, SIZE, TIDY, RETIRE];
        for (rva, code) in GROW_CALLS {
            let to = i32::from_le_bytes(code[1..].try_into().unwrap());
            assert_eq!((rva + 5).wrapping_add_signed(to as isize), GROW.0);
        }
        copied::refuses_any_other_byte(&places, record_set);
    }
}
