use leila_game::hooks::RecordRoom;
use std::cell::UnsafeCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::title_guards::{Code, all_or_none, as_known, counted};

const RECORDS: usize = 40_000;

struct Room {
    base: usize,
    room: RecordRoom,
    records: usize,
}

static ROOM: OnceLock<Room> = OnceLock::new();

#[repr(align(64))]
struct Nowhere(UnsafeCell<[u8; 64]>);

thread_local! {
    static NOWHERE: Nowhere = const { Nowhere(UnsafeCell::new([0; 64])) };
}

static REFUSED: AtomicU64 = AtomicU64::new(0);

extern "system" fn full() -> *mut u8 {
    let n = REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::warn!(count = n, "record pool: full; drawn without its textures, where the title would have ended");
    }
    NOWHERE.with(|nowhere| nowhere.0.get().cast())
}

fn taken_stub(full: usize, none: usize) -> Vec<u8> {
    let mut stub = vec![0x48, 0x85, 0xFF, 0x75, 0];
    stub.extend([0x48, 0x83, 0xEC, 0x28, 0x48, 0xB8]);
    stub.extend((full as u64).to_le_bytes());
    stub.extend([0xFF, 0xD0, 0x48, 0x83, 0xC4, 0x28, 0x48, 0x89, 0xC7, 0x48, 0xB9]);
    stub.extend((none as u64).to_le_bytes());
    stub.extend([0x8B, 0x01]);
    stub[4] = (stub.len() - 5) as u8;
    stub.extend([0x89, 0x06, 0x48, 0x89, 0xF8, 0xC3]);
    stub
}

fn asked(value: Option<&str>) -> Option<usize> {
    let Some(text) = value.map(str::trim).filter(|text| !text.is_empty()) else {
        return Some(RECORDS);
    };
    match text.parse() {
        Ok(0) => None,
        Ok(records) => Some(records),
        Err(_) => {
            tracing::warn!("record pool: LEILA_RECORD_POOL={text} is not a number; using {RECORDS}");
            Some(RECORDS)
        }
    }
}

fn bytes(room: &RecordRoom, records: usize, pool: (usize, usize), region: (usize, usize)) -> Option<usize> {
    if !room.seen.contains(&region.1) {
        return None;
    }
    let end = region.0.checked_add(region.1)?;
    if pool.0 < region.0 || pool.1 == 0 || !pool.1.is_multiple_of(room.record) || pool.0.checked_add(pool.1)? > end {
        return None;
    }
    let wanted = (records.min(room.most) * room.record).min(end - pool.0);
    let wanted = wanted - wanted % room.record;
    (wanted > pool.1).then_some(wanted)
}

fn laid_out(_: usize, _: usize) {
    let Some(Room { base, room, records }) = ROOM.get() else {
        return;
    };
    unsafe {
        let long = |at: usize| ((base + at) as *const usize).read_volatile();
        let size = (base + room.bytes) as *mut u32;
        let was = size.read_volatile() as usize;
        match bytes(room, *records, (long(room.records), was), (long(room.region), long(room.region_size))) {
            Some(now) => {
                size.write_volatile(now as u32);
                tracing::info!("record pool: room for {} records, the title's {}", now / room.record, was / room.record);
            }
            None => tracing::info!("record pool: the title's {} records", was / room.record),
        }
    }
}

const ASK: Code = (0x247_8E22, &[0xE8, 0xD9, 0x70, 0x7E, 0x03, 0x84, 0xC0]);
const ASK_FOR: usize = 0x5C5_FF00;
const SECOND_PART: usize = 0xA94_3920;
const LONGER: u64 = 4 << 20;
const SIZE: Code = (
    0x50C_EF10,
    &[0x48, 0x8B, 0x05, 0xD9, 0xFF, 0xAE, 0x05, 0x89, 0xC9, 0x48, 0x8D, 0x15, 0x10, 0x19, 0x43, 0x01],
);
const SIZE_REST: Code = (
    0x50C_EF20,
    &[0x41, 0xB9, 1, 0, 0, 0, 0x44, 0x8B, 0x04, 0x8A, 0x48, 0x8B, 0x48, 0x08, 0x8B, 0x50, 0x10, 0xE9, 0x0A, 0, 0, 0],
);
const SETTINGS: usize = 0xABB_EEF0;
const NAMES: usize = 0x650_0830;
const SETTING: usize = 0x50C_EF40;
const GIVE_BACK: Code = (0xB_44B0, &[0xB8, 1, 0, 0, 0, 0x4C, 0x8D, 0x0D, 0x74, 0xF8, 0xE6, 0x08]);
const GIVE_BACK_REST: Code = (
    0xB_44BC,
    &[
        0x0F, 0xB6, 0xC9, 0xC1, 0xE2, 0x08, 0xF0, 0x0F, 0xC1, 0x05, 0xAA, 0xBC, 0xF0, 0x08, 0x09, 0xCA, 0x44, 0x8B, 0x05, 0x9D, 0xBC,
        0xF0, 0x08, 0x4D, 0x69, 0xC0, 0x08, 0x71, 0x02, 0x00, 0x4D, 0x01, 0xC1, 0x41, 0x89, 0x54, 0x81, 0x08, 0xC3,
    ],
);
const GIVEN_BACK: usize = 0x8F2_3D30;
const GIVEN_BACK_BYTES: usize = 0x2_7108;
const GIVEN_BACK_NOW: usize = 0x8FC_0170;
const GIVEN_BACK_COUNT: usize = 0x8FC_0174;
const GIVEN_BACK_MOST: u32 = 40_000;
const CARD_POOL: u32 = 9;
const CARDS: u32 = 40_000;

