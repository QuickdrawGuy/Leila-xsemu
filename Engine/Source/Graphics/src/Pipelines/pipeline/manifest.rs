use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

const FILE: &str = "warm-manifest-v1.bin";
const MAGIC: &[u8; 8] = b"VICMAN01";
const VERSION: &[u8] = b"warm-manifest-v1";
const IDENTITY: usize = 32;
const HEADER: usize = MAGIC.len() + IDENTITY;
const RECORD: usize = 32;

const RUNTIME_ONLY: [&str; 679] = [
    "LEILA_SMOOTH_REFLECTIONS",
    "LEILA_SHADER_BAR",
    "LEILA_PHOTO_FOLDER",
    "LEILA_KEYBOARD_MOUSE",
    "LEILA_PAD_LIGHTS",
    "LEILA_DS_SPEAKER",
    "LEILA_DS_SPEAKER_VOLUME",
    "LEILA_DS_SPEAKER_RADIO",
    "LEILA_NATIVE_DRAWS",
    "LEILA_NATIVE_RECORD",
    "LEILA_JOIN_STARTS",
    "LEILA_LISTS_AHEAD",
    "LEILA_MESH_LEAN",
    "LEILA_MESH_PACK",
    "LEILA_MESH_READS",
    "LEILA_MESH_COUNTS",
    "LEILA_LATE_UNMAP",
    "LEILA_CARD_UPLOADS",
    "LEILA_STORAGE_HELD",
    "LEILA_PROFILE",
    "LEILA_STACKS",
    "LEILA_NOTE_BUFFERS",
    "LEILA_NAME_OBJECTS",
    "LEILA_HEAP_CHECK",
    "LEILA_WATCH_PICKS",
    "LEILA_ALIAS_POOL_DUMP",
    "LEILA_VOICE_LOG",
    "LEILA_XMA_DUMP",
    "LEILA_TITLE_WAITS",
    "LEILA_REFLECTION_TILES",
    "LEILA_GONE_OBJECTS",
    "LEILA_SEEN_LIST",
    "LEILA_JOB_WAKE",
    "LEILA_DRAW_COUNTS",
    "LEILA_RR_RAW",
    "LEILA_RR_IN_ORDER",
    "LEILA_CARD_TIMES_FILE",
    "LEILA_FRAME_WAITS",
    "LEILA_FAULT_LOG",
    "LEILA_FENCE_ASKED_SETTLE",
    "LEILA_WEATHER",
    "LEILA_RAIN",
    "LEILA_RECORD_POOL",
    "LEILA_PIPELINE_WAIT_LOG",
    "LEILA_DISPATCH_LOG",
    "LEILA_SUBMIT_AHEAD",
    "LEILA_FEED_EARLY",
    "LEILA_CARD_CLOCK_LOG",
    "LEILA_SUBMIT_TIGHT",
    "LEILA_THIN_SCHED",
    "LEILA_THIN_THREADS",
    "LEILA_COPY_WAIT_CPU",
    "LEILA_WINDOW_FENCE",
    "LEILA_COPIES_BEFORE_TILES",
    "LEILA_CORES",
    "LEILA_CORES_FIT",
    "LEILA_THIN_CORES",
    "LEILA_SLEEP_EXACT",
    "LEILA_GRAPHICS_CARD",
    "LEILA_COMPARE_IN_PLACE",
    "LEILA_COMPARE_WATCH",
    "LEILA_COMPARE_ONCE",
    "LEILA_COMPARE_OBJECTS",
    "LEILA_COMPARE_LATER",
    "LEILA_COMPARE_SMALL",
    "LEILA_TAKEN_WATCH",
    "LEILA_JOB_CORES",
    "LEILA_FLIP",
    "LEILA_COMPARE",
    "LEILA_FLIP_SETTINGS",
    "LEILA_FLIP_HOLD",
    "LEILA_OPT_RECORD_PRIORITY",
    "LEILA_PRELOAD_CORES",
    "LEILA_PRELOAD",
    "LEILA_KEEP_GRAPHICS_PIPELINES",
    "LEILA_KEEP_DRAWN_PIPELINES",
    "LEILA_PRUNE_DRAWN_PIPELINES",
    "LEILA_KEEP_WORLD_LOAD",
    "LEILA_STREAM_FLOOR_CLAMP",
    "LEILA_DRAWN_VRAM_GUARD",
    "LEILA_STREAM_PAUSE_LOAN",
    "LEILA_RETENTION_RAM_FLOOR_MB",
    "LEILA_QUAD_PREWARM",
    "LEILA_QUAD_VARIANT_WAIT",
    "LEILA_PIPELINE_WAIT_MS",
    "LEILA_PIPELINE_HOLD",
    "LEILA_PIPELINE_BACKGROUND_THREADS",
    "LEILA_PIPELINE_WAIT_REPEAT",
    "LEILA_AMD_LEAVE_OUT",
    "LEILA_PIPELINE_HOLD_PRIORITY",
    "LEILA_PIPELINE_IN_PLAY_WORKERS",
    "LEILA_MVFG_RETIRE_HISTORY",
    "LEILA_MVFG_SCOPED_BARRIERS",
    "LEILA_ALLOCATOR_POOL_MAX",
    "LEILA_SMALL_CARD_RESERVE",
    "LEILA_PIPELINE_PHYSICAL_GUARD",
    "LEILA_PIPELINE_BLOBS_MEMORY_MB",
    "LEILA_WORKER_STACK_MB",
    "LEILA_LOG",
    "LEILA_FRAME_LOWS",
    "LEILA_FRAME_SAMPLES",
    "LEILA_CPU_LOG",
    "LEILA_CARD_TIMES",
    "LEILA_TRACY_FINE",
    "LEILA_TRACY_WAIT",
    "LEILA_INPUT_SCRIPT",
    "LEILA_INPUT_POLL_US",
    "LEILA_RAWINPUT_THREAD",
    "LEILA_WARM_MANIFEST",
    "LEILA_CARD_LEAST_KB",
    "LEILA_WORLD_PIPELINES_WAIT",
    "LEILA_SPLASH",
    "LEILA_DSP_REVERB",
    "LEILA_XMA_CARRY_FULL_PRECISION",
    "LEILA_XMA_SIMD",
    "LEILA_SOUND_THREADS",
    "LEILA_XMA_PRIORITY",
    "LEILA_AUDIO_REALTIME",
    "LEILA_DS_HAPTICS_FLAGS",
    "LEILA_DSP_SIMD",
    "LEILA_DSP_NAN_SILENCE",
    "LEILA_DSP_SKIP_SILENCE",
    "LEILA_SOUND_LEAN",
    "LEILA_SUBRENDER_WORKERS",
    "LEILA_RAGE_OPT",
    "LEILA_PSO_CACHE",
    "LEILA_CAS_TO_LOCK_ADD",
    "LEILA_DIV4_PATCH",
    "LEILA_FAST_TANF",
    "LEILA_FAST_SCAN_4DA9EC0",
    "LEILA_SUBRENDER_LPT",
    "LEILA_LPT_DYNAMIC_POP",
    "LEILA_LPT_HOIST_DEP",
    "LEILA_DRIVER_CACHE_QUIET",
    "LEILA_FIX_SHORELINE",
    "LEILA_ALIAS_SHARE",
    "LEILA_ALIAS_PAGES",
    "LEILA_RESIDENCY_SMALL_CARD_OFF",
    "LEILA_STREAM_BUDGET_FLOOR",
    "LEILA_ALIAS_SHARE_12GB",
    "LEILA_DSTORAGE_PRIORITY",
    "LEILA_FG_PRESENT_QUEUE",
    "LEILA_FG_OFFLOAD",
    "LEILA_FG_HUDLESS_POOL",
    "LEILA_MAX_FRAME_LATENCY",
    "LEILA_FRAME_WARP",
    "LEILA_FRAME_WARP_GENERATED",
    "LEILA_FRAME_WARP_STRENGTH",
    "LEILA_FRAME_WARP_LEAD",
    "LEILA_FRAME_WARP_INPUT_DELAY_MS",
    "LEILA_FRAME_WARP_DELAYED_PAD",
    "LEILA_FRAME_WARP_ORBIT",
    "LEILA_FRAME_WARP_SMOOTH",
    "LEILA_FG_WAKE",
    "LEILA_LIGHT_WAITS",
    "LEILA_RT_KEEP_REFUSED",
    "LEILA_FRAMEWARP_DLL",
    "LEILA_HEAP_DIRECT",
    "LEILA_OBJECT_DIRECT",
    "LEILA_PACK_COPIES_ALL_AMD",
    "LEILA_HEAP_COALESCE",
    "LEILA_VOLUME_ALIAS",
    "LEILA_FILES_BUFFERED",
    "LEILA_DSTORAGE_PRIORITY4",
    "LEILA_HEAP_EARLY",
    "LEILA_HEAP_RETRY",
    "LEILA_INTEL_BLEND_NOOP",
    "LEILA_INTEL_EXPOSURE_WAIT",
    "LEILA_INTEL_BG_WORK",
    "LEILA_COPY_ENHANCED_BARRIER",
    "LEILA_COPY_PLACE_TARGET",
    "LEILA_COPY_CARD_MAX_MB",
    "LEILA_REFLEX_LIMIT",
    "LEILA_REFLEX_SYNC_FG",
    "LEILA_DLSSG_JITTER_PIXELS",
    "LEILA_FG_SUBRECT_COPY",
    "LEILA_RR_HIT_QUARTER",
    "LEILA_RR_HIT_FILL",
    "LEILA_RR_REACTIVE_FALLBACK",
    "LEILA_RR_GUIDE_DECODE",
    "LEILA_RR_GLASS_MASK",
    "LEILA_RR_PASS_MATCH",
    "LEILA_RR_PLANES_SORT",
    "LEILA_RR_CLIP_HOLD",
    "LEILA_DLSS_SANITIZE",
    "LEILA_DLSS_NR",
    "LEILA_DLSS_NR_INTENSITY",
    "LEILA_DLSS_NR_STRUCTURE",
    "LEILA_DLSS_NR_TONE",
    "LEILA_DLSS_NR_SKIN",
    "LEILA_DLSS_NR_MODEL",
    "LEILA_DLSS_NR_PRESET",
    "LEILA_DLSS_NR_AUTOMASK",
    "LEILA_DLSS_NR_FEATURE",
    "LEILA_DLSS_JITTER",
    "LEILA_DLSS_REACTIVE",
    "LEILA_GRAPHICS_QUEUE_LOCK",
    "LEILA_TURN_FIX",
    "LEILA_GI_SHORT_CYCLE",
    "LEILA_RT_TRIANGLES",
    "LEILA_RT_SHARE_PACKED_INDICES",
    "LEILA_RT_FAST_BUILD",
    "LEILA_RT_FAST_TRACE",
    "LEILA_RT_STATIC_FAST_TRACE",
    "LEILA_RT_REUSE_BUFFERS",
    "LEILA_RT_FENCE_PUBLISH",
    "LEILA_RT_DEFER_UNMAP",
    "LEILA_RT_POOL_BUDGET",
    "LEILA_RT_COPY_DISJOINT",
    "LEILA_RT_KEEP_INDICES",
    "LEILA_RT_SKIP_UPDATE_SIZES",
    "LEILA_RT_WHOLE",
    "LEILA_RT_POSITIONS_MB",
    "LEILA_RT_LIVE_SLAB",
    "LEILA_DROP_UNBUILT_RT",
    "LEILA_GPU_DETILE",
    "LEILA_WINE_AS_UPDATE_QUERY",
    "LEILA_RT_DISPATCH_GUARD",
    "LEILA_SMART_SPLIT",
    "LEILA_FRAME_SPIN_US",
    "LEILA_CONSTANTS_ONCE",
    "LEILA_ASYNC_COMPUTE",
    "LEILA_ASYNC_COMPUTE_FEATURES",
    "LEILA_UPLOAD_OVERLAP",
    "LEILA_UPLOAD_ARENA_SHARED",
    "LEILA_UPLOAD_ARENA_AHEAD",
    "LEILA_PRESENT_PACE",
    "LEILA_CARD_DIRTY_TOUCHED",
    "LEILA_CARD_CONST_POOL",
    "LEILA_JOIN_WAKE",
    "LEILA_ANTILAG2",
    "LEILA_AMD_RDNA4_PRELOAD_CAP",
    "LEILA_SIMD_BYTES",
    "LEILA_SIMD_UPLOAD",
    "LEILA_OPT_DESC_CBV",
    "LEILA_COALESCE_LIST_BARRIERS",
    "LEILA_TWIN_VERSIONING",
    "LEILA_DSTORAGE_MERGE",
    "LEILA_HAPTICS_RUN_COPY",
    "LEILA_ALIAS_OVERLAP_LIMIT",
    "LEILA_DYNAMIC_VRAM",
    "LEILA_MAX_TEX_DIM",
    "LEILA_KEPT_AUTO_CAP",
    "LEILA_RR_HEAP_POOL",
    "LEILA_UMA_BUDGET",
    "LEILA_UMA_SHARE",
    "LEILA_UMA_SINGLE_COPY",
    "LEILA_LAZY_DEPTH_TWIN",
    "LEILA_LOW_VRAM_ALLOC",
    "LEILA_SPARSE_PRESSURE",
    "LEILA_DITTOSR_MULTI",
    "LEILA_FSR_MULTI",
    "LEILA_FSR_MULTI_BESIDE",
    "LEILA_FG_EVEN_STEPS",
    "LEILA_STREAM_PRESSURE",
    "LEILA_TILE_ORDER_SYNC",
    "LEILA_HEAP_HOLD",
    "LEILA_TEX_POOLS",
    "LEILA_TEX_BLOCK_MB",
    "LEILA_MEM_LOG",
    "LEILA_CARD_MEM_DETAIL",
    "LEILA_STREAM_BUDGET_AUTO_12GB",
    "LEILA_STREAM_BUDGET_ELASTIC",
    "LEILA_STREAM_BUDGET_RESTORE",
    "LEILA_GEOMETRY_WHOLE",
    "LEILA_STREAM_FLOOR_MB",
    "LEILA_STREAM_KEEP_POOL",
    "LEILA_STREAM_POOL_RELIEF",
    "LEILA_SAMPLER_SECONDARY_BIAS",
    "LEILA_FG_PACE_HALF_STEP",
    "LEILA_HDR_FIXES",
    "LEILA_CONSERVATIVE_RETRY",
    "LEILA_INPLACE",
    "LEILA_INPLACE_STATS",
    "LEILA_MESH_WARM",
    "LEILA_DLSS_EXPOSURE_MATCH",
    "LEILA_ENTRY_CACHE",
    "LEILA_WDDM_BATCH",
    "LEILA_FEED_LEAN",
    "LEILA_OPT_DESC_COPY",
    "LEILA_OPT_DESC_SHAPE",
    "LEILA_DESCRIPTOR_STRIPES",
    "LEILA_VIEW_READY",
    "LEILA_PASS_ECHO",
    "LEILA_COPY_MEMO",
    "LEILA_OPT_VIEW_MIRROR",
    "LEILA_STAGE_RANGED_FRAMED",
    "LEILA_STAGE_SWEEP_NONBLOCK",
    "LEILA_DLSS_REFUSAL_KEEP",
    "LEILA_ANISO_POINT_PLAIN",
    "LEILA_UPLOAD_RETRY",
    "LEILA_DSTORAGE_READ_RETRY",
    "LEILA_FALLBACK_AHEAD",
    "LEILA_HEAP_SPLIT",
    "LEILA_CARD_TABLES",
    "LEILA_COMPARE_STEP_KB",
    "LEILA_FIRST_BIND_LOCK",
    "LEILA_SHARPEN_DIRECT",
    "LEILA_ARC_LISTS",
    "LEILA_DRAW_STATE_DEDUP",
    "LEILA_DRAW_REFRESH_DEDUP",
    "LEILA_DRAW_RECTS_FAST",
    "LEILA_INPLACE_WRITEBACK",
    "LEILA_ARENA_IN_PLACE",
    "LEILA_SCRATCH_MID_TIER",
    "LEILA_MIPS_SEEN_INDEX",
    "LEILA_HUDLESS_FAST",
    "LEILA_SENDPREP",
    "LEILA_SENDPREP_SAFE",
    "LEILA_KEPT_MIPS_MB",
    "LEILA_KEPT_CHECK",
    "LEILA_ULTRAWIDE_BARS",
    "LEILA_SCOPED_PRESENT_WAIT",
    "LEILA_OPT_SHADOW_SIMD",
    "LEILA_OPT_BUFOBJ_SCAN",
    "LEILA_OPT_SHADOW_SCRATCH",
    "LEILA_DEVICE_CAPS_REPORT",
    "LEILA_ULTRAWIDE_LETTERBOX",
    "LEILA_OPT_SKIP_UNTOUCHED_LISTS",
    "LEILA_REFUSAL_YIELD",
    "LEILA_MOUSE_SENS",
    "LEILA_MOUSE_INVERT_Y",
    "LEILA_WHEEL_SCROLL_INVERT",
    "LEILA_DS_TRIGGERS",
    "LEILA_DS_TRIGGER_STRENGTH",
    "LEILA_DS_TRIGGER_RUMBLE",
    "LEILA_DS_LIGHTBAR",
    "LEILA_DS_HAPTICS",
    "LEILA_DS_TOUCHPAD",
    "LEILA_HAPTICS_GAIN_DB",
    "LEILA_PERF_OVERLAY",
    "LEILA_NO_ADVISOR",
    "LEILA_STRETCH",
    "LEILA_FAST_HEAP_TABLES",
    "LEILA_OPT_COPY_BATCH",
    "LEILA_OPT_LIST_REUSE",
    "LEILA_OPT_RELEASE_HELD",
    "LEILA_OPT_FENCE_WAIT",
    "LEILA_RESIDENCY_PRIORITY",
    "LEILA_EVICT_IDLE",
    "LEILA_TEX_COMPACT",
    "LEILA_CARD_ROOM",
    "LEILA_CARD_PACK",
    "LEILA_CARD_PACK_FAST",
    "LEILA_RESET_CLEAN",
    "LEILA_RESET_ROOM",
    "LEILA_CARD_STAYS",
    "LEILA_CARD_WINDOW",
    "LEILA_CARD_WINDOW_FIRST",
    "LEILA_CARD_WINDOW_LEAVE",
    "LEILA_CARD_SLOW",
    "LEILA_LATE_JOB",
    "LEILA_DLSS_IDLE_FREE",
    "LEILA_TITLE_MEMORY",
    "LEILA_SKIP_INTRO",
    "LEILA_SKIP_BINK",
    "LEILA_SHADER_SAVE",
    "LEILA_SHADER_SAVE_ONLY",
    "LEILA_MOUSE_CAMERA",
    "LEILA_MOUSE_CAMERA_SENS",
    "LEILA_KEYBOARD_DRIVING",
    "LEILA_VEHICLE_AUTO_CENTER",
    "LEILA_MEMORY_ORPHANS",
    "LEILA_BYTE_VIEWS",
    "LEILA_OPT_FEED_UNLOCKED",
    "LEILA_OWNERLESS_VIEWS",
    "LEILA_PACK_COPIES",
    "LEILA_DEFER_LISTS",
    "LEILA_ONE_QUEUE",
    "LEILA_WRITERS",
    "LEILA_WAIT_SPIN_US",
    "LEILA_GUARD_HOT",
    "LEILA_WINE_NO_SPARSE",
    "LEILA_GPU_TIMING",
    "LEILA_HOST_RAM_FLOOR_MB",
    "LEILA_HOST_NAME",
    "LEILA_COMPILER_GUARD",
    "LEILA_CATALOG_MMAP",
    "LEILA_PIPELINE_WRITERS",
    "LEILA_PIPELINE_PENDING_MB",
    "LEILA_PIPELINE_END_WAIT_MS",
    "LEILA_BLOB_PREFETCH",
    "LEILA_LEAVE_OUT",
    "LEILA_SKIP_PIPELINES",
    "LEILA_AMD_GLASS_PREPASS",
    "LEILA_CAPTURE",
    "LEILA_CAPTURE_FRAMES",
    "LEILA_CAPTURE_WORLD",
    "LEILA_CAPTURE_WORLD_EVERY",
    "LEILA_DUMP_TARGETS",
    "LEILA_DUMP_DRAW_BYTES",
    "LEILA_PIX_MARKERS",
    "LEILA_RECORD",
    "LEILA_RECORD_AT",
    "LEILA_RECORD_FRAMES",
    "LEILA_RECORD_CONSTANTS",
    "LEILA_RECORD_COPIES",
    "LEILA_RECORD_CROP",
    "LEILA_RECORD_DEPTH",
    "LEILA_RECORD_FIRST",
    "LEILA_RECORD_FLASH",
    "LEILA_RECORD_TOGGLE_GB",
    "LEILA_AFTERMATH",
    "LEILA_AFTERMATH_PATH",
    "LEILA_ASK_WHY",
    "LEILA_STALL_S",
    "LEILA_STACKS_AT_KILL",
    "LEILA_TITLE_WATCHDOG",
    "LEILA_SHADER_NAMES",
    "LEILA_ADS_SENS",
    "LEILA_LMB_MELEE",
    "LEILA_STICK_DRAG_RANGE",
    "LEILA_FLIGHT_MOUSE",
    "LEILA_MAP_MOUSE",
    "LEILA_FIRST_PERSON",
    "LEILA_CONTROLS_INI",
    "LEILA_CLOSE_CONFIRM",
    "LEILA_WALK_KEY",
    "LEILA_WALK_SCALE",
    "LEILA_LANGUAGE",
    "LEILA_DARK_TITLE",
    "LEILA_HUD_PLACEMENT",
    "LEILA_HUD_SCALE",
    "LEILA_HAPTICS_LOG",
    "LEILA_DUALSENSE",
    "LEILA_PAD_SECONDS",
    "LEILA_PADDLES",
    "LEILA_FLYDIGI_TRIGGERS",
    "LEILA_PAD_EFFECTS_LOG",
    "LEILA_TRAINER",
    "LEILA_NO_MODS",
    "LEILA_MFG_UNLOCKER_DLL",
    "LEILA_SDL_PATH",
    "LEILA_DITTOSR_PATH",
    "LEILA_NO_TEARING",
    "LEILA_NATIVE_OUTPUT",
    "LEILA_NATIVE_SIZE",
    "LEILA_EXPOSURE",
    "LEILA_HDR_MAX_NITS",
    "LEILA_HDR_PAPER_WHITE",
    "LEILA_SHARPENING",
    "LEILA_SLFG_NO_CAMERA",
    "LEILA_SL_BUFFERS",
    "LEILA_STREAMLINE_LOG",
    "LEILA_STREAMLINE_VERIFY",
    "LEILA_DLSS_LOG",
    "LEILA_FG_HUDLESS",
    "LEILA_FG_PACE_MADE",
    "LEILA_FG_BACKEND",
    "LEILA_FSR_AUTO_EXPOSURE",
    "LEILA_FSR_PRE_EXPOSURE",
    "LEILA_REFLEX",
    "LEILA_REFLEX_SLEEP",
    "LEILA_AUDIO_ASYNC",
    "LEILA_AUDIO_LOCK",
    "LEILA_DSTORAGE_STAGING_MB",
    "LEILA_DSTORAGE_WORKERS",
    "LEILA_DSTORAGE_CACHE_CHECK",
    "LEILA_DSTORAGE_CACHE_GB",
    "LEILA_RT_PREBUILD_MEMO",
    "LEILA_RT_ONE_READ",
    "LEILA_RT_LIVE_LEAN",
    "LEILA_SAFECOPY_SIMD",
    "LEILA_WIDE_SMALL",
    "LEILA_PIECES_WHOLE_MB",
    "LEILA_PLANE_AREA",
    "LEILA_FG_SMALL_PLANE",
    "LEILA_BYTEVIEW_PLAIN",
    "LEILA_PIPELINE_MEMORY_GUARD",
    "LEILA_BLOB_QUEUE_GUARD",
    "LEILA_STAGED_MEMORY_GUARD",
    "LEILA_SMALL_TEXTURE_KEEP",
    "LEILA_WINDOW_FILTER",
    "LEILA_HOST_RAM_STREAM_CAP",
    "LEILA_SKIP_RT_PIPELINES",
    "LEILA_PIPELINE_WAIT_MULTI_DROP",
    "LEILA_PIPELINE_HOLD_PHASES",
    "LEILA_INDIRECT_PARTS",
    "LEILA_DLSS_PRESET_E_PRE_ADA",
    "LEILA_LAZY_HOST_LISTS",
    "LEILA_PHYSICAL_PAGES_FILE",
    "LEILA_TEXTURE_AT_CACHE",
    "LEILA_UPLOAD_SINGLEFLIGHT",
    "LEILA_UPLOAD_AHEAD",
    "LEILA_CVV",
    "LEILA_CVV_SMALL",
    "LEILA_FSR_VERSION",
    "LEILA_FSR_FG_VERSION",
    "LEILA_THIN_LIGHT_ABOVE_RETAIL",
    "LEILA_NO_LETTERBOX",
    "LEILA_XESS_PATH",
    "LEILA_XESS_VERIFY",
    "LEILA_XESS_JITTER",
    "LEILA_KEEP_SRV_LAYOUT",
    "LEILA_CLAMP_BUFFER_BARRIER",
    "LEILA_BARRIER_SYNC_AGGREGATE",
    "LEILA_EVEN_PACING",
    "LEILA_FRAME_CAP_PACE",
    "LEILA_SWAP_BUFFERS",
    "LEILA_BARRIER_BRACKET_SCOPE",
    "LEILA_BARRIER_TWIN_SCOPE",
    "LEILA_BARRIER_LEAN",
    "LEILA_BARRIER_COVERED",
    "LEILA_BARRIER_READS",
    "LEILA_BARRIER_EARLY",
    "LEILA_RR_GUIDE_CACHE",
    "LEILA_RR_HIT_DIRECT",
    "LEILA_STREAM_SMALL_RESERVE",
    "LEILA_MOUSEHOOK_LIVE",
    "LEILA_MIPS_STOP_GRACE",
    "LEILA_CARD_BUDGET_PERCENT",
    "LEILA_FG_COPY_SETS",
    "LEILA_DENORMALS",
    "LEILA_WATER_CLEAR",
    "LEILA_FILES_CLEAN_TAIL",
    "LEILA_INPUT_NATIVE_HID",
    "LEILA_XASYNC_POOL",
    "LEILA_XASYNC_TIED_WORK",
    "LEILA_XG_PROBE_FIX",
    "LEILA_CORES_MASK_FIX",
    "LEILA_SDL_EFFECTS",
    "LEILA_SDL_TOUCHPAD",
    "LEILA_WHEEL_SELECTOR",
    "LEILA_VEHICLE_INPUT",
    "LEILA_MOUSE_HANDOFF",
    "LEILA_CULL_FIRST",
    "LEILA_BLOB_INDEX",
    "LEILA_AUDIO_POOL",
    "LEILA_BARRIER_INDIRECT_PROMOTED",
    "LEILA_MIP_TRIM_OVER_TARGET",
    "LEILA_TEX_BASE_MIP_ALIGNED",
    "LEILA_RR_RAW_DENOISERS",
    "LEILA_RT_QUALITY",
    "LEILA_RT_SAMPLE_GRID",
    "LEILA_RT_DIRECTIONAL_SHADOWS",
    "LEILA_RT_LOCAL_SHADOWS",
    "LEILA_RT_LOD_LIGHT_SHADOWS",
    "LEILA_RT_DYNAMIC_SHADOWS",
    "LEILA_RAY_RECONSTRUCTION",
    "LEILA_RR_PRESET",
    "LEILA_RR_SHORT_HISTORY",
    "LEILA_RR_SKIP_SPATIAL",
    "LEILA_RR_TITLE_REACTIVE",
    "LEILA_RR_HIT_DISTANCE",
    "LEILA_RT_SAFE_LEVELS",
    "LEILA_RT_SAFE_GUIDES",
    "LEILA_RT_SUN_ABOVE_LOW",
    "LEILA_SOFT_SHADOWS_ABOVE_LOW",
    "LEILA_RT_LOCAL_SHADOWS_ABOVE_RETAIL",
    "LEILA_RT_GI_ULTRA",
    "LEILA_DSTORAGE_STORE",
    "LEILA_PRESET",
    "LEILA_TITLE_PRIORITY_MAX",
    "LEILA_TITLE_IDLE_LIFT",
    "LEILA_PRIORITY_BOOST",
    "LEILA_VISE",
    "LEILA_VISE_DIR",
    "LEILA_HAIR_TILE_SHADOWS",
    "LEILA_RR_EXACT_SIZE",
    "LEILA_GPU_TIMING_TOP",
    "LEILA_HITCH_MS",
    "LEILA_HITCH_LOOK",
    "LEILA_SAVE_BESIDE",
    "LEILA_DLSS_REUSE",
    "LEILA_BORDERLESS_TALL",
    "LEILA_PROMPTS_FOLLOW",
    "LEILA_TIGHT_ALIGNMENT",
    "LEILA_CARD_SPLIT",
    "LEILA_ZEROED_HEAPS",
    "LEILA_SPARSE_CHUNK_KB",
    "LEILA_VPROTECT_SPLIT",
    "LEILA_KEEP_COMPUTE",
    "LEILA_RELEASE_UNDRAWN",
    "LEILA_PATCH_WAITS",
    "LEILA_PATCH_INSERTQ",
    "LEILA_PATCH_CLZERO",
    "LEILA_OPT_SHARED_NAMES",
    "LEILA_SAMPLER_SANITIZE",
    "LEILA_ANISO_POINT_MIP",
    "LEILA_HEAP_MB",
    "LEILA_PC_HEAPS_SMALL",
    "LEILA_HOLD_PACK_KEEP",
    "LEILA_SLAB_RESERVE",
    "LEILA_PAGER_ROLLBACK_WAKE",
    "LEILA_COMMITTED_RT_PLACED",
    "LEILA_MIP_BIAS",
    "LEILA_TEXHEAP_SPARES",
    "LEILA_STREAM_CATEGORIES",
    "LEILA_GLOBAL_TABLE_BLOCK_LOCKS",
    "LEILA_GLOBAL_TABLE_PARALLEL",
    "LEILA_HEAP_LANES_FREE",
    "LEILA_HEAP_SMALL_LANES",
    "LEILA_HEAP_STREAM",
    "LEILA_HEAP_IN_PLACE",
    "LEILA_HEAP_FROZEN",
    "LEILA_HEAP_IN_PLACE_ALL",
    "LEILA_PAGES_CHANGED",
    "LEILA_HEAP_PAGES",
    "LEILA_COPY_LAST_BYTES",
    "LEILA_TRAFFIC_SAME",
    "LEILA_VIDEO_DIRECT",
    "LEILA_OBJECT_STAGING",
    "LEILA_TITLE_ASYNC",
    "LEILA_ARENA_WARM",
    "LEILA_ARENA_LAST",
    "LEILA_STORAGE_LEAN",
    "LEILA_LISTS_WORDS",
    "LEILA_LISTS_STATE",
    "LEILA_LISTS_BINDS",
    "LEILA_BUFOBJ_LEAN",
    "LEILA_TRIM_CAP",
    "LEILA_TRIM_V2",
    "LEILA_TLS_ELIDE",
    "LEILA_TLS_KEEP_INDEX",
    "LEILA_BYTE_VIEW_4G",
    "LEILA_STREAMLINE_SUBRECT",
    "LEILA_AMD_CUTSCENE_COMPUTE",
    "LEILA_PROTECT_SMALL_CATEGORIES",
    "LEILA_DSTORAGE_FILE_READS",
    "LEILA_RT_LOW",
    "LEILA_DISCORD",
    "LEILA_DISCORD_APP_ID",
    "LEILA_DISCORD_LOG_POS",
    "LEILA_TEX_JOB_LIMITS",
    "LEILA_TEX_SPEED_DEMOTE",
    "LEILA_HAIR_TABLES",
    "LEILA_SHADOW_WAIT",
    "LEILA_VIEW_SLACK",
    "LEILA_OPT_SHAPE_CACHE",
    "LEILA_ALLOCATOR_AFFINE",
    "LEILA_DIRECT_MISS_STATS",
    "LEILA_CBV_REMEMBER",
    "LEILA_CBV_CACHE_WAYS",
    "LEILA_SHADER_LAB",
    "LEILA_TRANSLATE_LAYOUT",
    "LEILA_GAME_LANGUAGE",
    "LEILA_CARD_RETURN",
    "LEILA_TARGET_IDLE_LOW",
    "LEILA_CARD_RESERVE",
    "LEILA_TARGET_HEAP_CUT",
    "LEILA_SMALL_TEX_PLACED",
    "LEILA_TITLE_LISTS",
    "LEILA_RECORD_ROOM_32",
    "LEILA_ELEMENT_NONE",
    "LEILA_RECORD_SET_GUARD",
    "LEILA_GONE_CHILD",
    "LEILA_SEARCH_BOUND",
    "LEILA_SAVE_CLOCK",
    "LEILA_STEP_LOCK",
    "LEILA_JOB_CONTEXTS",
    "LEILA_LOOKS",
    "LEILA_YELLOW",
    "LEILA_DARK_CORNERS",
    "LEILA_DARK_EDGES",
    "LEILA_HEAT_HAZE",
    "LEILA_SCREEN_OVERLAY",
    "LEILA_FLARES",
    "LEILA_AIM_DARK",
    "LEILA_CLEAN_PICTURE",
    "LEILA_PHONE_STEADY",
    "LEILA_TREES_STAY",
    "LEILA_RAY_ROOM",
    "LEILA_TEXTURE_SCALE",
    "LEILA_SHADOW_DETAIL",
    "LEILA_SUN_HALF_LOG",
    "LEILA_FIRST_MOVE",
    "LEILA_PROBE_SPACING",
    "LEILA_CARD_PACE",
    "LEILA_FG_CALM_START",
    "LEILA_READ_ORDER",
    "LEILA_UNPACK_FAST",
    "LEILA_LOAD_HANDOVER",
    "LEILA_FILM_BLACK",
    "LEILA_PAD_TAPS",
    "LEILA_HAPTICS_LOW",
    "LEILA_VOLUME",
    "LEILA_MUTE_BACKGROUND",
    "LEILA_SOUND_DEVICE",
    "LEILA_SPEAKERS_AUTO",
];
const RUNTIME_ONLY_PREFIXES: [&str; 8] = [
    "LEILA_PRELOAD_",
    "LEILA_LOG_",
    "LEILA_MENU_",
    "LEILA_PANEL_",
    "LEILA_FOVEATION",
    "LEILA_FSR_RAY_REGEN",
    "LEILA_INFLATE_",
    "LEILA_DSTORAGE_",
];
const TRANSLATION_SETTINGS_ENV: [&str; 5] = [
    "LEILA_HOST_FLOAT",
    "LEILA_HOST_NVIDIA",
    "LEILA_HOST_MAX_WAVE",
    "LEILA_HOST_AMD",
    "LEILA_VIEW_LIMIT",
];

