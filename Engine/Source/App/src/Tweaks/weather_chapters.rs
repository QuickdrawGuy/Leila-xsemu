use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};

const WEATHER_UPDATE: usize = 0x237_0f50;
const WEATHER_UPDATE_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x50];
const HELD_BY_SCRIPT: usize = 0xab4_61d0;
const FORCED_TYPE: usize = 0xab4_61e8;
const TRANSITION: usize = 0xab4_61cc;
const FLAGS_CAPACITY: usize = 0x9df_7a28;
const FLAGS_USED: usize = 0x9df_7a2c;
const FLAGS_ENTRIES: usize = 0x9df_7a30;
const SETS: usize = 0xab4_6538;
const SET_COUNT: usize = 0xab4_6540;
const ACTIVE_SET: usize = 0xab4_6548;
const ACTIVE_CYCLE: usize = 0xab4_654c;
const WEATHER_LOCK: usize = 0xab4_5e60;
const LOCK: usize = 0x4b40;
const UNLOCK: usize = 0x4d9_dab0;
const SET_CYCLE_BY_HASH: usize = 0x237_0890;

const CHAPTERS: [(u32, u32, u32, &str); 5] = [
    (0x9817_5b29, 0x6c51_f409, 0xb0f3_4e0c, "autumn"),
    (0x47b0_3a5c, 0x91f6_d955, 0xe402_eeea, "summer"),
    (0x35c1_167e, 0x6a4f_dbc9, 0x6f9d_6d8a, "spring"),
    (0x63f7_f2eb, 0x6a4f_dbc9, 0x011c_fbc6, "spring (late)"),
    (0x0161_2dbb, 0x3eac_282a, 0xd74c_17e3, "winter"),
];
const WATCH: u32 = 600;
const MOST_ASKS: u32 = 8;

static BASE: AtomicUsize = AtomicUsize::new(0);
static TARGET: AtomicU32 = AtomicU32::new(0);
static WATCHING: AtomicU32 = AtomicU32::new(0);
static FAILED: AtomicU32 = AtomicU32::new(0);
static BEFORE: AtomicU32 = AtomicU32::new(0);
static SEEN_ENTRIES: AtomicUsize = AtomicUsize::new(0);

fn operand(base: usize, size: usize, at: usize, len: usize, disp: usize) -> Option<usize> {
    if at + len > size {
        return None;
    }
    let d = unsafe { std::ptr::read_unaligned((base + at + disp) as *const i32) };
    Some((at as i64 + len as i64 + i64::from(d)) as usize)
}

fn opcode(base: usize, at: usize, want: &[u8]) -> bool {
    unsafe { std::slice::from_raw_parts((base + at) as *const u8, want.len()) == want }
}

pub(crate) type Use = (usize, usize, usize, &'static [u8], usize, &'static str);

pub(crate) fn reach(base: usize, size: usize, uses: &[Use]) -> Result<(), String> {
    for &(at, len, disp, op, want, what) in uses {
        match operand(base, size, at, len, disp) {
            Some(got) if got == want && opcode(base, at, op) => {}
            got => return Err(format!("{what} at title+{at:#x} does not reach title+{want:#x} ({got:x?})")),
        }
    }
    Ok(())
}