static BASE: AtomicUsize = AtomicUsize::new(0);
static GOT_LONGER: AtomicBool = AtomicBool::new(false);
static NOT_GIVEN_BACK: AtomicU64 = AtomicU64::new(0);

fn ask_longer(length: &AtomicU64, ask: impl Fn() -> u8) -> (u8, bool) {
    let own = length.fetch_add(LONGER, Ordering::Relaxed);
    let answer = ask();
    if answer != 0 {
        return (answer, true);
    }
    length.store(own, Ordering::Relaxed);
    (ask(), false)
}

extern "system" fn ask() -> u8 {
    let base = BASE.load(Ordering::Relaxed);
    let (answer, longer) = unsafe {
        let title = std::mem::transmute::<usize, extern "system" fn() -> u8>(base + ASK_FOR);
        ask_longer(AtomicU64::from_ptr((base + SECOND_PART) as *mut u64), || title())
    };
    GOT_LONGER.store(longer, Ordering::Release);
    if longer {
        tracing::info!("record pool: room for {CARDS} records of 32 bytes");
    } else {
        tracing::warn!("record pool: no longer memory to be had; the title's records of 32 bytes stay");
    }
    answer
}

extern "system" fn size(pool: u32) -> u32 {
    let base = BASE.load(Ordering::Relaxed);
    let own = unsafe {
        let settings = ((base + SETTINGS) as *const usize).read_volatile();
        let name = ((base + NAMES) as *const u32).add(pool as usize).read();
        let (table, entries) = (((settings + 8) as *const usize).read(), ((settings + 0x10) as *const u32).read());
        std::mem::transmute::<usize, extern "system" fn(usize, u32, u32, u32) -> u32>(base + SETTING)(table, entries, name, 1)
    };
    room_for_cards(pool, own, GOT_LONGER.load(Ordering::Acquire))
}

fn room_for_cards(pool: u32, own: u32, longer: bool) -> u32 {
    if pool == CARD_POOL && longer { own.max(CARDS) } else { own }
}

fn place(count: &AtomicU32) -> Option<u32> {
    count.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < GIVEN_BACK_MOST).then_some(n + 1)).ok()
}

extern "system" fn give_back(pool: u8, index: u32) {
    let base = BASE.load(Ordering::Relaxed);
    unsafe {
        let Some(at) = place(AtomicU32::from_ptr((base + GIVEN_BACK_COUNT) as *mut u32)) else {
            if let Some(n) = counted(&NOT_GIVEN_BACK) {
                tracing::warn!(count = n, "record pools: more given back in a frame than their list holds; left out");
            }
            return;
        };
        let now = AtomicU32::from_ptr((base + GIVEN_BACK_NOW) as *mut u32).load(Ordering::Acquire) as usize;
        let list = base + GIVEN_BACK + now * GIVEN_BACK_BYTES;
        ((list + 8) as *mut u32).add(at as usize).write_volatile(index << 8 | u32::from(pool));
    }
}

unsafe fn cards(base: usize) -> bool {
    if !unsafe { as_known("record pool", base, &[ASK, SIZE, SIZE_REST, GIVE_BACK, GIVE_BACK_REST]) } {
        return false;
    }
    BASE.store(base, Ordering::Relaxed);
    let places = [ASK, SIZE, GIVE_BACK];
    let done = unsafe {
        all_or_none(base, places, |i, at| match i {
            0 => leila_loader::call_site(at, places[0].1[..5].try_into().expect("a call"), ask as *const () as usize),
            1 => leila_loader::replace(at, places[1].1, size as *const () as usize),
            _ => leila_loader::replace(at, places[2].1, give_back as *const () as usize),
        })
    };
    if let Err(e) = &done {
        tracing::warn!("record pool: the title's records of 32 bytes stay ({e})");
    }
    done.is_ok()
}

