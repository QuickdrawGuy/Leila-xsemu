use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::heaps::Kind;

const NEAR: u64 = 512 << 20;
const BEGIN: u64 = 160 << 20;
const LEFT: u64 = 96 << 20;
const HURRY_BEGIN: u64 = 48 << 20;
pub(crate) const HURRY_LEFT: u64 = 16 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pace {
    pub(crate) slots: usize,
    pub(crate) look_frames: u64,
    pub(crate) bytes: u64,
    pub(crate) textures: usize,
}

pub(crate) const USUAL: Pace = Pace { slots: 2048, look_frames: 30, bytes: 4 << 20, textures: 8 };
const FAST: Pace = Pace { slots: 8192, look_frames: 8, bytes: 16 << 20, textures: 32 };
const FAST_MS: u64 = 60_000;

static OVER: AtomicU64 = AtomicU64::new(0);
static ASKED: AtomicU64 = AtomicU64::new(0);

fn pace_for(used: u64, budget: u64, last_over: u64, asked_until: u64, now: u64) -> Pace {
    let after = last_over != 0 && now.saturating_sub(last_over) < FAST_MS;
    if used > budget || after || now < asked_until { FAST } else { USUAL }
}

fn may_be_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LEILA_CARD_PACK_FAST").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no")))
}

pub(crate) fn pace(used: u64, budget: u64) -> Pace {
    if !may_be_fast() {
        return USUAL;
    }
    let now = crate::host::now_ms().max(1);
    if used > budget {
        OVER.store(now, Relaxed);
    }
    pace_for(used, budget, OVER.load(Relaxed), ASKED.load(Relaxed), now)
}

pub(crate) fn hurry() -> u64 {
    if !(textures() && may_be_fast()) {
        return 0;
    }
    let Some([heaps, taken]) = crate::texheap::bytes() else { return 0 };
    let kept = if crate::cardmem::over_target() { crate::mips::kept_bytes() } else { 0 };
    let moving = crate::mips::compact::moving();
    if kept == 0 && !moving && crate::texheap::emptiest(HURRY_LEFT).is_none() {
        return 0;
    }
    let goes = can_go(heaps.saturating_sub(taken) + kept, moving, crate::texheap::block_size());
    if goes != 0 {
        ask_fast();
    }
    goes
}

pub(crate) fn ask_fast() {
    ASKED.store(crate::host::now_ms() + FAST_MS, Relaxed);
}

fn can_go(free: u64, moving: bool, block: u64) -> u64 {
    wanted(0, 0, free, moving, true) / block.max(1) * block
}

pub(crate) fn hurried() -> bool {
    crate::host::now_ms() < ASKED.load(Relaxed)
}

impl Pace {
    pub(crate) fn fast(&self) -> bool {
        *self == FAST
    }
}

fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::cardroom::part("LEILA_CARD_PACK").unwrap_or_else(crate::cardroom::wanted);
        tracing::info!(on, "card memory: buffers lie in small heaps by size and lifetime, textures move out of the emptiest heaps (LEILA_CARD_PACK)");
        on
    })
}

pub(crate) fn buffers() -> bool {
    asked() && crate::evict::pages()
}

pub(crate) fn textures() -> bool {
    asked() != crate::flip::on_more(crate::flip::CARD_PACK) && crate::evict::pages()
}

pub(crate) fn class(kind: Kind, len: u64, tiles: bool) -> (Kind, u64) {
    const MB: u64 = 1 << 20;
    let (kind, heap) = match kind {
        Kind::Brief => (Kind::Brief, 32 * MB),
        _ if len <= 64 << 10 => (Kind::Tiny, 2 * MB),
        _ if tiles && len >= 2 * MB => (Kind::Chunk, len),
        _ if tiles => (Kind::SmallChunk, 2 * MB),
        _ if len <= 256 << 10 => (Kind::Small, 2 * MB),
        _ if len <= MB => (Kind::Middle, 2 * MB),
        _ => (Kind::Card, 8 * MB),
    };
    (kind, heap.max(len))
}

pub(crate) fn wanted(used: u64, target: u64, free: u64, moving: bool, hurried: bool) -> u64 {
    let (begin, left) = if hurried { (HURRY_BEGIN, HURRY_LEFT) } else { (BEGIN, LEFT) };
    if !hurried && used + NEAR <= target || free <= if moving { left } else { begin } {
        return 0;
    }
    free - left
}

pub(crate) fn trim_ask(asked: u64, used: u64, budget: u64, hurried: bool) -> u64 {
    if used > budget || hurried { asked } else { asked.min(LEFT) }
}