fn checks(base: usize, size: usize) -> Result<(), String> {
    let uses: [Use; 14] = [
        (0x237_0f62, 7, 2, &[0x80, 0x3d], HELD_BY_SCRIPT, "the update's held-by-script test"),
        (0x237_0f9b, 7, 2, &[0x83, 0x3d], TRANSITION, "the update's transition test"),
        (0x237_0976, 6, 2, &[0x8b, 0x05], FORCED_TYPE, "the forced type read"),
        (0x237_0fa8, 6, 2, &[0x8b, 0x05], ACTIVE_SET, "the update's active set read"),
        (0x237_0fae, 7, 3, &[0x48, 0x8b, 0x0d], SETS, "the update's cycle sets read"),
        (0x237_0fb5, 6, 2, &[0x8b, 0x15], ACTIVE_CYCLE, "the update's active cycle read"),
        (0x236_fb3c, 7, 3, &[0x0f, 0xb7, 0x15], SET_COUNT, "the cycle set count read"),
        (0x1ac_662f, 7, 3, &[0x44, 0x8b, 0x05], FLAGS_CAPACITY, "the flag lookup's capacity read"),
        (0x1ac_6642, 7, 3, &[0x48, 0x8b, 0x05], FLAGS_ENTRIES, "the flag lookup's entries read"),
        (0x3b2_6d10, 6, 2, &[0xff, 0x05], FLAGS_USED, "the flag insert's count"),
        (0x4c3_9b00, 7, 3, &[0x48, 0x8d, 0x0d], WEATHER_LOCK, "the weather lock"),
        (0x4c3_9b07, 5, 1, &[0xe8], LOCK, "the lock call"),
        (0x4c3_9b46, 5, 1, &[0xe8], SET_CYCLE_BY_HASH, "the set-cycle-by-hash call"),
        (0x4c3_9b59, 5, 1, &[0xe9], UNLOCK, "the unlock jump"),
    ];
    reach(base, size, &uses)?;
    if !opcode(base, WEATHER_UPDATE, &WEATHER_UPDATE_PROLOGUE) {
        return Err(format!("the weather update at title+{WEATHER_UPDATE:#x} does not start as expected"));
    }
    Ok(())
}

pub(crate) fn prepare(base: usize, size: usize) -> Result<(), String> {
    checks(base, size)?;
    BASE.store(base, Relaxed);
    Ok(())
}

pub(crate) fn hook(base: usize, before: leila_loader::callhook::Before) -> Result<(), String> {
    unsafe { leila_loader::callhook::hook_entry(base + WEATHER_UPDATE, &WEATHER_UPDATE_PROLOGUE, before) }
        .map_err(|e| format!("the weather update not hooked: {e}"))
}

pub fn install(base: usize, size: usize) -> Result<String, String> {
    prepare(base, size)?;
    hook(base, on_update)?;
    Ok("weather follows the story chapters' seasons (LEILA_WEATHER=chapters; after ZiZc3's VI-Patch Weather fix 3.3)".into())
}

pub(crate) fn at<T: Copy>(rva: usize) -> T {
    unsafe { std::ptr::read_volatile((BASE.load(Relaxed) + rva) as *const T) }
}

fn flag_set(capacity: u32, entries: usize, hash: u32) -> bool {
    let mask = capacity - 1;
    let mut slot = hash & mask;
    for _ in 0..capacity {
        let key = unsafe { std::ptr::read_volatile((entries + slot as usize * 12) as *const u32) };
        if key == 0 {
            return false;
        }
        if key == hash {
            return true;
        }
        slot = (slot + 1) & mask;
    }
    false
}

pub(crate) fn held() -> bool {
    at::<u8>(HELD_BY_SCRIPT) != 0 || at::<u32>(FORCED_TYPE) != u32::MAX || at::<i32>(TRANSITION) >= 0
}

pub(crate) fn flags() -> Option<(usize, u32)> {
    let (capacity, entries) = (at::<u32>(FLAGS_CAPACITY), at::<usize>(FLAGS_ENTRIES));
    (capacity.is_power_of_two() && entries != 0).then(|| (entries, at(FLAGS_USED)))
}

pub(crate) fn reached() -> Option<(u32, u32, &'static str)> {
    let (entries, _) = flags()?;
    let capacity = at(FLAGS_CAPACITY);
    CHAPTERS.iter().find(|c| flag_set(capacity, entries, c.0)).map(|&(_, set, cycle, season)| (set, cycle, season))
}

