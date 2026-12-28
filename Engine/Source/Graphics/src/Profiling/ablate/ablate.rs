mod programs;

use crate::flip::{self, *};
use crate::pipeline::Shader;
use crate::pipeline::host::HostPipeline;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, RwLock};

const RAY_HITS: u16 = 1;
const SHADOW_RAYS: u16 = 1 << 1;
const RAYS: u16 = 1 << 2;
const PROBES: u16 = 1 << 3;
const VOLUMETRICS: u16 = 1 << 4;
const SIMS: u16 = 1 << 5;
const PLAIN: u16 = 1 << 6;
const SHADOW_DRAWS: u16 = 1 << 7;
const KEPT_DRAWS: u16 = 1 << 8;

const DISPATCHES: [(u64, u16); 6] = [
    (NO_RAY_HITS, RAY_HITS),
    (HALF_RAY_HITS, RAY_HITS),
    (NO_SHADOW_RAYS, SHADOW_RAYS),
    (NO_PROBES, PROBES),
    (NO_VOLUMETRICS, VOLUMETRICS),
    (NO_SIMS, SIMS),
];
const ANY_DISPATCH: u64 = NO_RAY_HITS | HALF_RAY_HITS | NO_SHADOW_RAYS | NO_PROBES | NO_VOLUMETRICS | NO_SIMS;
pub(crate) const ANY_DRAW: u64 = NO_PIXELS | NO_SHADOW_DRAWS | NO_MAIN_DRAWS | NO_SCREEN_DRAWS;

const NAMES: [(u64, &str); 18] = [
    (DROP_UAV_WAITS, "waits"),
    (NO_PIXELS, "draws without pixels"),
    (NO_SHADOW_DRAWS, "shadow draws"),
    (NO_MAIN_DRAWS, "main draws"),
    (NO_SCREEN_DRAWS, "screen draws"),
    (NO_RAY_HITS, "ray hits"),
    (HALF_RAY_HITS, "half of the ray hits"),
    (NO_SHADOW_RAYS, "shadow ray traces"),
    (RAYS_MISS, "traces without hits"),
    (NO_PROBES, "probes"),
    (NO_VOLUMETRICS, "volumetrics"),
    (NO_SIMS, "simulations"),
    (NO_BUILDS, "structure updates"),
    (NO_UPSCALE, "upscales"),
    (NO_FRAMEGEN, "generated frames"),
    (STATE_TWICE, "state commands repeated"),
    (WINDOW_FENCE, "waits ahead of distant windows"),
    (COPIES_BEFORE_TILES, "batches sent ahead of tile mappings"),
];

static DONE: [[AtomicU64; 2]; 18] = [const { [const { AtomicU64::new(0) }; 2] }; 18];
static KEPT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn did(bit: u64, n: u64) {
    if let Some(at) = NAMES.iter().position(|a| a.0 == bit) {
        DONE[at][0].fetch_add(n, Relaxed);
        DONE[at][1].fetch_add(n, Relaxed);
    }
}

pub(crate) fn left_out(bit: u64) -> bool {
    let on = flip::on(bit);
    if on {
        did(bit, 1);
    }
    on
}

#[inline(always)]
pub(crate) fn issue(command: impl Fn() + Copy) {
    command();
    once_more(command);
}

#[inline(always)]
pub(crate) fn once_more(command: impl Fn() + Copy) {
    if flip::on(STATE_TWICE) {
        again(command);
    }
}

#[cold]
#[inline(never)]
fn again(command: impl Fn()) {
    did(STATE_TWICE, 1);
    command();
}

pub(crate) fn said(frames: f64) -> String {
    let mut parts = Vec::new();
    for ((_, name), done) in NAMES.iter().zip(&DONE) {
        let n = done[0].swap(0, Relaxed);
        if n != 0 {
            parts.push(format!("{name} {:.1}", n as f64 / frames.max(1.0)));
        }
    }
    let kept = KEPT.swap(0, Relaxed);
    if parts.is_empty() && kept == 0 {
        return String::new();
    }
    format!(
        "; left out or changed per frame: {}; kept {:.1}",
        parts.join(", "),
        kept as f64 / frames.max(1.0)
    )
}

