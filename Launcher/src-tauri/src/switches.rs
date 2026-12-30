pub const PERFORMANCE: &[(&str, &str)] = &[
    ("LEILA_UPLOAD_OVERLAP", "1"),
    ("LEILA_SUBMIT_TIGHT", "1"),
    ("LEILA_GI_RAW", "1"),
    ("LEILA_PROMOTE_GI", "1"),
    ("LEILA_HEAP_COALESCE", "1"),
    ("LEILA_BIND_BUNDLE", "0"),
    ("LEILA_BIND_DIRECT", "1"),
    ("LEILA_PIXEL_TABLE", "1"),
    ("LEILA_FG_OFFLOAD", "auto"),
    ("LEILA_TEX_LAYOUT", "0"),
    ("LEILA_BARRIER_LEAN", "0"),
    ("LEILA_PROMOTE_CBV", "1"),
    ("LEILA_CLASS_CONE", "1"),
    ("LEILA_DIRECT_BASE", "1"),
    ("LEILA_USER_DENSE", "1"),
    ("LEILA_DIRECT_CBV", "1"),
    ("LEILA_DIRECT_WIDE", "1"),
    ("LEILA_CLASS_VARS", "1"),
    ("LEILA_CLASS_SIGN", "1"),
    ("LEILA_F16_ROUND_NATIVE", "1"),
    ("LEILA_STREAM_KEEP_POOL", "1"),
    ("LEILA_DOM_WIDE", "1"),
    ("LEILA_TWIN_VERSIONING", "1"),
    ("LEILA_RT_FAST_TRACE", "tlas"),
    ("LEILA_RT_STATIC_FAST_TRACE", "1"),
    ("LEILA_RT_KEEP_INDICES", "1"),
    ("LEILA_RT_SKIP_UPDATE_SIZES", "1"),
    ("LEILA_CBV_REMEMBER", "1"),
    ("LEILA_CBV_CACHE_WAYS", "4"),
    ("LEILA_SELECT_TREES", "1"),
    ("LEILA_MED3_CLAMP", "1"),
    ("LEILA_MUL_HI_NATIVE", "1"),
    ("LEILA_SHADER_TABLE_BOUNDS", "1"),
    ("LEILA_SHADER_NATIVE_GATES", "1"),
    ("LEILA_PROMOTE_TABLES", "1"),
    ("LEILA_PROMOTE_RAW", "1"),
    ("LEILA_PROMOTE_TYPED", "1"),
    ("LEILA_PROMOTE_SAMPLERS", "1"),
    ("LEILA_SHADER_FORWARD", "1"),
    ("LEILA_SHADER_SCHEDULE", "1"),
    ("LEILA_VIEW_MRU", "1"),
    ("LEILA_SIGNATURE_MRU", "1"),
    ("LEILA_THIN_SCHED", "1"),
    ("LEILA_THIN_THREADS", "6"),
    ("LEILA_SAMPLER_SECONDARY_BIAS", "1"),
    ("LEILA_GLOBAL_TABLE_PARALLEL", "1"),
    ("LEILA_HEAP_SMALL_LANES", "1"),
    ("LEILA_BUFOBJ_LEAN", "1"),
    ("LEILA_SHADER_OPT", "66091263"),
    ("LEILA_ROOT_SRV", "0"),
    ("LEILA_FG_PRESENT_QUEUE", "1"),
    ("LEILA_UPLOAD_AHEAD", "1"),
    ("LEILA_UPLOAD_SINGLEFLIGHT", "1"),
    ("LEILA_FINITE_MUL", "1"),
    ("LEILA_SHIFT_CLAMP", "1"),
    ("LEILA_REPLACE_SMALL_SET", "1"),
    ("LEILA_RETENTION_RAM_FLOOR_MB", "1536"),
    ("LEILA_PIPELINE_PHYSICAL_GUARD", "1"),
    ("LEILA_DRIVER_CACHE_QUIET", "1"),
    ("LEILA_HEAP_HOLD", "1"),
    ("LEILA_PIPELINE_IN_PLAY_WORKERS", "2"),
    ("LEILA_LAZY_HOST_LISTS", "1"),
    ("LEILA_BLOB_QUEUE_GUARD", "1"),
    ("LEILA_STAGED_MEMORY_GUARD", "1"),
    ("LEILA_AUDIO_LOCK", "1"),
    ("LEILA_COMMITTED_RT_PLACED", "1"),
    ("LEILA_LAZY_DEPTH_TWIN", "1"),
    ("LEILA_TIGHT_ALIGNMENT", "1"),
    ("LEILA_FRAME_LOWS", "1"),
    ("LEILA_HITCH_MS", "100"),
    ("LEILA_WDDM_BATCH", "1"),
    ("LEILA_UPLOAD_ARENA_SHARED", "1"),
    ("LEILA_UPLOAD_ARENA_AHEAD", "1"),
    ("LEILA_COALESCE_LIST_BARRIERS", "1"),
    ("LEILA_BARRIER_SYNC_AGGREGATE", "1"),
    ("LEILA_BARRIER_TWIN_SCOPE", "1"),
    ("LEILA_CLAMP_BUFFER_BARRIER", "1"),
    ("LEILA_DEFER_LISTS", "1"),
    ("LEILA_HOST_FLOAT", "15"),
    ("LEILA_FAST_FP", "1"),
    ("LEILA_ASYNC_COMPUTE", "1"),
    ("LEILA_ASYNC_COMPUTE_FEATURES", "1"),
    ("LEILA_TEX_BLOCK_MB", "auto"),
    ("LEILA_STREAM_FLOOR_MB", "3584"),
    ("LEILA_OPT_RECORD_PRIORITY", "1"),
    ("LEILA_HAIR_TABLES", "1"),
    ("LEILA_SHARPEN_DIRECT", "1"),
    ("LEILA_FIRST_BIND_LOCK", "1"),
    ("LEILA_UPLOAD_RETRY", "1"),
    ("LEILA_DSTORAGE_READ_RETRY", "1"),
    ("LEILA_ANISO_POINT_PLAIN", "1"),
    ("LEILA_BRANCH_GRADIENTS", "1"),
    ("LEILA_WIDE_VIEWS", "1"),
    ("LEILA_UNIFORM_JOINS", "1"),
    ("LEILA_COMPARE_WATCH", "1"),
    ("LEILA_COMPARE_ONCE", "1"),
    ("LEILA_HEAP_STREAM", "1"),
    ("LEILA_VIDEO_DIRECT", "1"),
    ("LEILA_ARENA_WARM", "1"),
    ("LEILA_LISTS_WORDS", "1"),
    ("LEILA_LISTS_STATE", "1"),
    ("LEILA_HEAP_PAGES", "1"),
    ("LEILA_HEAP_FROZEN", "1"),
];