fn season_of(set: u32) -> Option<usize> {
    [0x3eac_282a, 0x6a4f_dbc9, 0x91f6_d955, 0x6c51_f409].iter().position(|s| *s == set)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Place {
    pub(crate) season: usize,
    pub(crate) index: usize,
    pub(crate) chapter: Option<usize>,
}

pub(crate) fn place(set: u32, cycle: u32) -> Option<Place> {
    let season = season_of(set)?;
    let sets = Some(at::<usize>(SETS)).filter(|sets| *sets != 0)?;
    unsafe {
        let read = |at: usize| std::ptr::read_volatile(at as *const u32);
        let entry = (0..usize::from(at::<u16>(SET_COUNT))).map(|i| sets + i * 24).find(|entry| read(*entry) == set)?;
        let cycles = Some(std::ptr::read_volatile((entry + 8) as *const usize)).filter(|cycles| *cycles != 0)?;
        let count = std::ptr::read_volatile((entry + 0x10) as *const u16);
        let index = (0..usize::from(count)).find(|i| read(cycles + i * 40) == cycle)?;
        Some(Place { season, index, chapter: CHAPTERS.iter().rev().position(|c| c.2 == cycle) })
    }
}

pub(crate) fn active_place() -> Option<Place> {
    let cycle = active_cycle()?;
    let set = unsafe { std::ptr::read_volatile((at::<usize>(SETS) + at::<u32>(ACTIVE_SET) as usize * 24) as *const u32) };
    place(set, cycle)
}

pub(crate) fn active_cycle() -> Option<u32> {
    let (set, cycle, count, sets) = (at::<u32>(ACTIVE_SET), at::<u32>(ACTIVE_CYCLE), at::<u16>(SET_COUNT), at::<usize>(SETS));
    if set >= u32::from(count) || sets == 0 {
        return None;
    }
    let entry = sets + set as usize * 24;
    let (cycles, cycle_count) = unsafe {
        (std::ptr::read_volatile((entry + 8) as *const usize), std::ptr::read_volatile((entry + 0x10) as *const u16))
    };
    if cycle >= u32::from(cycle_count) || cycles == 0 {
        return None;
    }
    Some(unsafe { std::ptr::read_volatile((cycles + cycle as usize * 40) as *const u32) })
}

pub(crate) fn ask(set: u32, cycle: u32) {
    let base = BASE.load(Relaxed);
    unsafe {
        let lock: unsafe extern "C" fn(usize) = std::mem::transmute(base + LOCK);
        let unlock: unsafe extern "C" fn(usize) = std::mem::transmute(base + UNLOCK);
        let set_by_hash: unsafe extern "C" fn(u32, u32) = std::mem::transmute(base + SET_CYCLE_BY_HASH);
        lock(base + WEATHER_LOCK);
        set_by_hash(set, cycle);
        unlock(base + WEATHER_LOCK);
    }
}

unsafe extern "C" fn on_update(_regs: *mut leila_loader::callhook::Regs) {
    tick();
}

static SAID: AtomicU32 = AtomicU32::new(u32::MAX);

fn say(what: u32, line: impl FnOnce()) {
    if SAID.swap(what, Relaxed) != what {
        line();
    }
}

fn tick() {
    if at::<u8>(HELD_BY_SCRIPT) != 0 || at::<u32>(FORCED_TYPE) != u32::MAX || at::<i32>(TRANSITION) >= 0 {
        say(1, || {
            tracing::info!(
                held = at::<u8>(HELD_BY_SCRIPT),
                forced = at::<i32>(FORCED_TYPE),
                transition = at::<i32>(TRANSITION),
                "weather: held by a script or mission; the chapter's season waits"
            )
        });
    }
    if at::<u8>(HELD_BY_SCRIPT) != 0 || at::<u32>(FORCED_TYPE) != u32::MAX || at::<i32>(TRANSITION) >= 0 {
        return;
    }
    let (capacity, entries, used) = (at::<u32>(FLAGS_CAPACITY), at::<usize>(FLAGS_ENTRIES), at::<u32>(FLAGS_USED));
    if capacity == 0 || !capacity.is_power_of_two() || entries == 0 {
        return;
    }
    if SEEN_ENTRIES.swap(entries, Relaxed) != entries {
        TARGET.store(0, Relaxed);
        WATCHING.store(0, Relaxed);
        FAILED.store(0, Relaxed);
    }
    let Some(&(_, set, cycle, season)) = CHAPTERS.iter().find(|c| flag_set(capacity, entries, c.0)) else {
        say(2, || tracing::info!(capacity, used, "weather: no chapter flag set yet; the title's weather as it is"));
        TARGET.store(0, Relaxed);
        return;
    };
    say(3 + cycle % 1000, || {
        tracing::info!(season, active = format_args!("{:#010x}", active_cycle().unwrap_or(0)), "weather: the story's chapter found")
    });
    let target = TARGET.load(Relaxed);
    if target == cycle && WATCHING.load(Relaxed) == 0 {
        return;
    }
    let Some(now) = active_cycle() else { return };
    if target == cycle {
        let left = WATCHING.load(Relaxed).saturating_sub(1);
        WATCHING.store(left, Relaxed);
        if now != cycle && now == BEFORE.load(Relaxed) && CHAPTERS.iter().any(|c| c.2 == now) {
            WATCHING.store(left / 4, Relaxed);
            ask(set, cycle);
            tracing::info!(season, from = format_args!("{now:#010x}"), "weather: the chapter's season asked for again");
        }
        return;
    }
    BEFORE.store(now, Relaxed);
    if now == cycle {
        TARGET.store(cycle, Relaxed);
        WATCHING.store(WATCH, Relaxed);
        FAILED.store(0, Relaxed);
        tracing::info!(season, "weather: the title already has the chapter's season");
        return;
    }
    ask(set, cycle);
    if active_cycle() == Some(cycle) {
        TARGET.store(cycle, Relaxed);
        WATCHING.store(WATCH, Relaxed);
        FAILED.store(0, Relaxed);
        tracing::info!(season, from = format_args!("{now:#010x}"), "weather: the chapter's season set");
    } else if FAILED.fetch_add(1, Relaxed) + 1 >= MOST_ASKS {
        TARGET.store(cycle, Relaxed);
        WATCHING.store(0, Relaxed);
        FAILED.store(0, Relaxed);
        tracing::warn!(season, "weather: the title did not take the chapter's season; left as it is");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flag_is_found_where_the_title_probes_for_it() {
        let mut table = vec![0u32; 16 * 3];
        let entries = table.as_mut_ptr() as usize;
        table[11 * 3] = 0x1000_000b;
        table[12 * 3] = 0x0161_2dbb;
        assert!(flag_set(16, entries, 0x0161_2dbb));
        assert!(flag_set(16, entries, 0x1000_000b));
        assert!(!flag_set(16, entries, 0x9817_5b29));
    }

    #[test]
    fn other_bytes_are_left_alone() {
        let image = vec![0xccu8; 0x600_0000];
        assert!(install(image.as_ptr() as usize, image.len()).is_err());
        assert!(install(image.as_ptr() as usize, 16).is_err());
    }

    #[test]
    fn every_chapter_s_set_is_a_season_and_they_go_forward() {
        let seasons: Vec<_> = CHAPTERS.iter().rev().map(|c| season_of(c.1).unwrap()).collect();
        assert_eq!(seasons, [0, 1, 1, 2, 3]);
        assert_eq!(season_of(0), None);
    }

    #[test]
    fn the_chapters_cycles_differ() {
        for (i, a) in CHAPTERS.iter().enumerate() {
            for b in &CHAPTERS[i + 1..] {
                assert_ne!(a.2, b.2);
                assert_ne!(a.0, b.0);
            }
        }
    }
}
