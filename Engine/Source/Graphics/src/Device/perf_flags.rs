use std::sync::OnceLock;

#[inline]
pub(crate) fn env_bool(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = flag_on(std::env::var_os(var).as_deref());
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

fn flag_on(value: Option<&std::ffi::OsStr>) -> bool {
    value
        .and_then(|v| v.to_str())
        .map(str::trim)
        .is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("off"))
}

#[inline]
pub(crate) fn opt_in(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = leila_core::switch::on(var);
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

#[inline]
pub(crate) fn opt_shared_names() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    opt_in(&ON, "LEILA_OPT_SHARED_NAMES", "shared pipeline names on lists")
}

#[inline]
pub(crate) fn direct_miss_stats() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    opt_in(&ON, "LEILA_DIRECT_MISS_STATS", "direct binding miss deltas")
}

#[inline]
pub(crate) fn cbv_remember() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    opt_in(&ON, "LEILA_CBV_REMEMBER", "remember kept constant descriptors")
}

fn cache_ways(value: Option<&std::ffi::OsStr>) -> usize {
    match leila_core::switch::word_in("LEILA_CBV_CACHE_WAYS", value, &["0", "off", "1", "2", "4"]) {
        Some("2") => 2,
        Some("4") => 4,
        _ => 1,
    }
}

pub(crate) fn cbv_cache_ways() -> usize {
    static WAYS: OnceLock<usize> = OnceLock::new();
    *WAYS.get_or_init(|| {
        let ways = cache_ways(std::env::var_os("LEILA_CBV_CACHE_WAYS").as_deref());
        tracing::info!(ways, "perf: root view cache ways (LEILA_CBV_CACHE_WAYS)");
        ways
    })
}

#[inline]
pub(crate) fn fast_heap_tables() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LEILA_FAST_HEAP_TABLES", "fast heap table cache")
}

#[inline]
pub(crate) fn opt_copy_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LEILA_OPT_COPY_BATCH", "copy-upload batching & coalescing")
}

#[inline]
pub(crate) fn opt_view_mirror() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LEILA_OPT_VIEW_MIRROR", "descriptor view mirror fast path")
}

#[inline]
pub(crate) fn opt_list_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LEILA_OPT_LIST_REUSE", "command-list reset/recycle fast path")
}

#[inline]
pub(crate) fn opt_release_held() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LEILA_OPT_RELEASE_HELD",
        "non-blocking release_held + bounded COM reaper",
    )
}

#[inline]
pub(crate) fn tile_order_sync() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_TILE_ORDER_SYNC");
        tracing::info!(on, "perf: geometry tile update ordering (LEILA_TILE_ORDER_SYNC)");
        on
    })
}

#[inline]
pub(crate) fn heap_hold() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_HEAP_HOLD");
        tracing::info!(on, "perf: heap hold and serialized CreateHeap (LEILA_HEAP_HOLD)");
        on
    })
}

pub fn opt_fence_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LEILA_OPT_FENCE_WAIT", "title fence wait")
}

#[inline]
pub(crate) fn opt_shadow_simd() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LEILA_OPT_SHADOW_SIMD", "shadow compare/diff SIMD (AVX-512/AVX2)")
}

#[inline]
pub(crate) fn opt_bufobj_scan() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LEILA_OPT_BUFOBJ_SCAN", "buffer-object dirty-block scan")
}

#[inline]
pub(crate) fn opt_shadow_scratch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "LEILA_OPT_SHADOW_SCRATCH", "shadow merge scratch reuse")
}

#[inline]
pub(crate) fn opt_skip_untouched_lists() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LEILA_OPT_SKIP_UNTOUCHED_LISTS",
        "skip submitting untouched title command lists",
    )
}

#[inline]
pub(crate) fn draw_state_dedup() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LEILA_DRAW_STATE_DEDUP",
        "deduplicate unchanged vertex/index state and IASet calls",
    )
}

#[inline]
pub(crate) fn draw_refresh_dedup() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LEILA_DRAW_REFRESH_DEDUP",
        "deduplicate repeated host-copy refreshes within a list",
    )
}

#[inline]
pub(crate) fn draw_rects_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "LEILA_DRAW_RECTS_FAST",
        "reuse the rectangle expansion snapshot buffer",
    )
}

#[inline]
pub(crate) fn coalesce_list_barriers() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_COALESCE_LIST_BARRIERS");
        tracing::info!(on, "perf: coalesce consecutive list barriers (LEILA_COALESCE_LIST_BARRIERS)");
        on
    })
}

#[inline]
pub(crate) fn twin_versioning() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_TWIN_VERSIONING");
        tracing::info!(on, "perf: depth/twin copy versioning (LEILA_TWIN_VERSIONING)");
        on
    })
}

pub(crate) fn opt_record_priority() -> u8 {
    #[cfg(windows)]
    {
        *RECORD_PRIORITY.get_or_init(|| {
            let mode = record_priority_mode(std::env::var_os("LEILA_OPT_RECORD_PRIORITY").as_deref());
            if mode != 0 {
                tracing::info!(mode, "perf: title recording threads at HIGHEST priority (LEILA_OPT_RECORD_PRIORITY)");
            }
            mode
        })
    }
    #[cfg(not(windows))]
    {
        0
    }
}

pub(crate) fn record_priority_if_read() -> u8 {
    #[cfg(windows)]
    {
        RECORD_PRIORITY.get().copied().unwrap_or(0)
    }
    #[cfg(not(windows))]
    {
        0
    }
}

#[cfg(windows)]
static RECORD_PRIORITY: OnceLock<u8> = OnceLock::new();