const START_ONLY: [&str; 34] = [
    "LEILA_CACHE_DIR",
    "LEILA_PIPELINE_CACHE_DIR",
    "LEILA_RESOLUTION",
    "LEILA_CARD_TIMES",
    "LEILA_DATA_DIR",
    "LEILA_GAME_DIR",
    "LEILA_FIDELITYFX_DIR",
    "LEILA_STREAMLINE_DIR",
    "LEILA_DLSS_PATH",
    "LEILA_FSR_PATH",
    "LEILA_UPSCALER",
    "LEILA_UPSCALER_SCALE",
    "LEILA_FRAME_GENERATION",
    "LEILA_FRAME_GENERATOR",
    "LEILA_FRAME_RATE",
    "LEILA_DISPLAY_MODE",
    "LEILA_FULLSCREEN",
    "LEILA_CONTROLS",
    "LEILA_MNK",
    "LEILA_PROMPTS",
    "LEILA_MOD_MENU",
    "LEILA_MFG_UNLOCKER",
    "LEILA_TEXTURE_DETAIL",
    "LEILA_SETTINGS",
    "LEILA_STARTER",
    "LEILA_LAUNCHER",
    "LEILA_HDR",
    "LEILA_DLSS_PRESET",
    "LEILA_ALLOW_NO_MESH",
    "LEILA_DLSS_PRESET_ARCH",
    "LEILA_ALLOW_NO_RT",
    "LEILA_VRR_SYNC_INTERVAL",
    "LEILA_RT_SHADOW_FLOORS",
    "LEILA_HOST_RT",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    On,
    Verify,
}

