use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering};

use crate::title_guards::{Code, as_known};

const HALF: (usize, [u8; 5]) = (0x146_E483, [0xE8, 0xC8, 0x3F, 0xE1, 0x01]);
const HALF_ASKED: usize = 0x328_2450;
const SPLITS: [(usize, [u8; 5]); 2] =
    [(0x146_E065, [0xE8, 0x26, 0x36, 0x85, 0xFF]), (0x570_59EE, [0xE8, 0x9D, 0xBC, 0x5B, 0xFB])];
const SPLIT_MADE: usize = 0xCC_1690;
const TITLES_SPLIT: f32 = 0.90;
const EVENER_SPLIT: f32 = 0.78;
const SCENES_SPLIT: usize = 0x84D_DD34;
const SIZE: Code = (0x1CE_8BB0, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20]);
const TABLE: Code = (0x63D_EFF8, &[0, 6, 0, 0, 0, 5, 0, 0, 0, 8, 0, 0, 0, 16, 0, 0]);
const LARGE: u32 = 3072;
const LIGHT: u32 = 1280;
const LARGE_TAKES: u64 = 4 * 4 * (LARGE as u64) * (LARGE as u64);
const SPARE: u64 = 1 << 30;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Detail {
    Title,
    Lighter,
    Sharper,
    Highest,
}

static BASE: OnceLock<usize> = OnceLock::new();
static DETAIL: OnceLock<Detail> = OnceLock::new();
static SIZE_AS_WAS: AtomicUsize = AtomicUsize::new(0);

fn detail(word: Option<&str>) -> Detail {
    match word.map(|w| w.trim().to_ascii_lowercase()).as_deref() {
        Some("lighter") => Detail::Lighter,
        Some("sharper") => Detail::Sharper,
        Some("highest") => Detail::Highest,
        _ => Detail::Title,
    }
}

fn chosen() -> Detail {
    DETAIL.get().copied().unwrap_or(Detail::Title)
}

fn sizes(detail: Detail, title: [u32; 4], free: Option<u64>) -> Option<[u32; 4]> {
    let new = match detail {
        Detail::Lighter => title.map(|s| s.min(LIGHT)),
        Detail::Highest if free.is_some_and(|f| f >= LARGE_TAKES + SPARE) => title.map(|s| s.max(LARGE)),
        _ => title,
    };
    (new != title).then_some(new)
}

fn table(bytes: &[u8]) -> [u32; 4] {
    std::array::from_fn(|i| u32::from_le_bytes(std::array::from_fn(|b| bytes[4 * i + b])))
}

fn split(share: f32, scenes: f32, detail: Detail) -> f32 {
    let sharper = matches!(detail, Detail::Sharper | Detail::Highest);
    if sharper && scenes <= 0.0 { share * (EVENER_SPLIT / TITLES_SPLIT) } else { share }
}

extern "system" fn half(view: usize) -> u8 {
    static LAST: AtomicU8 = AtomicU8::new(u8::MAX);
    static CHANGES: AtomicU32 = AtomicU32::new(0);
    let Some(&base) = BASE.get() else { return 0 };
    let title: extern "system" fn(usize) -> u8 = unsafe { std::mem::transmute(base + HALF_ASKED) };
    let half = title(view);
    if LAST.swap(half, Ordering::Relaxed) != half && leila_core::switch::on("LEILA_SUN_HALF_LOG") {
        let n = CHANGES.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 64 || n.is_power_of_two() {
            tracing::info!("sun maps: the title asks for {} size (change {n})", if half & 1 != 0 { "half" } else { "full" });
        }
    }
    if matches!(chosen(), Detail::Sharper | Detail::Highest) { 0 } else { half }
}

extern "system" fn splits(share: f32) -> usize {
    let Some(&base) = BASE.get() else { return 0 };
    let title: extern "system" fn(f32) -> usize = unsafe { std::mem::transmute(base + SPLIT_MADE) };
    let scenes = unsafe { ((base + SCENES_SPLIT) as *const f32).read() };
    title(split(share, scenes, chosen()))
}

extern "system" fn size(out: usize, level: u32, c: u32, half: usize, kind: usize) -> usize {
    static DECIDED: OnceLock<()> = OnceLock::new();
    if let Some(&base) = BASE.get() {
        DECIDED.get_or_init(|| decide(base));
    }
    let title: extern "system" fn(usize, u32, u32, usize, usize) -> usize =
        unsafe { std::mem::transmute(SIZE_AS_WAS.load(Ordering::Acquire)) };
    title(out, level, c, half, kind)
}