#[cfg(any(windows, test))]
fn record_priority_mode(value: Option<&std::ffi::OsStr>) -> u8 {
    match leila_core::switch::word_in(
        "LEILA_OPT_RECORD_PRIORITY",
        value,
        &["0", "off", "1", "on", "ab"],
    ) {
        Some("1" | "on") => 1,
        Some("ab") => 2,
        _ => 0,
    }
}

#[inline]
pub(crate) fn upload_singleflight() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_UPLOAD_SINGLEFLIGHT"))
}

#[inline]
pub(crate) fn upload_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_UPLOAD_AHEAD"))
}

#[inline]
pub(crate) fn entry_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_ENTRY_CACHE");
        tracing::info!(on, "perf: descriptor-table entry record cache (LEILA_ENTRY_CACHE, Loom C61)");
        on
    })
}

fn feed_lean_set() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_FEED_LEAN");
        if on {
            tracing::info!("the title's writes: bytes no one wrote or no list reads are left alone (LEILA_FEED_LEAN)");
        }
        on
    })
}

#[inline]
pub(crate) fn feed_lean() -> bool {
    feed_lean_set() != crate::flip::on(crate::flip::FEED_LEAN)
}

pub(crate) fn feed_lean_wanted() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| feed_lean_set() || crate::flip::switches(crate::flip::FEED_LEAN))
}

#[inline]
pub(crate) fn wddm_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_WDDM_BATCH");
        tracing::info!(on, "perf: WDDM prelude list batching (LEILA_WDDM_BATCH, Loom C63)");
        on
    })
}

#[inline]
pub(crate) fn upload_arena_shared() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_UPLOAD_ARENA_SHARED");
        tracing::info!(on, "perf: shared texture upload arenas (LEILA_UPLOAD_ARENA_SHARED)");
        on
    })
}

#[inline]
pub(crate) fn upload_arena_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_UPLOAD_ARENA_AHEAD");
        tracing::info!(on, "perf: texture upload arenas made ahead (LEILA_UPLOAD_ARENA_AHEAD)");
        on
    })
}

#[inline]
pub(crate) fn low_vram_alloc() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_LOW_VRAM_ALLOC");
        tracing::info!(on, "perf: low-VRAM heap sizes (LEILA_LOW_VRAM_ALLOC)");
        on
    })
}

#[inline]
pub(crate) fn opt_barrier_twin_scope() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_BARRIER_TWIN_SCOPE");
        tracing::info!(on, "perf: scoped depth-twin barriers (LEILA_BARRIER_TWIN_SCOPE)");
        on
    })
}

#[inline]
pub(crate) fn sparse_pressure() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_SPARSE_PRESSURE");
        tracing::info!(on, "perf: faster sparse-chunk reclaim under VRAM pressure (LEILA_SPARSE_PRESSURE)");
        on
    })
}

#[inline]
pub(crate) fn opt_barrier_bracket_scope() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_BARRIER_BRACKET_SCOPE");
        tracing::info!(on, "perf: narrowed bracket barrier scopes (LEILA_BARRIER_BRACKET_SCOPE)");
        on
    })
}

#[inline]
pub(crate) fn opt_desc_cbv() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_OPT_DESC_CBV");
        tracing::info!(on, "perf: descriptor CBV write fast path (LEILA_OPT_DESC_CBV)");
        on
    })
}

#[inline]
pub(crate) fn opt_rr_guide_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_RR_GUIDE_CACHE");
        tracing::info!(on, "perf: cached RR guide descriptor heaps (LEILA_RR_GUIDE_CACHE)");
        on
    })
}

#[inline]
pub(crate) fn opt_rr_hit_direct() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_RR_HIT_DIRECT");
        tracing::info!(on, "perf: RR hit-distance guide direct (LEILA_RR_HIT_DIRECT)");
        on
    })
}

pub(crate) fn arena_in_place() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_ARENA_IN_PLACE");
        tracing::info!(on, "perf: streaming arena read in place (LEILA_ARENA_IN_PLACE)");
        on
    }) || feed_lean()
}

#[cfg(test)]
mod tests {
    use super::{flag_on, record_priority_mode};
    use std::ffi::OsStr;

    #[test]
    fn cache_associativity_is_opt_in() {
        for (value, ways) in [(None, 1), (Some("off"), 1), (Some("3"), 1), (Some(" 2 "), 2), (Some("4"), 4)] {
            assert_eq!(super::cache_ways(value.map(OsStr::new)), ways);
        }
    }

    #[test]
    fn record_priority_is_opt_in() {
        for (v, mode) in [
            (None, 0),
            (Some(""), 0),
            (Some("0"), 0),
            (Some("off"), 0),
            (Some("yes"), 0),
            (Some("1"), 1),
            (Some(" on "), 1),
            (Some("ON"), 1),
            (Some("ab"), 2),
            (Some("AB\r\n"), 2),
        ] {
            assert_eq!(record_priority_mode(v.map(OsStr::new)), mode, "{v:?}");
        }
    }

    #[test]
    fn unset_or_other_values_leave_the_optimization_on() {
        assert!(flag_on(None));
        assert!(flag_on(Some(OsStr::new("1"))));
        assert!(flag_on(Some(OsStr::new("on"))));
        assert!(flag_on(Some(OsStr::new(""))));
    }

    #[test]
    fn zero_or_off_turn_it_off_even_with_spaces() {
        for v in ["0", "off", "OFF", "Off", "0 ", " 0", "off ", "\t0\r\n"] {
            assert!(
                !flag_on(Some(OsStr::new(v))),
                "{v:?} should turn the flag off"
            );
        }
    }

}