pub(crate) fn idle(arm: u64) -> Option<&'static str> {
    NAMES
        .iter()
        .zip(&DONE)
        .any(|((bit, _), done)| arm & bit != 0 && done[1].load(Relaxed) == 0)
        .then_some("a part of the arm found nothing to leave out or change")
}

fn groups(hash: &str) -> u16 {
    let Some(key) = key(hash) else { return 0 };
    programs::PROGRAMS
        .binary_search_by_key(&key, |p| p.0)
        .map_or(0, |at| programs::PROGRAMS[at].1)
}

fn key(hash: &str) -> Option<u64> {
    u64::from_str_radix(hash.get(..16)?, 16).ok()
}

fn counts(shader: &Shader) -> bool {
    use leila_shader::gfx10::Encoding;
    static KNOWN: RwLock<Option<HashMap<String, bool>>> = RwLock::new(None);
    if let Some(known) = KNOWN
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|k| k.get(&shader.hash))
    {
        return *known;
    }
    let programs = shader.native_programs();
    let counts = programs.is_empty()
        || programs.iter().any(|p| match leila_shader::gfx10::decode(&p.code) {
            Ok(code) => code.iter().any(|i| match i.encoding {
                Encoding::Ds
                | Encoding::Mubuf
                | Encoding::Mtbuf
                | Encoding::Mimg
                | Encoding::Smem
                | Encoding::Flat
                | Encoding::Global => i.name().is_none_or(counting),
                _ => false,
            }),
            Err(_) => true,
        });
    KNOWN
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_default()
        .insert(shader.hash.clone(), counts);
    counts
}

fn counting(name: &str) -> bool {
    name.contains("atomic") || matches!(name, "ds_append" | "ds_consume" | "ds_ordered_count")
}

#[inline]
pub(crate) fn dispatch(p: &HostPipeline) -> bool {
    flip::on(ANY_DISPATCH) && dispatch_slow(p)
}

#[cold]
fn dispatch_slow(p: &HostPipeline) -> bool {
    let Some(stage) = p.stages.first() else { return false };
    static HALF: AtomicUsize = AtomicUsize::new(0);
    let Some(bit) = names(groups(&stage.shader.hash), flip::on) else {
        return false;
    };
    if counts(&stage.shader) {
        KEPT.fetch_add(1, Relaxed);
        return false;
    }
    if bit == HALF_RAY_HITS && HALF.fetch_add(1, Relaxed) % 2 == 0 {
        return false;
    }
    did(bit, 1);
    true
}

fn names(groups: u16, on: impl Fn(u64) -> bool) -> Option<u64> {
    DISPATCHES
        .iter()
        .find(|(bit, group)| groups & group != 0 && on(*bit))
        .map(|d| d.0)
}

pub(crate) fn plain(p: &HostPipeline) -> bool {
    p.stages
        .first()
        .is_some_and(|s| groups(&s.shader.hash) & PLAIN != 0 && !counts(&s.shader))
}

