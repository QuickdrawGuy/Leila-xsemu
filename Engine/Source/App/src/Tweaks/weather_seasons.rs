use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};

use crate::weather::matches;
use crate::weather_chapters::{self as chapters, Place, Use, at};

const OVER_TYPE: usize = 0xab4_61b0;
const SCRIPT_TYPE: usize = 0xab4_6418;
const ON_MISSION: usize = 0x9e4_0e38;
const ATMOSPHERES: usize = 0x856_e340;

const USES: [Use; 4] = [
    (0x237_143e, 6, 2, &[0x8b, 0x0d], OVER_TYPE, "the scripted type"),
    (0x237_1079, 6, 2, &[0x8b, 0x05], SCRIPT_TYPE, "the script's own type"),
    (0x3e9_5de0, 6, 2, &[0x38, 0x0d], ON_MISSION, "the mission flag"),
    (0x334_5fc5, 7, 3, &[0x48, 0x8b, 0x05], ATMOSPHERES, "the scripted atmospheres"),
];

const DAY_BEFORE: usize = 0x237_0f28;
const DAY_BEFORE_OLD: [u8; 28] = [
    0xff, 0xc8, 0x31, 0xd2, 0xf7, 0xf1, 0x41, 0x8b, 0x04, 0x91, 0x48, 0x8d, 0x04, 0x80, 0x48, 0xc1, 0xe0, 0x04, 0x48, 0x03, 0x05,
    0xe7, 0x55, 0x7d, 0x08, 0xc3, 0xcc, 0xcc,
];
const DAY_BEFORE_NEW: [u8; 28] = [
    0x8d, 0x44, 0x08, 0xff, 0x31, 0xd2, 0xf7, 0xf1, 0x41, 0x8b, 0x04, 0x91, 0x48, 0x8d, 0x04, 0x80, 0x48, 0xc1, 0xe0, 0x04, 0x48,
    0x03, 0x05, 0xe5, 0x55, 0x7d, 0x08, 0xc3,
];

const QUIET: u32 = 600;
const MOST_ASKS: u32 = 8;

static FREE_FOR: AtomicU32 = AtomicU32::new(0);
static DONE: AtomicU32 = AtomicU32::new(0);
static FAILED: AtomicU32 = AtomicU32::new(0);
static FLAGS: AtomicUsize = AtomicUsize::new(0);
static FLAGS_USED: AtomicU32 = AtomicU32::new(0);

pub fn install(base: usize, size: usize) -> Result<String, String> {
    chapters::prepare(base, size)?;
    chapters::reach(base, size, &USES)?;
    if !matches(base, size, DAY_BEFORE, &DAY_BEFORE_OLD) {
        return Err(format!("the code at title+{DAY_BEFORE:#x} is not the one expected"));
    }
    chapters::hook(base, on_update)?;
    unsafe { leila_loader::patch(base + DAY_BEFORE, &DAY_BEFORE_OLD, &DAY_BEFORE_NEW) }
        .map_err(|e| format!("the first day's day before not repaired: {e}; the season follows the story"))?;
    Ok("the title's own schedule, in the season the story has reached (LEILA_WEATHER=seasons; after ZiZc3 and sov87)".into())
}

unsafe extern "C" fn on_update(_regs: *mut leila_loader::callhook::Regs) {
    tick();
}

fn free() -> bool {
    let atmospheres: usize = at(ATMOSPHERES);
    let scripted = atmospheres != 0 && unsafe { ((atmospheres + 4) as *const u32).read_volatile() } != 0;
    !scripted
        && at::<u8>(ON_MISSION) == 0
        && !chapters::held()
        && at::<u32>(OVER_TYPE) == u32::MAX
        && at::<i32>(SCRIPT_TYPE) < 0
}

fn moves(now: Place, wanted: Place) -> bool {
    let later = match (now.chapter, wanted.chapter) {
        (Some(now), Some(wanted)) => wanted > now,
        _ => wanted.index > now.index,
    };
    wanted.season > now.season || (wanted.season == now.season && later)
}

fn watch_loads() {
    let (entries, used) = chapters::flags().unwrap_or((0, 0));
    let (last, last_used) = (FLAGS.swap(entries, Relaxed), FLAGS_USED.swap(used, Relaxed));
    if last != entries || used < last_used {
        FREE_FOR.store(0, Relaxed);
        DONE.store(0, Relaxed);
        FAILED.store(0, Relaxed);
    }
}

fn tick() {
    watch_loads();
    if !free() {
        FREE_FOR.store(0, Relaxed);
        return;
    }
    if FREE_FOR.fetch_add(1, Relaxed) + 1 < QUIET {
        return;
    }
    FREE_FOR.store(0, Relaxed);
    let Some((set, cycle, season)) = chapters::reached() else { return };
    if DONE.load(Relaxed) == cycle {
        return;
    }
    let Some(now) = chapters::active_place() else { return };
    if chapters::place(set, cycle).is_some_and(|wanted| moves(now, wanted)) {
        chapters::ask(set, cycle);
        if chapters::active_cycle() != Some(cycle) {
            if FAILED.fetch_add(1, Relaxed) + 1 < MOST_ASKS {
                return;
            }
            tracing::warn!(season, "weather: the title did not take the story's season; left as it is");
        } else {
            tracing::info!(season, "weather: the story's season set");
        }
    }
    DONE.store(cycle, Relaxed);
    FAILED.store(0, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_season_only_moves_forward() {
        let place = |season, index, chapter| Place { season, index, chapter };
        assert!(moves(place(0, 0, None), place(0, 1, Some(0))));
        assert!(!moves(place(0, 2, None), place(0, 1, Some(0))));
        assert!(moves(place(0, 1, Some(0)), place(3, 0, Some(4))));
        assert!(moves(place(1, 2, Some(1)), place(1, 0, Some(2))), "the story's order, not the set's");
        assert!(!moves(place(1, 0, Some(2)), place(1, 2, Some(1))));
        assert!(!moves(place(1, 1, Some(1)), place(1, 1, Some(1))));
        assert!(!moves(place(2, 0, Some(3)), place(1, 1, Some(2))));
    }

    #[test]
    fn the_day_before_still_reads_the_days() {
        let aims = |code: &[u8; 28], add: usize| {
            assert_eq!(code[add..add + 3], [0x48, 0x03, 0x05]);
            (DAY_BEFORE + add + 7) as i64 + i64::from(i32::from_le_bytes(code[add + 3..add + 7].try_into().unwrap()))
        };
        assert_eq!(aims(&DAY_BEFORE_OLD, 18), 0xab4_6528);
        assert_eq!(aims(&DAY_BEFORE_NEW, 20), 0xab4_6528);
        assert_eq!(DAY_BEFORE_OLD[2..18], DAY_BEFORE_NEW[4..20]);
        for days in [5u32, 7, 30, 31] {
            for day in 1..days {
                assert_eq!((day + days - 1) % days, (day - 1) % days);
            }
            assert_eq!((days - 1) % days, days - 1);
        }
        assert_ne!(u32::MAX % 7, 6);
    }

    #[test]
    fn other_bytes_are_left_alone() {
        let image = vec![0xccu8; 0x600_0000];
        assert!(install(image.as_ptr() as usize, image.len()).is_err());
        assert!(install(image.as_ptr() as usize, 16).is_err());
    }
}