pub const SLOW_CORES: &[(&str, &str)] = &[("LEILA_JOB_CORES", "ready")];

pub const THREADS: &str = "LEILA_THIN_THREADS";
pub const THREAD_CHOICES: &[u32] = &[0, 6, 8, 10, 12];

pub fn work_threads(choice: u32, threads: usize) -> usize {
    match choice {
        0 if threads >= 20 => 8,
        0 => 6,
        n => (n as usize).min(threads.max(6)),
    }
}

pub const PLAIN_SPEED: &str = "LEILA_PLAIN_SPEED";

pub const PLAIN_SPEED_OFF: &[&str] = &[
    "LEILA_JOB_CORES",
    "LEILA_COMPARE_WATCH",
    "LEILA_COMPARE_ONCE",
    "LEILA_HEAP_STREAM",
    "LEILA_VIDEO_DIRECT",
    "LEILA_ARENA_WARM",
    "LEILA_LISTS_WORDS",
    "LEILA_LISTS_STATE",
    "LEILA_HEAP_PAGES",
    "LEILA_HEAP_FROZEN",
];

pub const ON_IN_THE_ENGINE: &[&str] = &[
    "LEILA_ARENA_WARM",
    "LEILA_ARENA_LAST",
    "LEILA_HEAP_PAGES",
    "LEILA_HEAP_FROZEN",
    "LEILA_STORAGE_LEAN",
    "LEILA_LISTS_BINDS",
    "LEILA_FEED_LEAN",
    "LEILA_SOUND_LEAN",
    "LEILA_CARD_WINDOW",
    "LEILA_MESH_LEAN",
    "LEILA_MESH_PACK",
];