fn decide(base: usize) {
    let title = table(TABLE.1);
    let Some(new) = sizes(chosen(), title, leila_gpu::cardmem::free()) else {
        tracing::info!("sun maps: sizes stay {title:?}, no room for more");
        return;
    };
    let bytes: Vec<u8> = new.iter().flat_map(|s| s.to_le_bytes()).collect();
    match unsafe { leila_loader::patch(base + TABLE.0, TABLE.1, &bytes) } {
        Ok(()) => tracing::info!("sun maps: sizes {new:?}, the title's {title:?}"),
        Err(e) => tracing::warn!("sun maps: sizes stay {title:?} ({e})"),
    }
}

pub fn install(hash: &str, base: usize) {
    let detail = detail(std::env::var("LEILA_SHADOW_DETAIL").ok().as_deref());
    let log = leila_core::switch::on("LEILA_SUN_HALF_LOG");
    if (detail == Detail::Title && !log) || hash != crate::hooks::RETAIL_BUILD {
        return;
    }
    let places: [Code; 5] = [(HALF.0, &HALF.1), (SPLITS[0].0, &SPLITS[0].1), (SPLITS[1].0, &SPLITS[1].1), SIZE, TABLE];
    let sharper = matches!(detail, Detail::Sharper | Detail::Highest);
    let put = unsafe {
        if !as_known("sun maps", base, &places) {
            return;
        }
        let _ = (BASE.set(base), DETAIL.set(detail));
        let mut put = Ok(());
        if sharper || log {
            put = put.and_then(|()| leila_loader::call_site(base + HALF.0, &HALF.1, half as *const () as usize));
        }
        if sharper {
            for (rva, call) in &SPLITS {
                put = put.and_then(|()| leila_loader::call_site(base + rva, call, splits as *const () as usize));
            }
        }
        if matches!(detail, Detail::Lighter | Detail::Highest) {
            put = put.and_then(|()| leila_loader::detour(base + SIZE.0, SIZE.1, &[], size as *const () as usize, &SIZE_AS_WAS));
        }
        put
    };
    match put {
        Ok(()) => tracing::info!("sun maps: {detail:?}{}", if log { ", changes of size in the log" } else { "" }),
        Err(e) => tracing::warn!("sun maps: not all of {detail:?} in ({e})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TITLES: [u32; 4] = [1536, 1280, 2048, 4096];

    #[test]
    fn the_calls_name_the_functions_and_the_table_is_the_titles() {
        assert!(leila_loader::callhook::is_call_to(&HALF.1, HALF.0, HALF_ASKED));
        for (rva, call) in SPLITS {
            assert!(leila_loader::callhook::is_call_to(&call, rva, SPLIT_MADE), "{rva:#x}");
        }
        assert_eq!(table(TABLE.1), TITLES);
    }

    #[test]
    fn sizes_follow_the_choice_and_the_room() {
        let room = Some(LARGE_TAKES + SPARE);
        assert_eq!(LARGE_TAKES, 144 << 20);
        assert_eq!([Detail::Title, Detail::Sharper].map(|d| sizes(d, TITLES, room)), [None; 2]);
        assert_eq!(sizes(Detail::Lighter, TITLES, None), Some([1280; 4]));
        assert_eq!(sizes(Detail::Highest, TITLES, room), Some([3072, 3072, 3072, 4096]));
        assert_eq!([None, Some(0), Some(LARGE_TAKES + SPARE - 1)].map(|f| sizes(Detail::Highest, TITLES, f)), [None; 3]);
    }

    #[test]
    fn only_the_titles_own_split_gives_way() {
        assert_eq!([Detail::Title, Detail::Lighter].map(|d| split(0.90, 0.0, d)), [0.90; 2]);
        for detail in [Detail::Sharper, Detail::Highest] {
            assert!((split(0.90, 0.0, detail) - 0.78).abs() < 1e-6);
            assert!((split(0.45, 0.0, detail) - 0.39).abs() < 1e-6);
            assert_eq!([split(0.0, 0.0, detail), split(0.6, 0.6, detail)], [0.0, 0.6]);
        }
    }

    #[test]
    fn words_that_are_none_are_the_titles() {
        assert_eq!([None, Some(""), Some("off"), Some("game"), Some("best")].map(detail), [Detail::Title; 5]);
        assert_eq!([Some("Lighter"), Some("sharper "), Some("HIGHEST")].map(detail), [Detail::Lighter, Detail::Sharper, Detail::Highest]);
    }
}