const WORDS: [&str; 9] = ["0", "off", "false", "no", "1", "on", "true", "yes", "verify"];

fn parse_mode(value: Option<&OsStr>) -> Mode {
    match leila_core::switch::word_in("LEILA_WARM_MANIFEST", value, &WORDS) {
        Some("0" | "off" | "false" | "no") => Mode::Off,
        Some("verify") => Mode::Verify,
        _ => Mode::On,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Warm {
    Normal,
    Skip,
    Verify,
}

pub(crate) fn warm_decision(mode: Mode, warming: bool, listed: bool, on_disk: bool) -> Warm {
    if !warming || !listed || !on_disk {
        return Warm::Normal;
    }
    match mode {
        Mode::Off => Warm::Normal,
        Mode::On => Warm::Skip,
        Mode::Verify => Warm::Verify,
    }
}

pub(crate) static SKIPPED: AtomicU64 = AtomicU64::new(0);
pub(crate) static MISMATCHED: AtomicU64 = AtomicU64::new(0);

type Entries = HashMap<[u8; 16], [u8; 16]>;

struct Loaded {
    mode: Mode,
    path: PathBuf,
    identity: [u8; IDENTITY],
    state: Mutex<State>,
}

struct State {
    entries: Entries,
    dirty: bool,
}

static MANIFEST: OnceLock<Loaded> = OnceLock::new();
static FLUSHING: Mutex<()> = Mutex::new(());

fn state(loaded: &Loaded) -> std::sync::MutexGuard<'_, State> {
    loaded.state.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn load() {
    if MANIFEST.get().is_some() {
        return;
    }
    let mode = parse_mode(std::env::var_os("LEILA_WARM_MANIFEST").as_deref());
    if mode == Mode::Off {
        tracing::info!("pipeline warm manifest: off (LEILA_WARM_MANIFEST)");
        return;
    }
    let Some(dir) = super::blobs::entries_dir() else {
        tracing::debug!("pipeline warm manifest: off, the pipelines' blobs are not kept on disk");
        return;
    };
    let began = std::time::Instant::now();
    let Some(identity) = identity_now(dir) else { return };
    let path = dir.join(FILE);
    let (entries, found) = match std::fs::read(&path) {
        Ok(bytes) => match decode(&bytes, &identity) {
            Some(entries) => (entries, "this build's"),
            None => (Entries::new(), "another build's, replaced at the next save"),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => (Entries::new(), "none"),
        Err(e) => {
            tracing::warn!(error = %e, path = %path.display(), "pipeline warm manifest: not read, written anew");
            (Entries::new(), "unreadable")
        }
    };
    let count = entries.len();
    let loaded = Loaded { mode, path, identity, state: Mutex::new(State { entries, dirty: false }) };
    if MANIFEST.set(loaded).is_err() {
        return;
    }
    let ms = began.elapsed().as_millis() as u64;
    if count > 0 {
        tracing::info!(entries = count, ?mode, ms, "pipeline warm manifest: loaded, pipelines with a blob on disk are passed over undescribed");
    } else {
        tracing::debug!(file = found, ?mode, ms, "pipeline warm manifest: no entries");
    }
}

pub(crate) fn mode() -> Mode {
    MANIFEST.get().map_or(Mode::Off, |loaded| loaded.mode)
}

pub(crate) fn expected(key: &str) -> Option<String> {
    let loaded = MANIFEST.get()?;
    let key = hex16(key)?;
    let name = *state(loaded).entries.get(&key)?;
    Some(to_hex(&name))
}

fn contains_batch_in(mode: Mode, entries: &Entries, keys: &[&str], out: &mut [bool]) {
    debug_assert_eq!(keys.len(), out.len());
    out.fill(false);
    if mode != Mode::On || keys.is_empty() {
        return;
    }
    for (key, slot) in keys.iter().zip(out.iter_mut()) {
        *slot = hex16(key).is_some_and(|k| entries.contains_key(&k));
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn contains_batch(keys: &[&str], out: &mut [bool]) {
    debug_assert_eq!(keys.len(), out.len());
    out.fill(false);
    let Some(loaded) = MANIFEST.get() else { return };
    if loaded.mode != Mode::On || keys.is_empty() {
        return;
    }
    let state = state(loaded);
    contains_batch_in(loaded.mode, &state.entries, keys, out);
}

pub(crate) fn note(key: &str, name: Option<String>, run_own: bool) {
    let Some(loaded) = MANIFEST.get() else { return };
    let mut state = state(loaded);
    if described_into(&mut state.entries, key, name.as_deref(), run_own) {
        state.dirty = true;
    }
}

fn described_into(entries: &mut Entries, key: &str, name: Option<&str>, run_own: bool) -> bool {
    if run_own {
        return hex16(key).is_some_and(|key| entries.remove(&key).is_some());
    }
    name.is_some_and(|name| note_into(entries, key, name))
}

fn note_into(entries: &mut Entries, key: &str, name: &str) -> bool {
    let (Some(key), Some(name)) = (hex16(key), hex16(name)) else { return false };
    entries.insert(key, name) != Some(name)
}

pub(crate) fn forget(key: &str) {
    let (Some(loaded), Some(key)) = (MANIFEST.get(), hex16(key)) else { return };
    let mut state = state(loaded);
    if state.entries.remove(&key).is_some() {
        state.dirty = true;
    }
}

pub(crate) fn verified(key: &str, expected: &str, actual: Option<&str>) -> bool {
    if actual == Some(expected) {
        return true;
    }
    let n = MISMATCHED.fetch_add(1, Ordering::Relaxed);
    if n < 16 {
        tracing::warn!(
            pipeline = key,
            expected,
            actual = actual.unwrap_or("none"),
            "pipeline warm manifest: an entry names another blob than the pipeline's (LEILA_WARM_MANIFEST=verify), it is replaced"
        );
    }
    false
}

pub(crate) fn flush() -> Option<io::Result<usize>> {
    let loaded = MANIFEST.get()?;
    let _one = FLUSHING.lock().unwrap_or_else(|e| e.into_inner());
    let entries: Vec<([u8; 16], [u8; 16])> = {
        let mut state = state(loaded);
        if !state.dirty {
            return None;
        }
        state.dirty = false;
        state.entries.iter().map(|(k, v)| (*k, *v)).collect()
    };
    let count = entries.len();
    let bytes = encode(&loaded.identity, entries);
    match write_whole(&loaded.path, &bytes) {
        Ok(()) => {
            tracing::debug!(
                entries = count,
                skipped = SKIPPED.load(Ordering::Relaxed),
                mismatched = MISMATCHED.load(Ordering::Relaxed),
                "pipeline warm manifest: written"
            );
            Some(Ok(count))
        }
        Err(e) => {
            state(loaded).dirty = true;
            Some(Err(e))
        }
    }
}

fn decode(bytes: &[u8], identity: &[u8; IDENTITY]) -> Option<Entries> {
    if bytes.len() < HEADER || &bytes[..MAGIC.len()] != MAGIC || bytes[MAGIC.len()..HEADER] != identity[..] {
        return None;
    }
    let mut entries = Entries::new();
    for record in bytes[HEADER..].chunks_exact(RECORD) {
        let (key, name) = record.split_at(16);
        if let (Ok(key), Ok(name)) = (key.try_into(), name.try_into()) {
            entries.insert(key, name);
        }
    }
    Some(entries)
}

fn encode(identity: &[u8; IDENTITY], mut entries: Vec<([u8; 16], [u8; 16])>) -> Vec<u8> {
    entries.sort_unstable();
    let mut bytes = Vec::with_capacity(HEADER + entries.len() * RECORD);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(identity);
    for (key, name) in entries {
        bytes.extend_from_slice(&key);
        bytes.extend_from_slice(&name);
    }
    bytes
}

fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_file_name(format!("warm-manifest-v1.{}.tmp", std::process::id()));
    let written = File::create(&tmp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_data()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

fn hex16(text: &str) -> Option<[u8; 16]> {
    let digits = text.as_bytes();
    if digits.len() != 32 {
        return None;
    }
    const NIBBLE: [u8; 256] = {
        let mut table = [0xff; 256];
        let mut i = 0;
        while i < 16 {
            table[b"0123456789abcdef"[i] as usize] = i as u8;
            i += 1;
        }
        table
    };
    let mut bytes = [0u8; 16];
    let mut seen = 0;
    for (byte, pair) in bytes.iter_mut().zip(digits.chunks_exact(2)) {
        let hi = NIBBLE[usize::from(pair[0])];
        let lo = NIBBLE[usize::from(pair[1])];
        seen |= hi | lo;
        *byte = (hi << 4) | lo;
    }
    (seen < 16).then_some(bytes)
}

fn to_hex(bytes: &[u8; 16]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(32), |mut text, b| {
        let _ = write!(text, "{b:02x}");
        text
    })
}

#[derive(Clone)]
struct Parts {
    dir: Vec<u8>,
    exe: [u8; 32],
    translation: [u8; 32],
    diagnostics: bool,
    replacements: [u8; 32],
    driver: Option<u32>,
    blackwell: bool,
    samplers: Vec<u8>,
    modules: [Vec<u8>; 2],
    env: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Parts {
    fn identity(&self) -> [u8; IDENTITY] {
        let mut hash = blake3::Hasher::new();
        let mut part = |bytes: &[u8]| {
            hash.update(&(bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        };
        part(VERSION);
        part(&self.dir);
        part(&self.exe);
        part(&self.translation);
        part(&[u8::from(self.diagnostics)]);
        part(&self.replacements);
        let mut driver = vec![u8::from(self.driver.is_some())];
        driver.extend_from_slice(&self.driver.unwrap_or(0).to_le_bytes());
        driver.push(u8::from(self.blackwell));
        part(&driver);
        part(&self.samplers);
        for module in &self.modules {
            part(module);
        }
        part(&(self.env.len() as u64).to_le_bytes());
        for (key, value) in &self.env {
            part(key);
            part(value);
        }
        *hash.finalize().as_bytes()
    }
}

fn identity_now(dir: &Path) -> Option<[u8; IDENTITY]> {
    let exe = match exe_hash() {
        Ok(exe) => exe,
        Err(e) => {
            tracing::warn!(error = %e, "pipeline warm manifest: off, the executable cannot be read");
            return None;
        }
    };
    let host = crate::host::host();
    let parts = Parts {
        dir: dir.as_os_str().as_encoded_bytes().to_vec(),
        exe,
        translation: translation_settings(),
        diagnostics: cfg!(feature = "diagnostics"),
        replacements: crate::shader_replace::identity(),
        driver: host.and_then(|h| h.nvidia_driver_version()),
        blackwell: host.is_some_and(|h| h.is_nvidia_blackwell()),
        samplers: super::samplers::identity(),
        modules: [module("d3d12.dll"), module("D3D12Core.dll")],
        env: blob_env(std::env::vars_os()),
    };
    Some(parts.identity())
}

fn hashes_translation_switch(name: &str) -> bool {
    !leila_shader::RULE_SWITCHES.contains(&name)
}

fn translation_settings() -> [u8; 32] {
    translation_settings_for(leila_shader::emit::host_float_bits())
}

fn translation_settings_for(float_bits: u32) -> [u8; 32] {
    translation_settings_for_host(float_bits, leila_shader::emit::host_inline_rt())
}

fn translation_settings_for_host(float_bits: u32, inline_rt: bool) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&leila_shader::emit::loop_limit().to_le_bytes());
    crate::descriptor::host::probe_view_limit();
    hash.update(&leila_shader::emit::view_heap_limit().to_le_bytes());
    hash.update(&leila_shader::emit::view_title_limit().to_le_bytes());
    hash.update(&[u8::from(leila_shader::emit::host_uses_wave32())]);
    hash.update(&float_bits.to_le_bytes());
    hash.update(&[u8::from(leila_shader::emit::host_nvidia())]);
    hash.update(&[u8::from(leila_shader::emit::host_amd())]);
    hash.update(&[u8::from(leila_shader::emit::host_wine())]);
    if !inline_rt {
        hash.update(b"no host inline ray queries");
    }
    hash.update(&[u8::from(leila_shader::emit::host_intel())]);
    hash.update(&[u8::from(leila_shader::emit::host_rdna2())]);
    if !leila_shader::emit::host_barycentrics() {
        hash.update(b"NO_BARYCENTRICS\0");
    }
    if leila_shader::emit::host_intel() {
        hash.update(b"INTEL_FORMS\0");
    }
    hash.update(&[u8::from(leila_shader::emit::host_ray_queries())]);
    hash.update(&leila_shader::emit::shader_opt().to_le_bytes());
    hash.update(&leila_shader::emit::learned_no_live_quads_digest());
    hash_translation_switches(&mut hash, |name| std::env::var_os(name));
    if let Some(value) = std::env::var_os("LEILA_MESH_VERTICES") {
        hash.update(b"LEILA_MESH_VERTICES=");
        hash.update(value.as_encoded_bytes());
    }
    *hash.finalize().as_bytes()
}

fn hash_translation_switches(hash: &mut blake3::Hasher, value_of: impl Fn(&str) -> Option<OsString>) {
    hash.update(&(leila_shader::SWITCHES.len() as u64).to_le_bytes());
    for name in leila_shader::SWITCHES {
        if !hashes_translation_switch(name) {
            continue;
        }
        hash.update(&(name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        match value_of(name).filter(|_| !leila_shader::NAME_KEYED_SWITCHES.contains(name)) {
            Some(value) => {
                let value = value.as_encoded_bytes();
                hash.update(&[1]);
                hash.update(&(value.len() as u64).to_le_bytes());
                hash.update(value);
            }
            None => {
                hash.update(&[0]);
            }
        }
    }
}

fn exe_hash() -> io::Result<[u8; 32]> {
    let file = File::open(std::env::current_exe()?)?;
    let mut hash = blake3::Hasher::new();
    hash.update_reader(file)?;
    Ok(*hash.finalize().as_bytes())
}

fn module(name: &str) -> Vec<u8> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    const ROOM: usize = 32_768;
    let mut out = name.as_bytes().to_vec();
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let handle = unsafe { GetModuleHandleW(wide.as_ptr()) };
    if handle.is_null() {
        out.extend_from_slice(b": not loaded");
        return out;
    }
    let mut path = vec![0u16; ROOM];
    let length = unsafe { GetModuleFileNameW(handle, path.as_mut_ptr(), ROOM as u32) } as usize;
    let Some(path) = path.get(..length).filter(|p| !p.is_empty() && p.len() < ROOM) else {
        out.extend_from_slice(b": no path");
        return out;
    };
    let path = PathBuf::from(OsString::from_wide(path));
    out.extend_from_slice(b": ");
    out.extend_from_slice(path.as_os_str().as_encoded_bytes());
    match std::fs::metadata(&path) {
        Ok(meta) => {
            out.extend_from_slice(&meta.len().to_le_bytes());
            let time = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            out.extend_from_slice(&time.map_or(0, |t| t.as_nanos()).to_le_bytes());
        }
        Err(e) => out.extend_from_slice(format!(" unreadable {:?}", e.kind()).as_bytes()),
    }
    out
}

fn affects_blobs(key: &OsStr) -> bool {
    let key = key.to_string_lossy().to_ascii_uppercase();
    (key.starts_with("LEILA_") || key.starts_with("VKD3D_"))
        && !RUNTIME_ONLY.contains(&key.as_str())
        && !START_ONLY.contains(&key.as_str())
        && !RUNTIME_ONLY_PREFIXES.iter().any(|prefix| key.starts_with(prefix))
}

fn blob_env(vars: impl Iterator<Item = (OsString, OsString)>) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut env: Vec<_> = vars
        .filter(|(key, _)| {
            affects_blobs(key)
                && !leila_shader::SWITCHES.iter().any(|&name| key.eq_ignore_ascii_case(name))
                && !TRANSLATION_SETTINGS_ENV.iter().any(|&name| key.eq_ignore_ascii_case(name))
        })
        .map(|(key, value)| (key.as_encoded_bytes().to_vec(), value.as_encoded_bytes().to_vec()))
        .collect();
    env.sort();
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts() -> Parts {
        Parts {
            dir: b"C:/cache/pipelines/blobs-windows-v1-x".to_vec(),
            exe: [1; 32],
            translation: [2; 32],
            diagnostics: false,
            replacements: [3; 32],
            driver: Some(61664),
            blackwell: false,
            samplers: b"title places".to_vec(),
            modules: [b"d3d12.dll: C:/w/d3d12.dll".to_vec(), b"D3D12Core.dll: not loaded".to_vec()],
            env: vec![(b"LEILA_X".to_vec(), b"1".to_vec())],
        }
    }

    #[test]
    fn the_start_s_own_switches_leave_the_identity_as_a_preload_s() {
        let preload = blob_env([(OsString::from("LEILA_X"), OsString::from("1"))].into_iter());
        let start = blob_env(
            [
                ("LEILA_X", "1"),
                ("LEILA_UPSCALER", "dlss"),
                ("LEILA_DLSS_PRESET_ARCH", "1"),
                ("LEILA_FRAME_RATE", "60"),
                ("LEILA_CONTROLS", "auto"),
                ("LEILA_GAME_DIR", "D:/game"),
                ("LEILA_MENU_DLSS", "quality"),
                ("LEILA_PANEL_COLOR", "navy"),
                ("LEILA_RESOLUTION", "1920x1080"),
                ("LEILA_CARD_TIMES", "1"),
                ("LEILA_HOST_RT", "0"),
                ("LEILA_ALLOW_NO_RT", "1"),
            ]
            .into_iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v))),
        );
        assert_eq!(preload, start);
    }

    #[test]
    fn overlay_language_reuses_the_warm_manifest() {
        let env = |lang: Option<&str>| {
            let mut vars = vec![(OsString::from("LEILA_X"), OsString::from("1"))];
            if let Some(lang) = lang {
                vars.push((OsString::from("LEILA_LANGUAGE"), OsString::from(lang)));
            }
            blob_env(vars.into_iter())
        };
        assert_eq!(env(None), env(Some("en")));
        assert_eq!(env(Some("en")), env(Some("zh-CN")));
        let extra = blob_env(
            [
                ("LEILA_X", "1"),
                ("LEILA_LANGUAGE_EXTRA", "1"),
                ("LEILA_SHADER_OPT", "127"),
            ]
            .into_iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v))),
        );
        assert_ne!(env(None), extra);
    }

    #[test]
    fn a_host_float_mode_changes_the_translation_identity() {
        assert_ne!(translation_settings_for(0), translation_settings_for(1));
        assert_ne!(translation_settings_for(1), translation_settings_for(0b111));
        assert_eq!(translation_settings_for(0b101), translation_settings_for(0b101));
    }

    #[test]
    fn a_host_without_inline_ray_queries_changes_the_translation_identity() {
        assert_ne!(
            translation_settings_for_host(0, true),
            translation_settings_for_host(0, false),
            "a host without inline ray queries must not reuse a capable host's manifest"
        );
        assert_eq!(
            translation_settings_for_host(0b111, true),
            translation_settings_for_host(0b111, true)
        );
        assert_ne!(
            translation_settings_for_host(0b111, true),
            translation_settings_for_host(0b111, false)
        );
        assert_eq!(
            translation_settings_for(0),
            translation_settings_for_host(0, leila_shader::emit::host_inline_rt())
        );
    }

    #[test]
    fn every_part_changes_the_identity() {
        type Flip = fn(&mut Parts);
        let flips: [(&str, Flip); 15] = [
            ("dir", |p| p.dir.push(b'2')),
            ("exe", |p| p.exe[31] ^= 1),
            ("translation settings", |p| p.translation[0] ^= 1),
            ("diagnostics", |p| p.diagnostics = true),
            ("replacements", |p| p.replacements[5] ^= 1),
            ("driver version", |p| p.driver = Some(61665)),
            ("driver unknown", |p| p.driver = None),
            ("blackwell", |p| p.blackwell = true),
            ("samplers in part", |p| {
                p.samplers.extend(25u32.to_le_bytes())
            }),
            ("samplers unordered", |p| p.samplers = b"unordered".to_vec()),
            ("d3d12", |p| p.modules[0].push(b'!')),
            ("d3d12core", |p| p.modules[1] = b"D3D12Core.dll: C:/w/D3D12Core.dll".to_vec()),
            ("env value", |p| p.env[0].1 = b"2".to_vec()),
            ("env added", |p| p.env.push((b"VKD3D_CONFIG".to_vec(), b"fault".to_vec()))),
            ("env split", |p| p.env[0] = (b"LEILA_X1".to_vec(), Vec::new())),
        ];
        let base = parts().identity();
        assert_eq!(base, parts().identity(), "deterministic");
        let mut seen = std::collections::HashSet::from([base]);
        for (name, flip) in flips {
            let mut p = parts();
            flip(&mut p);
            assert!(seen.insert(p.identity()), "{name} did not change the identity");
        }
    }

    #[test]
    fn the_environment_leaves_out_runtime_knobs() {
        let vars = [
            "LEILA_PRELOAD", "LEILA_PRELOAD_FLUSH_S", "LEILA_KEEP_GRAPHICS_PIPELINES", "LEILA_KEEP_DRAWN_PIPELINES",
            "LEILA_KEEP_WORLD_LOAD", "LEILA_QUAD_PREWARM", "LEILA_QUAD_VARIANT_WAIT", "LEILA_PIPELINE_BLOBS_MEMORY_MB",
            "LEILA_PIPELINE_WAIT_MS", "LEILA_PIPELINE_HOLD", "LEILA_PIPELINE_HOLD_PRIORITY",
            "LEILA_PIPELINE_BACKGROUND_THREADS", "LEILA_WORKER_STACK_MB", "LEILA_LOG",
            "LEILA_LOG_FILE", "LEILA_CARD_TIMES", "LEILA_INPUT_SCRIPT", "LEILA_WARM_MANIFEST", "LEILA_DSP_REVERB",
            "LEILA_DSP_SKIP_SILENCE",
            "LEILA_STREAM_BUDGET_AUTO_12GB", "LEILA_STREAM_BUDGET_ELASTIC", "LEILA_STREAM_PRESSURE",
            "LEILA_GEOMETRY_WHOLE", "LEILA_STREAM_FLOOR_MB",
            "LEILA_SUBRENDER_WORKERS", "LEILA_KEPT_MIPS_MB", "LEILA_KEPT_CHECK", "LEILA_HAIR_TILE_SHADOWS",
            "LEILA_RR_EXACT_SIZE", "LEILA_GPU_TIMING_TOP", "leila_log", "PATH", "LEILAX",
            "LEILA_CATALOG_MMAP", "LEILA_BLOB_PREFETCH",
            "LEILA_DSTORAGE_WORKERS", "LEILA_DSTORAGE_STAGING_MB", "LEILA_DSTORAGE_CACHE_GB",
            "LEILA_DSTORAGE_SLOW_STORE", "LEILA_DSTORAGE_HDD_ORDER", "leila_dstorage_x",
            "LEILA_SHADER_REPLACE", "VKD3D_CONFIG", "LEILA_PRELOADX", "Leila_Pipeline_Blobs",
            "LEILA_ALLOW_NO_MESH",
            "LEILA_PRESET",
        ];
        let env = blob_env(vars.iter().rev().map(|k| (OsString::from(k), OsString::from("v"))));
        let names: Vec<&[u8]> = env.iter().map(|(k, _)| k.as_slice()).collect();
        assert_eq!(names, [&b"LEILA_PRELOADX"[..], b"LEILA_SHADER_REPLACE", b"Leila_Pipeline_Blobs", b"VKD3D_CONFIG"]);
    }

    #[test]
    fn switches_are_not_repeated_in_the_environment_identity() {
        for &name in leila_shader::SWITCHES {
            let env = blob_env([(OsString::from(name), OsString::from("1"))].into_iter());
            assert!(env.is_empty(), "{name} is hashed as environment too");
            let lower = name.to_ascii_lowercase();
            let env = blob_env([(OsString::from(&lower), OsString::from("1"))].into_iter());
            assert!(env.is_empty(), "{name} (lower case) is hashed as environment too");
        }
        for &name in leila_shader::RULE_SWITCHES {
            assert!(leila_shader::SWITCHES.contains(&name), "{name} not in SWITCHES");
            assert!(!hashes_translation_switch(name), "{name} still hashes globally");
        }
        assert!(hashes_translation_switch("LEILA_WHOLE_QUAD_READS"));
        assert!(!hashes_translation_switch("LEILA_SSR_WAVEWIDE"));
    }

    #[test]
    fn name_keyed_switches_leave_the_translation_settings_alone() {
        let hashed = |set: Option<&str>| {
            let mut hash = blake3::Hasher::new();
            hash_translation_switches(&mut hash, |name| (Some(name) == set).then(|| OsString::from("1")));
            *hash.finalize().as_bytes()
        };
        for &name in leila_shader::SWITCHES {
            let keyed = hashes_translation_switch(name) && !leila_shader::NAME_KEYED_SWITCHES.contains(&name);
            assert_eq!(hashed(Some(name)) != hashed(None), keyed, "{name}");
        }
    }

    #[test]
    fn changing_runtime_knobs_reuses_the_warm_manifest() {
        let base = parts();
        let bytes = encode(&base.identity(), vec![(name(1), name(2))]);
        for (key, value) in [
            ("LEILA_TRACY_FINE", "1"),
            ("LEILA_TRACY_WAIT", "10"),
            ("LEILA_DSP_REVERB", "0"),
            ("LEILA_SOUND_THREADS", "1"),
            ("LEILA_DSP_SKIP_SILENCE", "1"),
            ("LEILA_SOUND_LEAN", "1"),
            ("LEILA_SUBRENDER_WORKERS", "6"),
            ("LEILA_SUBRENDER_WORKERS", "auto"),
            ("LEILA_RETENTION_RAM_FLOOR_MB", "1536"),
            ("LEILA_CORES", "together"),
            ("LEILA_CORES_FIT", "1"),
            ("LEILA_THIN_CORES", "1"),
            ("LEILA_SLEEP_EXACT", "1"),
            ("LEILA_GRAPHICS_CARD", "10de:1f06"),
            ("LEILA_JOB_WAKE", "8"),
            ("LEILA_STORAGE_LEAN", "1"),
            ("LEILA_OPT_RECORD_PRIORITY", "1"),
            ("LEILA_OPT_RECORD_PRIORITY", "ab"),
            ("LEILA_OPT_RECORD_PRIORITY", "0"),
            ("LEILA_PRELOAD_CORES", "1"),
            ("LEILA_ALIAS_SHARE", "0"),
            ("LEILA_ALIAS_SHARE", "1"),
            ("LEILA_STREAM_PRESSURE", "1"),
            ("LEILA_ENTRY_CACHE", "1"),
            ("LEILA_WDDM_BATCH", "1"),
            ("LEILA_KEPT_MIPS_MB", "2048"),
            ("LEILA_KEPT_CHECK", "1"),
            ("LEILA_ULTRAWIDE_BARS", "1"),
            ("LEILA_SCOPED_PRESENT_WAIT", "1"),
            ("LEILA_ALLOW_NO_MESH", "1"),
            ("LEILA_MOUSE_CAMERA", "direct"),
            ("LEILA_MOUSE_CAMERA", "stick"),
            ("LEILA_MOUSE_CAMERA_SENS", "0.0015"),
            ("LEILA_KEYBOARD_DRIVING", "0"),
            ("LEILA_KEYBOARD_DRIVING", "1"),
            ("LEILA_VEHICLE_AUTO_CENTER", "auto"),
            ("LEILA_VEHICLE_AUTO_CENTER", "0"),
            ("LEILA_KEPT_MIPS_MB", "256"),
            ("LEILA_KEPT_MIPS_MB", "0"),
            ("LEILA_SHADER_SAVE", "C:/shader dumps"),
            ("LEILA_HOST_FLOAT", "0"),
            ("LEILA_HOST_FLOAT", "1"),
            ("LEILA_HOST_NVIDIA", "1"),
            ("LEILA_DESCRIPTOR_STRIPES", "0"),
            ("LEILA_DESCRIPTOR_STRIPES", "1"),
            ("LEILA_COPY_MEMO", "0"),
            ("LEILA_COPY_MEMO", "1"),
            ("LEILA_OPT_SKIP_UNTOUCHED_LISTS", "0"),
            ("LEILA_OPT_SKIP_UNTOUCHED_LISTS", "1"),
            ("LEILA_REFUSAL_YIELD", "0"),
            ("LEILA_REFUSAL_YIELD", "1"),
            ("LEILA_PERF_OVERLAY", "0"),
            ("LEILA_PERF_OVERLAY", "mini"),
            ("LEILA_NO_ADVISOR", "0"),
            ("LEILA_NO_ADVISOR", "1"),
            ("LEILA_STRETCH", "0"),
            ("LEILA_STRETCH", "1"),
            ("LEILA_PANEL_COLOR", "black"),
            ("LEILA_PANEL_COLOR", "navy"),
            ("LEILA_DS_TRIGGERS", "auto"),
            ("LEILA_DS_TRIGGERS", "1"),
            ("LEILA_DS_TRIGGER_STRENGTH", "strong"),
            ("LEILA_DS_TRIGGER_STRENGTH", "weak"),
            ("LEILA_DS_LIGHTBAR", "dynamic"),
            ("LEILA_DS_LIGHTBAR", "blue"),
            ("LEILA_DS_HAPTICS", "auto"),
            ("LEILA_DS_HAPTICS", "1"),
            ("LEILA_HAPTICS_GAIN_DB", "8"),
            ("LEILA_HAPTICS_GAIN_DB", "14"),
            ("LEILA_DS_TRIGGER_RUMBLE", "wall"),
            ("LEILA_DS_TOUCHPAD", "auto"),
            ("LEILA_DS_TOUCHPAD", "split"),
            ("LEILA_VEHICLE_AUTO_CENTER", "1"),
            ("LEILA_VEHICLE_AUTO_CENTER", "0"),
            ("LEILA_MOUSE_SENS", "1"),
            ("LEILA_MOUSE_SENS", "2"),
            ("LEILA_MOUSE_INVERT_Y", "0"),
            ("LEILA_MOUSE_INVERT_Y", "1"),
            ("LEILA_WHEEL_SCROLL_INVERT", "0"),
            ("LEILA_WHEEL_SCROLL_INVERT", "1"),
            ("LEILA_FAST_HEAP_TABLES", "1"),
            ("LEILA_OPT_COPY_BATCH", "0"),
            ("LEILA_OPT_VIEW_MIRROR", "0"),
            ("LEILA_OPT_LIST_REUSE", "0"),
            ("LEILA_OPT_RELEASE_HELD", "0"),
            ("LEILA_OPT_FENCE_WAIT", "0"),
            ("LEILA_RESIDENCY_PRIORITY", "0"),
            ("LEILA_EVICT_IDLE", "1"),
            ("LEILA_TEX_COMPACT", "1"),
            ("LEILA_CARD_ROOM", "0"),
            ("LEILA_CARD_ROOM", "1"),
            ("LEILA_CARD_PACK", "0"),
            ("LEILA_CARD_PACK", "1"),
            ("LEILA_RESET_CLEAN", "1"),
            ("LEILA_RESET_ROOM", "1"),
            ("LEILA_CARD_STAYS", "1"),
            ("LEILA_DLSS_IDLE_FREE", "1"),
            ("LEILA_KEPT_MIPS_MB", "512"),
            ("LEILA_KEPT_MIPS_MB", "0"),
            ("LEILA_TITLE_MEMORY", "title"),
            ("LEILA_TITLE_MEMORY", "process"),
            ("LEILA_SKIP_INTRO", "0"),
            ("LEILA_SKIP_INTRO", "1"),
            ("LEILA_SKIP_BINK", "0"),
            ("LEILA_SKIP_BINK", "all"),
            ("LEILA_PRUNE_DRAWN_PIPELINES", "0"),
            ("LEILA_PRUNE_DRAWN_PIPELINES", "1"),
            ("LEILA_PIPELINE_MEMORY_GUARD", "1"),
            ("LEILA_BLOB_QUEUE_GUARD", "1"),
            ("LEILA_STAGED_MEMORY_GUARD", "1"),
            ("LEILA_HOST_RAM_STREAM_CAP", "1"),
            ("LEILA_SKIP_RT_PIPELINES", "1"),
            ("LEILA_PIPELINE_WAIT_MULTI_DROP", "1"),
            ("LEILA_PIPELINE_HOLD_PHASES", "1"),
            ("LEILA_INDIRECT_PARTS", "3"),
            ("LEILA_DLSS_PRESET_E_PRE_ADA", "1"),
            ("LEILA_LAZY_HOST_LISTS", "1"),
            ("LEILA_PHYSICAL_PAGES_FILE", "1"),
            ("LEILA_TEXTURE_AT_CACHE", "0"),
            ("LEILA_UPLOAD_SINGLEFLIGHT", "1"),
            ("LEILA_UPLOAD_AHEAD", "1"),
            ("LEILA_CVV", "1"),
            ("LEILA_BYTE_VIEWS", "0"),
            ("LEILA_PACK_COPIES", "1"),
            ("LEILA_CATALOG_MMAP", "0"),
            ("LEILA_WAIT_SPIN_US", "50"),
            ("LEILA_DLSS_JITTER", "negate"),
            ("LEILA_DLSS_LOG", "1"),
            ("LEILA_DLSS_REACTIVE", "1"),
            ("LEILA_RT_TRIANGLES", "hybrid"),
            ("LEILA_RT_FAST_TRACE", "tlas"),
            ("LEILA_RT_REUSE_BUFFERS", "1"),
            ("LEILA_RT_FENCE_PUBLISH", "1"),
            ("LEILA_RT_DEFER_UNMAP", "never"),
            ("LEILA_DSTORAGE_WORKERS", "4"),
            ("LEILA_DSTORAGE_STAGING_MB", "64"),
            ("LEILA_DSTORAGE_CACHE_GB", "32"),
            ("LEILA_DSTORAGE_HDD_ORDER", "1"),
            ("LEILA_CATALOG_MMAP", "0"),
            ("LEILA_BLOB_PREFETCH", "0"),
            ("LEILA_CULL_FIRST", "1"),
            ("LEILA_DENORMALS", "1"),
            ("LEILA_BLOB_INDEX", "1"),
            ("LEILA_AUDIO_POOL", "0"),
            ("LEILA_BARRIER_INDIRECT_PROMOTED", "1"),
            ("LEILA_MIP_TRIM_OVER_TARGET", "1"),
            ("LEILA_TEX_BASE_MIP_ALIGNED", "1"),
            ("LEILA_RR_RAW_DENOISERS", "shadows"),
            ("LEILA_RT_QUALITY", "1"),
            ("LEILA_RT_SAMPLE_GRID", "75%"),
            ("LEILA_RT_DIRECTIONAL_SHADOWS", "ultra"),
            ("LEILA_RT_LOCAL_SHADOWS", "low"),
            ("LEILA_RT_LOD_LIGHT_SHADOWS", "on"),
            ("LEILA_RT_DYNAMIC_SHADOWS", "on"),
            ("LEILA_RAY_RECONSTRUCTION", "on"),
            ("LEILA_RR_PRESET", "E"),
            ("LEILA_RR_SHORT_HISTORY", "on"),
            ("LEILA_RR_SKIP_SPATIAL", "off"),
            ("LEILA_RR_TITLE_REACTIVE", "off"),
            ("LEILA_RR_HIT_DISTANCE", "off"),
            ("LEILA_RT_SAFE_LEVELS", "1"),
            ("LEILA_RT_SAFE_GUIDES", "1"),
            ("LEILA_RT_SUN_ABOVE_LOW", "1"),
            ("LEILA_SOFT_SHADOWS_ABOVE_LOW", "1"),
            ("LEILA_RT_LOCAL_SHADOWS_ABOVE_RETAIL", "1"),
            ("LEILA_RT_GI_ULTRA", "1"),
            ("LEILA_RT_WHOLE", "1"),
            ("LEILA_RT_POSITIONS_MB", "2048"),
            ("LEILA_RT_LIVE_SLAB", "0"),
            ("LEILA_DROP_UNBUILT_RT", "1"),
            ("LEILA_VISE", "1"),
            ("LEILA_VISE_DIR", "C:/VISE"),
            ("LEILA_DROP_UNBUILT_RT", "0"),
            ("LEILA_HOST_RT", "0"),
            ("LEILA_HOST_RT", "1"),
            ("LEILA_PATCH_WAITS", "0"),
            ("LEILA_PATCH_INSERTQ", "0"),
            ("LEILA_PATCH_CLZERO", "1"),
            ("LEILA_OPT_SHARED_NAMES", "1"),
            ("LEILA_SAFECOPY_SIMD", "auto"),
            ("LEILA_SAFECOPY_SIMD", "0"),
            ("LEILA_SAMPLER_SANITIZE", "1"),
            ("LEILA_ANISO_POINT_MIP", "1"),
            ("LEILA_HEAP_MB", "64"),
            ("LEILA_PC_HEAPS_SMALL", "1"),
            ("LEILA_HOLD_PACK_KEEP", "1"),
            ("LEILA_SLAB_RESERVE", "0"),
            ("LEILA_SLAB_RESERVE", "1"),
            ("LEILA_WINE_NO_SPARSE", "0"),
            ("LEILA_PAGER_ROLLBACK_WAKE", "1"),
            ("LEILA_COMMITTED_RT_PLACED", "0"),
            ("LEILA_COMMITTED_RT_PLACED", "1"),
            ("LEILA_GLOBAL_TABLE_BLOCK_LOCKS", "1"),
            ("LEILA_MIP_BIAS", "auto"),
            ("LEILA_STREAM_CATEGORIES", "keep"),
            ("LEILA_TEXHEAP_SPARES", "auto"),
            ("LEILA_TRIM_CAP", "1"),
            ("LEILA_TRIM_V2", "1"),
            ("LEILA_RAGE_OPT", "1"),
            ("LEILA_PSO_CACHE", "0"),
            ("LEILA_CAS_TO_LOCK_ADD", "1"),
            ("LEILA_DIV4_PATCH", "1"),
            ("LEILA_FAST_TANF", "0"),
            ("LEILA_FAST_SCAN_4DA9EC0", "1"),
            ("LEILA_SUBRENDER_LPT", "dynamic"),
            ("LEILA_LPT_DYNAMIC_POP", "1"),
            ("LEILA_LPT_HOIST_DEP", "cap6"),
            ("LEILA_TLS_ELIDE", "1"),
            ("LEILA_TLS_KEEP_INDEX", "1"),
            ("LEILA_GI_SHORT_CYCLE", "1"),
            ("LEILA_RT_LOW", "1"),
        ] {
            let mut recording = base.clone();
            recording.env.extend(blob_env([(OsString::from(key), OsString::from(value))].into_iter()));
            let entries = decode(&bytes, &recording.identity())
                .unwrap_or_else(|| panic!("{key} invalidated the manifest"));
            assert_eq!(entries.get(&name(1)), Some(&name(2)));
        }
    }

    #[test]
    fn resolved_translation_settings_are_not_hashed_again_as_raw_environment() {
        for name in TRANSLATION_SETTINGS_ENV.iter().copied().chain(leila_shader::SWITCHES.iter().copied()) {
            for key in [name.to_owned(), name.to_ascii_lowercase()] {
                assert!(
                    blob_env([(OsString::from(&key), OsString::from("1"))].into_iter()).is_empty(),
                    "{key} must be represented by resolved translation settings, not raw environment"
                );
            }
        }
        assert_eq!(
            blob_env([(OsString::from("LEILA_X"), OsString::from("1"))].into_iter()).len(),
            1
        );
    }

    #[test]
    fn changing_the_input_script_reuses_the_warm_manifest() {
        let base = parts();
        let bytes = encode(&base.identity(), vec![(name(1), name(2))]);
        for key in ["LEILA_INPUT_SCRIPT", "Leila_Input_Script"] {
            for path in ["C:/runs/a/input.route", "C:/runs/b/input.route", ""] {
                let mut scripted = base.clone();
                scripted.env.extend(blob_env([(OsString::from(key), OsString::from(path))].into_iter()));
                let entries = decode(&bytes, &scripted.identity())
                    .unwrap_or_else(|| panic!("{key}={path:?} invalidated the manifest"));
                assert_eq!(entries.get(&name(1)), Some(&name(2)));
            }
        }
        let mut longer = base.clone();
        longer
            .env
            .extend(blob_env([(OsString::from("LEILA_INPUT_SCRIPT_2"), OsString::from("x"))].into_iter()));
        assert!(decode(&bytes, &longer.identity()).is_none(), "a longer name changes the identity");
    }

    #[test]
    fn descriptor_host_switches_are_runtime_only() {
        for key in [
            "LEILA_DIRECT_MISS_STATS",
            "LEILA_CBV_REMEMBER",
            "LEILA_CBV_CACHE_WAYS",
            "LEILA_DESCRIPTOR_STRIPES",
            "LEILA_VIEW_READY",
            "LEILA_PASS_ECHO",
            "LEILA_COPY_MEMO",
            "LEILA_OPT_VIEW_MIRROR",
            "LEILA_WEATHER",
            "LEILA_RAIN",
            "LEILA_FLIP_SETTINGS",
            "LEILA_FLIP_HOLD",
            "LEILA_PROFILE",
            "LEILA_STACKS",
            "LEILA_NOTE_BUFFERS",
            "LEILA_NAME_OBJECTS",
            "LEILA_HEAP_CHECK",
            "LEILA_WATCH_PICKS",
            "LEILA_ALIAS_POOL_DUMP",
            "LEILA_VOICE_LOG",
            "LEILA_XMA_DUMP",
        ] {
            assert!(RUNTIME_ONLY.contains(&key), "{key} is not listed as runtime-only");
            assert!(!affects_blobs(OsStr::new(key)), "{key} changes the manifest identity");
        }
    }

    #[test]
    fn memory_placement_switches_keep_the_warm_manifest() {
        let base = parts();
        let bytes = encode(&base.identity(), vec![(name(1), name(2))]);
        for key in ["LEILA_LOW_VRAM_ALLOC", "LEILA_SMALL_CARD_RESERVE"] {
            for value in ["0", "1"] {
                let mut p = base.clone();
                p.env.extend(blob_env([(OsString::from(key), OsString::from(value))].into_iter()));
                let entries = decode(&bytes, &p.identity())
                    .unwrap_or_else(|| panic!("{key}={value} invalidated the manifest"));
                assert_eq!(entries.get(&name(1)), Some(&name(2)));
            }
        }
    }

    #[test]
    fn runtime_knobs_never_name_a_description_input() {
        let inputs = leila_shader::SWITCHES.iter().copied().chain(["LEILA_SHADER_REPLACE", "LEILA_PIPELINE_BLOBS"]);
        for input in inputs {
            assert!(affects_blobs(OsStr::new(input)), "{input} is left out of the identity");
            assert!(!RUNTIME_ONLY.contains(&input), "{input} is listed as runtime-only");
        }
        for knob in RUNTIME_ONLY {
            assert!(!affects_blobs(OsStr::new(knob)), "{knob}");
        }
        for knob in [
            "LEILA_RT",
            "LEILA_GI_STEADY",
            "LEILA_ANISO_16",
            "LEILA_SHADOW_COVERAGE",
            "LEILA_SUN_ALPHA_TEST",
            "LEILA_SUN_ALPHA_FAR",
            "LEILA_LOCAL_SHADOW_AVERAGE",
            "LEILA_LAMP_SHADOW_TILES",
            "LEILA_TUNED",
            "LEILA_SUN_TILE_SECOND",
            "LEILA_TILE_KEYS_JOINED",
            "LEILA_DEPTH_STEPS",
            "LEILA_REFLECTION_NOISE",
            "LEILA_LIGHT_GUARDS",
            "LEILA_STRICT",
        ] {
            assert!(affects_blobs(OsStr::new(knob)), "{knob} is left out of the identity");
            assert!(!RUNTIME_ONLY.contains(&knob), "{knob} is listed as runtime-only");
        }
    }

    #[test]
    fn pipeline_cache_runtime_knobs_keep_the_warm_manifest() {
        for key in [
            "LEILA_CATALOG_MMAP",
            "LEILA_COMPILER_GUARD",
            "LEILA_BLOB_PREFETCH",
            "LEILA_PIPELINE_WRITERS",
            "LEILA_PIPELINE_PENDING_MB",
            "LEILA_PIPELINE_END_WAIT_MS",
            "LEILA_SHADER_SAVE",
            "LEILA_PIECES_WHOLE_MB",
            "LEILA_PLANE_AREA",
            "LEILA_FG_SMALL_PLANE",
            "LEILA_BYTEVIEW_PLAIN",
            "LEILA_PIPELINE_BACKGROUND_THREADS",
        ] {
            assert!(!affects_blobs(OsStr::new(key)), "{key} invalidates the warm manifest");
        }
    }

    fn name(n: u8) -> [u8; 16] {
        [n; 16]
    }

    #[test]
    fn the_file_round_trips_and_reads_safely() {
        let identity = [7u8; IDENTITY];
        let entries = vec![(name(1), name(2)), (name(3), name(4)), (name(5), name(6))];
        let bytes = encode(&identity, entries.clone());
        assert_eq!(bytes.len(), HEADER + 3 * RECORD);
        let expected: Entries = entries.iter().copied().collect();
        assert_eq!(decode(&bytes, &identity), Some(expected.clone()));
        assert_eq!(bytes, encode(&identity, entries.iter().rev().copied().collect()));

        let mut torn = bytes.clone();
        torn.extend_from_slice(&[9; RECORD - 1]);
        assert_eq!(decode(&torn, &identity), Some(expected.clone()));

        assert_eq!(decode(&bytes, &[8u8; IDENTITY]), None);
        let mut magic = bytes.clone();
        magic[0] ^= 1;
        assert_eq!(decode(&magic, &identity), None);
        assert_eq!(decode(&bytes[..HEADER - 1], &identity), None);
        assert_eq!(decode(&bytes[..HEADER], &identity), Some(Entries::new()));

        let mut twice = bytes.clone();
        twice.extend_from_slice(&name(3));
        twice.extend_from_slice(&name(9));
        assert_eq!(decode(&twice, &identity).unwrap().get(&name(3)), Some(&name(9)));

        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos();
        let dir = std::env::temp_dir().join(format!("leila-manifest-test-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        write_whole(&path, &bytes).unwrap();
        write_whole(&path, &twice).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), twice);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_hex_position_rejects_noncanonical_digits() {
        for at in 0..32 {
            for digit in 0..=127u8 {
                let mut text = [b'0'; 32];
                text[at] = digit;
                let parsed = hex16(std::str::from_utf8(&text).unwrap());
                let expected = b"0123456789abcdef".iter().position(|&b| b == digit).map(|n| {
                    let mut bytes = [0; 16];
                    bytes[at / 2] = if at % 2 == 0 { (n as u8) << 4 } else { n as u8 };
                    bytes
                });
                assert_eq!(parsed, expected, "byte {digit} at {at}");
            }
        }
        assert_eq!(hex16(&"é".repeat(16)), None);
    }

    #[test]
    fn only_32_hex_digit_keys_and_names_are_kept() {
        let key = "0123456789abcdef0123456789abcdef";
        let name = "fedcba9876543210fedcba9876543210";
        assert_eq!(hex16(key).map(|b| to_hex(&b)).as_deref(), Some(key));
        let mut entries = Entries::new();
        assert!(note_into(&mut entries, key, name));
        assert!(!note_into(&mut entries, key, name), "the same entry is no change");
        for bad in [
            "",
            "abc",
            "0123456789abcdef0123456789abcde",
            "0123456789abcdef0123456789abcdef0",
            "0123456789ABCDEF0123456789abcdef",
            "0123456789abcdef0123456789abcdeg",
            "0123456789abcdef0123456789abcdé",
        ] {
            assert_eq!(hex16(bad), None, "{bad:?}");
            assert!(!note_into(&mut entries, bad, name));
            assert!(!note_into(&mut entries, key, bad));
        }
        assert_eq!(entries.len(), 1);
        assert_eq!(entries.get(&hex16(key).unwrap()).map(to_hex).as_deref(), Some(name));
    }

    #[test]
    fn a_name_of_this_runs_own_is_never_kept_and_drops_the_entry() {
        let key = "0123456789abcdef0123456789abcdef";
        let name = "fedcba9876543210fedcba9876543210";
        let later = "00112233445566778899aabbccddeeff";
        let mut entries = Entries::new();
        assert!(!described_into(&mut entries, key, Some(name), true), "nothing to drop");
        assert!(entries.is_empty());
        assert!(described_into(&mut entries, key, Some(name), false));
        assert!(!described_into(&mut entries, key, None, false), "no name leaves the entry");
        assert_eq!(entries.get(&hex16(key).unwrap()).map(to_hex).as_deref(), Some(name));
        assert!(described_into(&mut entries, key, Some(later), true));
        assert!(entries.is_empty());
        assert!(!described_into(&mut entries, key, None, true));
        assert!(!described_into(&mut entries, "not a key", Some(name), true));
    }

    #[test]
    fn the_decision_passes_over_only_a_listed_blob_only_pipeline_on_disk() {
        for mode in [Mode::Off, Mode::On, Mode::Verify] {
            for warming in [false, true] {
                for listed in [false, true] {
                    for on_disk in [false, true] {
                        let expected = match (mode, warming && listed && on_disk) {
                            (Mode::On, true) => Warm::Skip,
                            (Mode::Verify, true) => Warm::Verify,
                            _ => Warm::Normal,
                        };
                        assert_eq!(
                            warm_decision(mode, warming, listed, on_disk),
                            expected,
                            "{mode:?} warming={warming} listed={listed} on_disk={on_disk}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_switch_reads_off_verify_and_on() {
        let mode = |value: Option<&str>| parse_mode(value.map(OsStr::new));
        for off in ["0", "off", "OFF", " false ", "no", "No", "0\r"] {
            assert_eq!(mode(Some(off)), Mode::Off, "{off:?}");
        }
        assert_eq!(mode(Some("verify")), Mode::Verify);
        assert_eq!(mode(Some(" Verify")), Mode::Verify);
        for on in [None, Some("1"), Some(""), Some(" "), Some("on"), Some("TRUE"), Some("yes")] {
            assert_eq!(mode(on), Mode::On, "{on:?}");
        }
        for bogus in ["2", "disabled", "verify-all", "\"0\""] {
            assert_eq!(mode(Some(bogus)), Mode::On, "{bogus:?}");
        }
    }

    #[test]
    fn contains_batch_respects_mode_and_entries() {
        let mut entries = Entries::new();
        let k1 = to_hex(&name(1));
        let k2 = to_hex(&name(2));
        assert!(note_into(&mut entries, &k1, &to_hex(&name(0xaa))));
        let keys = [k1.as_str(), k2.as_str(), "bad-key"];
        let mut out = [true; 3];
        contains_batch_in(Mode::On, &entries, &keys, &mut out);
        assert_eq!(out, [true, false, false]);
        contains_batch_in(Mode::Verify, &entries, &keys, &mut out);
        assert_eq!(out, [false, false, false]);
        contains_batch_in(Mode::Off, &entries, &keys, &mut out);
        assert_eq!(out, [false, false, false]);
        contains_batch(&[], &mut []);
    }

    #[ignore = "benchmark"]
    #[test]
    fn manifest_contains_batch_benchmark() {
        use std::sync::Mutex;
        use std::time::Instant;

        const ENTRIES: usize = 8_000;
        const BATCH: usize = 512;
        const ROUNDS: usize = 200;

        let mut entries = Entries::new();
        for i in 0..ENTRIES {
            let mut key_bytes = [0u8; 16];
            key_bytes[..8].copy_from_slice(&(i as u64).to_le_bytes());
            entries.insert(key_bytes, name(0xaa));
        }
        let query_keys: Vec<String> = (0..BATCH)
            .map(|i| {
                let mut key_bytes = [0u8; 16];
                key_bytes[..8].copy_from_slice(&((i * 13) as u64).to_le_bytes());
                to_hex(&key_bytes)
            })
            .collect();
        let query_refs: Vec<&str> = query_keys.iter().map(String::as_str).collect();
        let locked = Mutex::new(entries);

        let t_per_key = Instant::now();
        let mut hits_per_key = 0usize;
        for _ in 0..ROUNDS {
            for &k in &query_refs {
                let guard = locked.lock().unwrap();
                if hex16(k).is_some_and(|h| guard.contains_key(&h)) {
                    hits_per_key += 1;
                }
            }
        }
        let per_key_ms = t_per_key.elapsed().as_secs_f64() * 1000.0;

        let t_batch = Instant::now();
        let mut out = vec![false; query_refs.len()];
        let mut hits_batch = 0usize;
        for _ in 0..ROUNDS {
            let guard = locked.lock().unwrap();
            contains_batch_in(Mode::On, &guard, &query_refs, &mut out);
            hits_batch += out.iter().filter(|&&b| b).count();
        }
        let batch_ms = t_batch.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(hits_per_key, hits_batch);

        println!(
            "BENCH_PR_C_MANIFEST queries={} per_key_lock_ms={per_key_ms:.2} batched_lock_ms={batch_ms:.2} speedup={:.2}x",
            BATCH * ROUNDS,
            per_key_ms / batch_ms.max(0.001),
        );
    }
}