#[inline]
pub(crate) fn misses(hash: &str) -> bool {
    flip::on(RAYS_MISS) && groups(hash) & RAYS != 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Draw {
    Whole,
    NoPixels,
    Out,
}

pub(crate) fn may_go(p: &HostPipeline) -> bool {
    p.stages.iter().all(|s| {
        let t = s.translated();
        groups(&s.shader.hash) & KEPT_DRAWS == 0 && !t.stores && !t.stores_by_address
    })
}

pub(crate) fn out_unbound(p: &HostPipeline, depth: bool) -> bool {
    if p.compute || !may_go(p) {
        return false;
    }
    let all = p.stages.iter().fold(0, |all, s| all | groups(&s.shader.hash));
    let (how, bit) = draw_of(all, depth, flip::on);
    if how == Draw::Out {
        did(bit, 1);
    }
    how == Draw::Out
}

pub(crate) fn draw(p: &HostPipeline, depth: bool) -> Draw {
    if !flip::on(ANY_DRAW) {
        return Draw::Whole;
    }
    let all = p.stages.iter().fold(0, |all, s| all | groups(&s.shader.hash));
    let (how, bit) = draw_of(all, depth, flip::on);
    if how == Draw::Whole {
        return how;
    }
    let stores = p.stages.iter().any(|s| {
        let t = s.translated();
        t.stores || t.stores_by_address
    });
    if all & KEPT_DRAWS != 0 || stores {
        KEPT.fetch_add(1, Relaxed);
        return Draw::Whole;
    }
    did(bit, 1);
    how
}

fn draw_of(groups: u16, depth: bool, on: impl Fn(u64) -> bool) -> (Draw, u64) {
    let kind = if groups & SHADOW_DRAWS != 0 {
        NO_SHADOW_DRAWS
    } else if depth {
        NO_MAIN_DRAWS
    } else {
        NO_SCREEN_DRAWS
    };
    if on(kind) {
        (Draw::Out, kind)
    } else if on(NO_PIXELS) {
        (Draw::NoPixels, NO_PIXELS)
    } else {
        (Draw::Whole, 0)
    }
}

static CARD: Mutex<Option<[f64; 2]>> = Mutex::new(None);

pub(crate) fn card(idle: f64, copies: f64) {
    *CARD.lock().unwrap_or_else(|e| e.into_inner()) = Some([idle, copies]);
}

pub(crate) fn card_idle() -> Option<f64> {
    CARD.lock().unwrap_or_else(|e| e.into_inner()).map(|c| c[0])
}

pub(crate) fn card_said(ms: f64, draws: f64) -> String {
    let card = CARD.lock().unwrap_or_else(|e| e.into_inner()).take();
    card_text(card, ms, draws)
}

fn card_text(card: Option<[f64; 2]>, ms: f64, draws: f64) -> String {
    match card {
        Some([idle, copies]) => format!(
            "; card running {:.3} ms, idle {idle:.3} ms, copy wait {copies:.3} ms, {draws:.0} draws/frame",
            (ms - idle - copies).max(0.0),
        ),
        None => format!("; card not watched (LEILA_CARD_CLOCK_LOG), {draws:.0} draws/frame"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_programs_are_sorted_and_each_is_in_the_table_once() {
        assert!(programs::PROGRAMS.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(programs::PROGRAMS.iter().all(|p| p.1 != 0));
    }

    #[test]
    fn a_state_command_is_issued_once_without_the_arm() {
        let issued = std::cell::Cell::new(0);
        issue(|| issued.set(issued.get() + 1));
        assert_eq!(issued.get(), 1);
        once_more(|| issued.set(issued.get() + 1));
        assert_eq!(issued.get(), 1);
        again(|| issued.set(issued.get() + 1));
        assert_eq!(issued.get(), 2);
    }

    #[test]
    fn a_program_that_counts_by_its_group_is_never_left_out() {
        let left = DISPATCHES.iter().fold(0, |all, d| all | d.1);
        for (hash, groups) in programs::PROGRAMS {
            if groups & RAYS != 0 {
                assert_eq!(groups & (left | PLAIN), 0, "{hash:016x}");
            }
            assert!(groups & left == 0 || groups & PLAIN != 0, "{hash:016x}");
        }
        for hash in ["3592426e3e9142d8", "5a51983c7d66607b", "2fe078146e7045ff"] {
            assert_eq!(groups(hash), 0, "{hash}");
        }
        for hash in [
            "f22a76fcb967ee59",
            "6d7fe7745ab9c6d8",
            "b58eb3ca6ee46427",
            "36f04a4ed0ad1d9b",
        ] {
            assert_eq!(groups(hash), RAYS, "{hash}");
        }
    }

    #[test]
    fn a_program_is_found_by_its_hash_whatever_its_variant() {
        assert_eq!(groups("3b9d6c2ddaae83d8"), RAY_HITS | PLAIN);
        assert_eq!(groups("3b9d6c2ddaae83d8-quad-mask"), RAY_HITS | PLAIN);
        for not in ["", "3b9d", "0000000000000000", "not a hash at all"] {
            assert_eq!(groups(not), 0, "{not}");
        }
    }

    #[test]
    fn an_arm_leaves_out_its_own_group_only() {
        let only = |arm: u64| move |bit: u64| bit & arm != 0;
        assert_eq!(names(RAY_HITS | PLAIN, only(NO_RAY_HITS)), Some(NO_RAY_HITS));
        assert_eq!(names(RAY_HITS | PLAIN, only(HALF_RAY_HITS)), Some(HALF_RAY_HITS));
        assert_eq!(names(SHADOW_RAYS | PROBES | PLAIN, only(NO_PROBES)), Some(NO_PROBES));
        assert_eq!(names(RAY_HITS | PLAIN, only(NO_SIMS | DROP_UAV_WAITS)), None);
        assert_eq!(names(RAYS, |_| true), None);
        assert_eq!(names(PLAIN, |_| true), None);
        assert_eq!(DISPATCHES.iter().fold(0, |all, d| all | d.0), ANY_DISPATCH);
    }

    #[test]
    fn draws_are_told_apart_by_their_geometry_and_depth_target() {
        let only = |arm: u64| move |bit: u64| bit & arm != 0;
        assert_eq!(draw_of(SHADOW_DRAWS, true, only(NO_SHADOW_DRAWS)).0, Draw::Out);
        assert_eq!(draw_of(SHADOW_DRAWS, true, only(NO_MAIN_DRAWS)).0, Draw::Whole);
        assert_eq!(draw_of(0, true, only(NO_MAIN_DRAWS)).0, Draw::Out);
        assert_eq!(draw_of(0, false, only(NO_MAIN_DRAWS)).0, Draw::Whole);
        assert_eq!(draw_of(0, false, only(NO_SCREEN_DRAWS)).0, Draw::Out);
        assert_eq!(draw_of(0, true, only(NO_PIXELS)), (Draw::NoPixels, NO_PIXELS));
        assert_eq!(
            draw_of(SHADOW_DRAWS, true, only(NO_PIXELS | NO_SHADOW_DRAWS)).0,
            Draw::Out
        );
    }

    #[test]
    fn what_adds_to_memory_counts() {
        for name in [
            "buffer_atomic_add",
            "global_atomic_umax",
            "image_atomic_or",
            "ds_append",
            "ds_ordered_count",
        ] {
            assert!(counting(name), "{name}");
        }
        for name in [
            "buffer_store_dword",
            "image_store",
            "ds_write_b32",
            "ds_add_u32",
            "s_buffer_load_dword",
        ] {
            assert!(!counting(name), "{name}");
        }
    }

    #[test]
    fn unset_nothing_is_left_out_and_nothing_is_said() {
        assert!(!left_out(NO_UPSCALE) && !misses("6d7fe7745ab9c6d8"));
        assert!(idle(COPIES_FIRST | FG_COMPUTE).is_none());
    }

    #[test]
    fn the_cards_words_read_as_the_reader_expects() {
        assert_eq!(
            card_text(Some([1.5, 0.25]), 50.0, 5000.4),
            "; card running 48.250 ms, idle 1.500 ms, copy wait 0.250 ms, 5000 draws/frame"
        );
        assert_eq!(
            card_text(None, 50.0, 1.0),
            "; card not watched (LEILA_CARD_CLOCK_LOG), 1 draws/frame"
        );
    }
}