pub fn install(hash: &str, base: usize) {
    if hash == crate::hooks::RETAIL_BUILD && !leila_core::switch::off("LEILA_RECORD_ROOM_32") {
        unsafe { cards(base) };
    }
    let Some(records) = asked(std::env::var("LEILA_RECORD_POOL").ok().as_deref()) else {
        return;
    };
    let Some(room) = leila_game::hooks::hooks(hash).and_then(|h| h.record_room) else {
        return;
    };
    if ROOM.set(Room { base, room, records }).is_err() {
        return;
    }
    if let Err(e) = unsafe { leila_loader::call_after(base + room.laid_out.rva, &room.laid_out.bytes, laid_out, 0) } {
        tracing::warn!("record pool: the title's size kept ({e})");
    }
    let stub = taken_stub(full as *const () as usize, base + room.none);
    if let Err(e) = unsafe { leila_loader::call_stub(base + room.taken.rva, room.taken.entry, &stub) } {
        tracing::warn!("record pool: its end not caught ({e})");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room() -> RecordRoom {
        leila_game::hooks::hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93").unwrap().record_room.unwrap()
    }

    const REGION: (usize, usize) = (0x4EBD_0000, 49_283_072);
    const POOL: (usize, usize) = (0x50FD_0000, 20_000 * 48);

    #[test]
    fn the_pool_grows_into_the_rest_of_its_region_only() {
        let r = room();
        assert_eq!(bytes(&r, RECORDS, POOL, REGION), Some(40_000 * 48));
        assert_eq!(bytes(&r, 25_000, POOL, REGION), Some(25_000 * 48));
        for records in [40_001, 60_000, usize::MAX] {
            assert_eq!(bytes(&r, records, POOL, REGION), Some(40_000 * 48));
        }
        let near_the_end = |records: usize, more: usize| (REGION.0 + REGION.1 - records * 48 - more, POOL.1);
        assert_eq!(bytes(&r, RECORDS, near_the_end(30_000, 7), REGION), Some(30_000 * 48));
        assert_eq!(bytes(&r, 20_000, POOL, REGION), None);
        assert_eq!(bytes(&r, 5_000, POOL, REGION), None);
        assert_eq!(bytes(&r, RECORDS, near_the_end(20_000, 0), REGION), None);
        for size in [REGION.1 - 65_536, REGION.1 + 1, 2 * REGION.1] {
            assert_eq!(bytes(&r, RECORDS, POOL, (REGION.0, size)), None);
        }
    }

    #[test]
    fn an_extent_the_title_would_not_make_is_left_alone() {
        let r = room();
        for pool in [(0, 0), (POOL.0, 0), (POOL.0, 100), (REGION.0 - 48, POOL.1), (REGION.0 + REGION.1, 48), (usize::MAX - 8, 48)] {
            assert_eq!(bytes(&r, RECORDS, pool, REGION), None, "{pool:x?}");
        }
        assert_eq!(bytes(&r, RECORDS, POOL, (0, 0)), None);
        assert_eq!(bytes(&r, RECORDS, POOL, (usize::MAX - 5, REGION.1)), None);
    }

    #[test]
    fn a_full_pool_gives_the_record_for_none_and_memory_of_ours() {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn VirtualAlloc(at: *const u8, bytes: usize, how: u32, protect: u32) -> *mut u8;
        }
        static NONE: u32 = 77;
        let stub = taken_stub(full as *const () as usize, &raw const NONE as usize);
        let mut code = vec![0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE, 0x48, 0x89, 0xD7, 0x44, 0x89, 0xC0];
        code.extend([0xE8, 7, 0, 0, 0, 0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E, 0xC3]);
        code.extend(&stub);
        let run: extern "system" fn(*mut u32, usize, u32) -> usize = unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, 0x3000, 0x40);
            assert!(!page.is_null());
            std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
            std::mem::transmute(page)
        };
        let mut index = 0;
        assert_eq!(run(&mut index, 0x1234_5678_9ABC, 5), 0x1234_5678_9ABC);
        assert_eq!((index, REFUSED.load(Ordering::Relaxed)), (5, 0));
        let here = NOWHERE.with(|nowhere| nowhere.0.get() as usize);
        assert_eq!(run(&mut index, 0, 0xDEAD), here);
        assert_eq!((index, REFUSED.load(Ordering::Relaxed)), (77, 1));

        const THREADS: usize = 8;
        let together = std::sync::Barrier::new(THREADS);
        let mut places: Vec<usize> = std::thread::scope(|s| {
            let each: Vec<_> = (0..THREADS)
                .map(|_| {
                    s.spawn(|| {
                        let mut index = 0;
                        together.wait();
                        let place = run(&mut index, 0, 0xDEAD);
                        unsafe { std::ptr::write_bytes(place as *mut u8, 0xA5, 48) };
                        together.wait();
                        assert_eq!((index, place % 64), (77, 0));
                        place
                    })
                })
                .collect();
            each.into_iter().map(|t| t.join().unwrap()).collect()
        });
        places.push(here);
        places.sort_unstable();
        assert!(places.windows(2).all(|p| p[1] - p[0] >= 64), "{places:x?}");
        assert_eq!(REFUSED.load(Ordering::Relaxed), 1 + THREADS as u64);
        assert!(size_of::<Nowhere>() >= room().record);
        assert_eq!(room().taken.entry, &stub[stub.len() - 6..stub.len() - 1]);
    }

    #[test]
    fn the_switch_names_records_or_turns_it_off() {
        assert_eq!(asked(None), Some(RECORDS));
        assert_eq!(asked(Some(" ")), Some(RECORDS));
        assert_eq!(asked(Some("0")), None);
        assert_eq!(asked(Some(" 30000 ")), Some(30_000));
        assert_eq!(asked(Some("many")), Some(RECORDS));
    }

    #[test]
    fn a_longer_part_is_asked_for_and_the_titles_own_where_it_is_refused() {
        let length = AtomicU64::new(0x123_0000);
        assert_eq!(ask_longer(&length, || 1), (1, true));
        assert_eq!(length.load(Ordering::Relaxed), 0x123_0000 + LONGER);
        let length = AtomicU64::new(0x123_0000);
        let asked = std::cell::RefCell::new(Vec::new());
        let small = |most: u64| {
            asked.borrow_mut().push(length.load(Ordering::Relaxed));
            u8::from(length.load(Ordering::Relaxed) <= most)
        };
        assert_eq!(ask_longer(&length, || small(0x123_0000)), (1, false));
        assert_eq!(length.load(Ordering::Relaxed), 0x123_0000);
        assert_eq!(ask_longer(&length, || small(0)), (0, false));
        assert_eq!(asked.into_inner(), [0x123_0000 + LONGER, 0x123_0000, 0x123_0000 + LONGER, 0x123_0000]);
        assert!(LONGER > 2 * 20_000 * 32);
    }

    #[test]
    fn only_the_pool_of_the_cards_records_grows_and_only_with_the_memory() {
        assert_eq!(room_for_cards(9, 20_000, true), 40_000);
        assert_eq!(room_for_cards(9, 20_000, false), 20_000);
        assert_eq!(room_for_cards(9, 50_000, true), 50_000);
        assert_eq!(room_for_cards(8, 20_000, true), 20_000);
    }

    #[test]
    fn the_list_of_those_given_back_ends_at_its_end() {
        assert!(GIVEN_BACK_BYTES >= 8 + GIVEN_BACK_MOST as usize * 4);
        let count = AtomicU32::new(0);
        let places: usize = std::thread::scope(|s| {
            let each: Vec<_> = (0..4).map(|_| s.spawn(|| (0..15_000).filter(|_| place(&count).is_some()).count())).collect();
            each.into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!((places, count.load(Ordering::Relaxed)), (40_000, 40_000));
    }

    #[test]
    fn the_cards_pool_is_changed_in_all_its_places_or_none() {
        crate::title_guards::copied::refuses_any_other_byte(&[ASK, SIZE, SIZE_REST, GIVE_BACK, GIVE_BACK_REST], cards);
        let far = |rva: usize, code: &[u8]| (rva + 4).wrapping_add_signed(i32::from_le_bytes(code[..4].try_into().unwrap()) as isize);
        assert_eq!(far(ASK.0 + 1, &ASK.1[1..]), ASK_FOR);
        assert_eq!(far(SIZE.0 + 3, &SIZE.1[3..]), SETTINGS);
        assert_eq!(far(SIZE.0 + 12, &SIZE.1[12..]), NAMES);
        assert_eq!(far(SIZE_REST.0 + 18, &SIZE_REST.1[18..]), SETTING);
        assert_eq!(far(GIVE_BACK.0 + 8, &GIVE_BACK.1[8..]), GIVEN_BACK);
        assert_eq!(far(GIVE_BACK_REST.0 + 10, &GIVE_BACK_REST.1[10..]), GIVEN_BACK_COUNT);
        assert_eq!(far(GIVE_BACK_REST.0 + 19, &GIVE_BACK_REST.1[19..]), GIVEN_BACK_NOW);
    }
}