pub const MEMORY_BACK: &[&str] = &[
    "LEILA_CARD_ROOM",
    "LEILA_CARD_PACK",
    "LEILA_TEX_COMPACT",
    "LEILA_TRIM_V2",
    "LEILA_DLSS_IDLE_FREE",
];

pub fn heap_stays(engine: &str) -> Option<(&'static str, &'static str)> {
    engine.ends_with("-44a46abc").then_some(("LEILA_CARD_WINDOW_LEAVE", "0"))
}

pub const ALWAYS: &[(&str, &str)] = &[("LEILA_LAUNCHER", "1"), ("LEILA_ALLOW_NO_MESH", "1")];

pub const AMD_OFF: &[&str] = &["LEILA_LAZY_HOST_LISTS", "LEILA_SHADER_OPT"];

pub const NVIDIA_ONLY: &[&str] = &["LEILA_WIDE_VIEWS"];

pub const MANY_THREADS_ONLY: &[&str] = &["LEILA_OPT_RECORD_PRIORITY"];

pub const RADEON_WATER: &[(&str, &str)] = &[("LEILA_WATER_DIRECT", "1")];

pub const RADEON_WATER_NEEDS: &[&str] = &["LEILA_BIND_DIRECT", "LEILA_DIRECT_CBV", "LEILA_PROMOTE_CBV"];

pub const OLDER_RADEON_OFF: &[&str] = &[
    "LEILA_ASYNC_COMPUTE",
    "LEILA_ASYNC_COMPUTE_FEATURES",
    "LEILA_COALESCE_LIST_BARRIERS",
    "LEILA_BUFOBJ_LEAN",
    "LEILA_GLOBAL_TABLE_PARALLEL",
    "LEILA_REPLACE_SMALL_SET",
];

pub const FAST_MATH: &[&str] = &[
    "LEILA_FAST_FP",
    "LEILA_FINITE_MUL",
    "LEILA_CLASS_CONE",
    "LEILA_CLASS_VARS",
    "LEILA_CLASS_SIGN",
    "LEILA_F16_ROUND_NATIVE",
];

pub fn measured(vendor: Option<&str>, threads: usize) -> impl Iterator<Item = (&'static str, &'static str)> {
    let amd = vendor.is_some_and(|v| v.eq_ignore_ascii_case("AMD"));
    let other = vendor.is_some_and(|v| !v.eq_ignore_ascii_case("NVIDIA"));
    let few = threads <= 8;
    PERFORMANCE.iter().chain(ALWAYS).copied().filter(move |(k, _)| {
        !(amd && AMD_OFF.contains(k) || other && NVIDIA_ONLY.contains(k) || few && MANY_THREADS_ONLY.contains(k))
    })
}

pub const SAFE_PICTURE: &str = "LEILA_SAFE_PICTURE";

pub const SAFE_PICTURE_SHADERS: (&str, &str) = ("LEILA_SHADER_REPLACE", "0");

pub const SAFE_PICTURE_LEFT_OUT: &[&str] = &[
    "LEILA_SSR_WAVEWIDE",
];

pub const WATER_FIX: &[&str] = &["LEILA_WATER_UNWRITTEN", "LEILA_WATER_CLEAR"];