pub(crate) fn flip_idle(more: u64) -> Option<&'static str> {
    (more & crate::flip::CARD_PACK != 0 && crate::mips::compact::emptied() == 0)
        .then_some("no texture heap was emptied: the card is far below its target or little is free")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn every_piece_fits_its_heap_and_none_is_under_a_large_page() {
        for len in (1..=512).map(|n| n * (64 << 10)) {
            for (kind, tiles) in [(Kind::Card, false), (Kind::Card, true), (Kind::Brief, false)] {
                let (_, heap) = class(kind, len, tiles);
                assert!(heap >= len && heap >= 2 * MB, "{len}");
            }
        }
        assert!(class(Kind::Card, 4 * MB, true) == (Kind::Chunk, 4 * MB));
        assert!(class(Kind::Card, MB, true) == (Kind::SmallChunk, 2 * MB));
        assert!(class(Kind::Card, 64 << 10, true) == class(Kind::Card, 64 << 10, false));
        assert!(class(Kind::Brief, 64 << 10, false).0 == Kind::Brief);
    }

    #[test]
    fn textures_move_near_the_target_until_little_is_free() {
        let wanted = |used, free, moving| wanted(used, 6786 * MB, free, moving, false);
        assert_eq!(wanted(5000 * MB, 900 * MB, false), 0, "room enough");
        assert_eq!(wanted(6400 * MB, 900 * MB, false), 900 * MB - LEFT);
        assert_eq!(wanted(7400 * MB, 150 * MB, false), 0, "not worth beginning");
        assert_eq!(wanted(7400 * MB, 150 * MB, true), 150 * MB - LEFT);
        assert_eq!(wanted(7400 * MB, 90 * MB, true), 0);
    }

    #[test]
    fn asked_to_hurry_a_full_card_with_little_free_gives_some_back() {
        for (used, free, goes) in [(7029, 198, 160), (7026, 90, 64), (7108, 96, 64)] {
            for moving in [false, true] {
                assert_eq!(wanted(used * MB, 6764 * MB, free * MB, moving, true), free * MB - HURRY_LEFT);
                assert_eq!(can_go(free * MB, moving, 32 * MB), goes * MB, "{free}");
            }
            assert_eq!(trim_ask(700 * MB, used * MB, 7215 * MB, true), 700 * MB);
        }
        assert_eq!([90, 96].map(|free| wanted(7108 * MB, 6764 * MB, free * MB, true, false)), [0; 2]);
        assert_eq!([0, 20, 48].map(|free| can_go(free * MB, false, 32 * MB)), [0; 3]);
        assert_eq!(can_go(40 * MB, true, 32 * MB), 0);
        assert_eq!(wanted(3000 * MB, 6764 * MB, 90 * MB, false, true), 74 * MB);
    }

    #[test]
    fn nothing_is_hurried_where_it_is_off() {
        crate::host::alone_in_process::alone(module_path!(), "nothing_is_hurried_where_it_is_off", &[], || {
            assert!(hurry() == 0 && !hurried());
            ask_fast();
            assert!(hurried());
        });
    }

    #[test]
    fn the_trim_asks_for_no_more_than_the_mover_leaves() {
        let trim_ask = |asked, used| trim_ask(asked, used, 7238 * MB, false);
        assert_eq!(trim_ask(450 * MB, 6786 * MB), LEFT);
        assert_eq!(trim_ask(40 * MB, 6400 * MB), 40 * MB);
        assert_eq!(trim_ask(0, 6000 * MB), 0);
        assert_eq!(trim_ask(900 * MB, 7300 * MB), 900 * MB);
        assert_eq!(wanted(6786 * MB, 6786 * MB, trim_ask(450 * MB, 6786 * MB), true, false), 0);
    }

    #[test]
    fn under_the_budget_the_pace_is_as_it_was() {
        let before = Pace { slots: 2048, look_frames: 30, bytes: 4 * MB, textures: 8 };
        let budget = 7215 * MB;
        assert_eq!(pace_for(7037 * MB, budget, 0, 0, 500_000), before);
        assert_eq!(pace_for(budget, budget, 0, 0, 500_000), before);
        assert_eq!(pace_for(7037 * MB, budget, 500_000, 0, 500_000 + FAST_MS), before);
        assert_eq!(pace_for(7037 * MB, budget, 0, 500_000, 500_000), before);
        let fast = [
            pace_for(7273 * MB, budget, 0, 0, 500_000),
            pace_for(7037 * MB, budget, 500_000, 0, 499_999 + FAST_MS),
            pace_for(5000 * MB, budget, 0, 500_001, 500_000),
        ];
        assert!(fast.iter().all(|p| p.fast() && p.slots > before.slots && p.bytes > before.bytes));
    }

    #[test]
    fn unset_in_a_test_it_is_off() {
        assert!(!buffers() && !textures());
    }
}