pub const SAFE_PICTURE_OFF: &[&str] = &[
    "LEILA_FAST_FP",
    "LEILA_FINITE_MUL",
    "LEILA_CLASS_CONE",
    "LEILA_CLASS_VARS",
    "LEILA_CLASS_SIGN",
    "LEILA_F16_ROUND_NATIVE",
    "LEILA_SELECT_TREES",
    "LEILA_SHADER_OPT",
    "LEILA_SHADER_FORWARD",
    "LEILA_SHADER_SCHEDULE",
    "LEILA_SHADER_TABLE_BOUNDS",
    "LEILA_SHADER_NATIVE_GATES",
    "LEILA_PIXEL_TABLE",
    "LEILA_GI_RAW",
    "LEILA_PROMOTE_GI",
    "LEILA_REPLACE_SMALL_SET",
    "LEILA_ASYNC_COMPUTE",
    "LEILA_ASYNC_COMPUTE_FEATURES",
    "LEILA_FG_OFFLOAD",
    "LEILA_BIND_DIRECT",
    "LEILA_WIDE_VIEWS",
    "LEILA_UNIFORM_JOINS",
    "LEILA_DIRECT_BASE",
    "LEILA_DIRECT_CBV",
    "LEILA_DIRECT_WIDE",
    "LEILA_USER_DENSE",
    "LEILA_DOM_WIDE",
    "LEILA_MED3_CLAMP",
    "LEILA_MUL_HI_NATIVE",
    "LEILA_SHIFT_CLAMP",
    "LEILA_PROMOTE_CBV",
    "LEILA_PROMOTE_TABLES",
    "LEILA_PROMOTE_RAW",
    "LEILA_PROMOTE_TYPED",
    "LEILA_PROMOTE_SAMPLERS",
    "LEILA_RT_FAST_TRACE",
    "LEILA_RT_STATIC_FAST_TRACE",
    "LEILA_RT_KEEP_INDICES",
    "LEILA_RT_SKIP_UPDATE_SIZES",
    "LEILA_TWIN_VERSIONING",
    "LEILA_LAZY_DEPTH_TWIN",
    "LEILA_COMMITTED_RT_PLACED",
    "LEILA_COALESCE_LIST_BARRIERS",
    "LEILA_BARRIER_SYNC_AGGREGATE",
    "LEILA_BARRIER_TWIN_SCOPE",
    "LEILA_CLAMP_BUFFER_BARRIER",
];

pub fn fixed(key: &str) -> bool {
    PERFORMANCE.iter().chain(ALWAYS).chain(RADEON_WATER).chain(SLOW_CORES).any(|(k, _)| *k == key)
}

#[cfg(test)]
pub const PLAYER: &[&str] = &[
    "LEILA_RESOLUTION",
    "LEILA_FRAME_RATE",
    "LEILA_UPSCALER",
    "LEILA_UPSCALER_SCALE",
    "LEILA_FRAME_GENERATOR",
    "LEILA_FRAME_GENERATION",
    "LEILA_TEXTURE_DETAIL",
    "LEILA_SHARPENING",
    "LEILA_REFLEX",
    "LEILA_PROMPTS",
    "LEILA_CONTROLS",
    "LEILA_PERF_OVERLAY",
    "LEILA_DISPLAY_MODE",
    "LEILA_HDR",
    "LEILA_MOD_MENU",
    "LEILA_DLSS_PRESET",
    "LEILA_FG_BACKEND",
    "LEILA_MFG_UNLOCKER",
    "LEILA_TITLE_WATCHDOG",
];

#[cfg(test)]
pub const PLACES: &[&str] = &["LEILA_DATA_DIR", "LEILA_CACHE_DIR", "LEILA_DLSS_PATH", "LEILA_STREAMLINE_DIR", "LEILA_FSR_PATH"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_measured_set_is_whole_and_once() {
        assert_eq!(PERFORMANCE.len(), 103);
        let mut names: Vec<&str> = PERFORMANCE.iter().map(|(k, _)| *k).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), PERFORMANCE.len());
        assert!(PERFORMANCE.iter().all(|(k, v)| k.starts_with("LEILA_") && !v.is_empty()));
    }

    #[test]
    fn player_options_and_places_never_hide_in_the_measured_set() {
        for (k, _) in PERFORMANCE.iter().chain(ALWAYS) {
            assert!(!PLAYER.contains(k), "{k}");
            assert!(!PLACES.contains(k), "{k}");
        }
        assert!(!PERFORMANCE.iter().any(|(k, _)| *k == "LEILA_CACHE_DIR_PICKED" || *k == "LEILA_PERF_OVERLAY"));
    }

    #[test]
    fn amd_cards_skip_the_switches_that_harm_them() {
        let nv: Vec<_> = measured(Some("NVIDIA"), 16).collect();
        let amd: Vec<_> = measured(Some("AMD"), 16).collect();
        assert_eq!(nv.len(), PERFORMANCE.len() + ALWAYS.len());
        assert_eq!(amd.len(), nv.len() - AMD_OFF.len() - NVIDIA_ONLY.len());
        assert!(!amd.iter().any(|(k, _)| AMD_OFF.contains(k) || NVIDIA_ONLY.contains(k)));
        assert!(fixed("LEILA_SHADER_OPT") && fixed("LEILA_LAUNCHER") && !fixed("LEILA_HDR"));
    }

    #[test]
    fn intel_cards_and_small_processors_skip_only_their_own() {
        let names = |v: &str, threads: usize| measured(Some(v), threads).map(|(k, _)| k).collect::<Vec<_>>();
        let all = names("NVIDIA", 12);
        let without = |off: &[&str]| all.iter().copied().filter(|k| !off.contains(k)).collect::<Vec<_>>();
        assert_eq!(names("Intel", 12), without(NVIDIA_ONLY));
        assert_eq!(names("NVIDIA", 8), without(MANY_THREADS_ONLY));
        assert!(NVIDIA_ONLY.iter().chain(MANY_THREADS_ONLY).all(|k| all.contains(k)));
    }

    #[test]
    fn the_safe_picture_only_leaves_out_measured_switches() {
        assert!(SAFE_PICTURE_OFF.iter().chain(OLDER_RADEON_OFF).all(|k| PERFORMANCE.iter().any(|(p, _)| p == k)));
        assert!(RADEON_WATER_NEEDS.iter().all(|k| SAFE_PICTURE_OFF.contains(k) && !OLDER_RADEON_OFF.contains(k)));
    }

    #[test]
    fn one_fix_turns_off_every_newer_speed_switch() {
        assert_eq!(PLAIN_SPEED_OFF.len(), 10);
        assert!(PLAIN_SPEED_OFF.iter().all(|k| PERFORMANCE.iter().chain(SLOW_CORES).any(|(p, _)| p == k)));
        assert!(PLAIN_SPEED_OFF.iter().all(|k| !SAFE_PICTURE_OFF.contains(k) && fixed(k)));
        assert!(!fixed(PLAIN_SPEED));
        assert!(["LEILA_MESH_LEAN", "LEILA_CARD_WINDOW"].iter().all(|k| ON_IN_THE_ENGINE.contains(k) && !fixed(k)));
    }

    #[test]
    fn strong_processors_get_more_threads() {
        for (threads, want) in [(4, 6), (12, 6), (16, 6), (20, 8), (24, 8), (32, 8)] {
            assert_eq!(work_threads(0, threads), want, "{threads}");
        }
        assert_eq!((work_threads(12, 24), work_threads(12, 8), work_threads(6, 24)), (12, 8, 6));
    }

    #[test]
    fn a_few_measured_values_stay_exact() {
        let get = |n: &str| PERFORMANCE.iter().find(|(k, _)| *k == n).map(|(_, v)| *v);
        assert_eq!(get("LEILA_SHADER_OPT"), Some("66091263"));
        assert_eq!(get("LEILA_STREAM_FLOOR_MB"), Some("3584"));
        assert_eq!(get("LEILA_RT_FAST_TRACE"), Some("tlas"));
        assert_eq!(get("LEILA_THIN_THREADS"), Some("6"));
        assert_eq!(get("LEILA_HOST_FLOAT"), Some("15"));
        assert_eq!(get("LEILA_HEAP_DIRECT"), None);
    }
}
