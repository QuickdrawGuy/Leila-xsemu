#[cfg(windows)]
mod ahead;
#[cfg(windows)]
mod alias_rt;
#[cfg(all(windows, feature = "diagnostics"))]
mod backing;
#[cfg(windows)]
mod barstat;
mod ambient;
mod bench;
#[cfg(windows)]
mod mirror;
#[cfg(all(windows, feature = "diagnostics"))]
mod capture;
#[cfg(windows)]
mod cardmeter;
#[cfg(windows)]
mod clobber;
#[cfg(windows)]
mod chain;
#[cfg(windows)]
pub mod screenshot;
#[cfg(windows)]
mod compose;
pub mod console;
#[cfg(all(windows, feature = "diagnostics"))]
mod copystat;

#[cfg(not(all(windows, feature = "diagnostics")))]
#[global_allocator]
static HEAP: mimalloc::MiMalloc = mimalloc::MiMalloc;
#[cfg(all(windows, feature = "diagnostics"))]
mod memprobe;
#[cfg(all(windows, feature = "diagnostics"))]
mod faultbook;
#[cfg(windows)]
mod cores;
pub mod descriptor;
pub mod device;
#[cfg(windows)]
mod draw;
#[cfg(windows)]
pub mod dxr;
pub mod dxgi;
#[cfg(windows)]
mod external;
#[cfg(windows)]
mod fileback;
#[cfg(windows)]
pub fn cpu_mirror_files(folder: std::path::PathBuf) -> std::io::Result<()> {
    shadow::cpu_mirror_files(folder)
}
pub mod fence;
pub mod frame;
#[cfg(all(windows, feature = "diagnostics"))]
mod book;
#[cfg(windows)]
mod gpudetile;
#[cfg(windows)]
mod heap_marks;
#[cfg(windows)]
pub mod heap_hooks;
#[cfg(windows)]
mod host;
#[cfg(windows)]
pub use host::{settings_pad_capture, settings_pad_key};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsPadMode {
    Off,
    MenuOnly,
    StickShortcut,
}

#[cfg(windows)]
pub fn settings_pad_mode() -> SettingsPadMode {
    static MODE: std::sync::OnceLock<SettingsPadMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LEILA_MENU_PAD").as_deref() {
        Ok("menu") => SettingsPadMode::MenuOnly,
        Ok("1") => SettingsPadMode::StickShortcut,
        _ => SettingsPadMode::Off,
    })
}
pub static SETTINGS_MENU_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub static LEILA_MENU_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn menu_open() -> bool {
    SETTINGS_MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed) || LEILA_MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed)
}
pub use host::aurora::install_font as install_leila_font;
#[cfg(windows)]
pub use host::music::set_game_dir as set_leila_music_dir;
#[cfg(windows)]
pub use host::leila::{Actions as LeilaActions, Ask as LeilaAsk, Status as LeilaStatus, provide as provide_leila_actions};

static KEY_STICK_MENU_BITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

const KEY_STICK_MENU_DEFAULT: f32 = 0.5;

fn parse_key_stick_menu(v: Option<&str>) -> f32 {
    v.and_then(|s| s.trim().parse::<f32>().ok()).filter(|f| f.is_finite()).map_or(KEY_STICK_MENU_DEFAULT, |f| f.clamp(0.1, 1.0))
}

pub fn key_stick_menu() -> f32 {
    use std::sync::atomic::Ordering::Relaxed;
    let bits = KEY_STICK_MENU_BITS.load(Relaxed);
    if bits != 0 {
        return f32::from_bits(bits);
    }
    let f = parse_key_stick_menu(std::env::var("LEILA_KEY_STICK_MENU").ok().as_deref());
    KEY_STICK_MENU_BITS.store(f.to_bits(), Relaxed);
    f
}

pub fn set_key_stick_menu(value: &str) {
    let f = parse_key_stick_menu(Some(value));
    KEY_STICK_MENU_BITS.store(f.to_bits(), std::sync::atomic::Ordering::Relaxed);
}
pub static MNK_BINDINGS_CHANGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub static SETTINGS_MENU_WHEEL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

pub fn push_settings_menu_wheel(delta: i16) {
    if SETTINGS_MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed) {
        SETTINGS_MENU_WHEEL.fetch_add(i32::from(delta), std::sync::atomic::Ordering::Relaxed);
    }
}

pub fn take_settings_menu_wheel_notches() -> i32 {
    const WHEEL_DELTA: i32 = 120;
    let mut cur = SETTINGS_MENU_WHEEL.load(std::sync::atomic::Ordering::Relaxed);
    loop {
        let notches = cur / WHEEL_DELTA;
        if notches == 0 {
            return 0;
        }
        let rem = cur % WHEEL_DELTA;
        match SETTINGS_MENU_WHEEL.compare_exchange_weak(
            cur,
            rem,
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        ) {
            Ok(_) => return notches,
            Err(actual) => cur = actual,
        }
    }
}
#[cfg(windows)]
pub mod hwrt;
#[cfg(windows)]
mod indirect;
#[cfg(windows)]
mod hlsl;
mod mesh_rest;
#[cfg(windows)]
mod inplace;
pub(crate) mod gpu_owned;
pub(crate) mod pagemap;
pub(crate) mod cardledger;
#[cfg(windows)]
mod pack;
#[cfg(windows)]
mod port;

#[cfg(windows)]
pub fn port_constants_on() -> bool {
    port::on()
}
#[cfg(windows)]
mod port_cbv;
#[cfg(windows)]
mod heap_twin;
#[cfg(windows)]
mod marks;

#[cfg(windows)]
pub fn heap_twin_layout(total: usize, prefix: usize, kind: u32) {
    heap_twin::set_layout(heap_twin::Layout { total, prefix, kind });
}

#[cfg(windows)]
pub fn heap_twin_wanted() -> Option<(u32, usize)> {
    heap_twin::wanted().map(|l| (l.kind, l.total))
}

#[cfg(windows)]
pub fn title_heap_private(at: usize, len: usize) {
    heap_twin::heap_private(at, len);
}

#[cfg(windows)]
pub fn cbv_align_level() -> u32 {
    heap_twin::cbv_align_level()
}
#[cfg(windows)]
mod land;
pub mod list;
pub mod object;
pub mod pipeline;
#[cfg(windows)]
mod picked;
#[cfg(windows)]
mod pool;
#[cfg(all(windows, feature = "diagnostics"))]
mod popwatch;
#[cfg(windows)]
pub mod procmem;
#[cfg(windows)]
mod primitive;
pub mod query;
pub mod queue;
#[cfg(windows)]
pub mod remote;
#[cfg(all(windows, any(feature = "diagnostics", feature = "record")))]
pub mod replay;
#[cfg(windows)]
mod residency;
#[cfg(windows)]
mod ramtrim;
mod fetchmem;
mod memguard;
mod compilemem;
pub mod resource;
pub mod save_share;
pub mod root;
#[cfg(windows)]
mod safecopy;
#[cfg(windows)]
mod sampler;
#[cfg(windows)]
mod sampled;
#[cfg(windows)]
pub mod shader_cache;
#[cfg(windows)]
mod memory;
#[cfg(windows)]
pub mod memcalls;
#[cfg(windows)]
mod pairmiss;
#[cfg(windows)]
pub mod stream_retire;
#[cfg(windows)]
mod shadow;
#[cfg(windows)]
mod tiles;
#[cfg(windows)]
mod pagebuf;
#[cfg(windows)]
mod hotpages;
#[cfg(windows)]
mod winreads;
pub mod signature;
#[cfg(windows)]
pub mod start_notice;
#[cfg(windows)]
pub mod streamline;
pub mod title_window;
#[cfg(windows)]
pub mod upscale_fallback;
#[cfg(windows)]
mod sharpen;
mod stall;
mod switch;
mod hot;
#[cfg(all(windows, any(feature = "diagnostics", feature = "ab")))]
mod ab;

#[cfg(all(windows, any(feature = "diagnostics", feature = "ab")))]
pub fn ab_pick(switch: &str) -> Option<bool> {
    ab::pick(switch)
}

#[cfg(all(windows, any(feature = "diagnostics", feature = "ab")))]
pub fn ab_on_change(hook: fn(&str, bool)) {
    ab::on_change(hook);
}
#[cfg(windows)]
mod tdr;
#[cfg(windows)]
mod texture;
pub mod timeline;
#[cfg(windows)]
pub mod titlewrite;
#[cfg(windows)]
mod upload;
#[cfg(all(windows, feature = "diagnostics"))]
mod facewatch;
#[cfg(windows)]
mod watch;
mod askcost;
#[cfg(windows)]
mod askfast;
#[cfg(windows)]
mod askline;
#[cfg(windows)]
mod texback;
#[cfg(windows)]
mod readwatch;
#[cfg(windows)]
mod root_args;

#[cfg(windows)]
pub use host::on_failure;
#[cfg(windows)]
pub use host::hdr_display_info;
#[cfg(not(windows))]
pub fn hdr_display_info() -> Option<[f32; 3]> {
    None
}
pub use host::log_defrag_counters;

#[cfg(windows)]
pub use host::trim_spare_chunks;
#[cfg(windows)]
pub use upload::reserve_space as reserve_upload_space;

#[cfg(all(windows, any(feature = "diagnostics", feature = "ab")))]
pub fn switched(switch: &str) -> Option<bool> {
    ab::pick(switch)
}

#[cfg(all(windows, feature = "diagnostics"))]
pub fn frame_phase() -> u32 {
    copystat::phase()
}

#[cfg(windows)]
pub fn place_process() {
    cores::place_process();
}

#[cfg(windows)]
pub fn keep_off_the_frames_cores(what: &str) {
    cores::keep_off_the_frames_cores(what);
}

pub fn off_the_frames_cores() -> usize {
    #[cfg(windows)]
    {
        cores::off_the_frames_cores()
    }
    #[cfg(not(windows))]
    {
        std::thread::available_parallelism().map_or(4, |n| n.get())
    }
}

pub fn frames_begun() -> u64 {
    frame::current()
}

pub fn world_since() -> Option<std::time::Instant> {
    WORLD_SINCE.get().copied()
}

static WORLD_SINCE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

#[cfg(windows)]
pub(crate) fn world_frame(drawn: u64) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let before = LAST.swap(drawn, Relaxed);
    crate::frame::frame_drew(drawn.saturating_sub(before));
    if WORLD_SINCE.get().is_none() && world_reached(before, drawn) && WORLD_SINCE.set(std::time::Instant::now()).is_ok() {
        tracing::info!(frames = frames_begun(), "the world: the first frame of 500 draws or more");
    }
}

fn world_reached(before: u64, drawn: u64) -> bool {
    drawn.saturating_sub(before) >= 500
}

#[cfg(windows)]
pub use inplace::{title_memory_freeing, title_memory_section, title_memory_section_committed, title_memory_section_gone, title_memory_view};
#[cfg(windows)]
pub use shadow::{
    title_memory_gpu_readonly, title_memory_gpu_writable, title_memory_protection, title_memory_write_combined,
};
#[cfg(windows)]
pub use watch::{
    SoftViews, kernel_writing, soft_view_guards, title_memory_allocated, title_memory_card_owned, title_memory_freed, title_memory_made_real,
    title_memory_by_range, title_memory_notes_gathered, title_memory_reading, title_memory_reading_of, title_memory_reading_of_now,
    title_memory_remapped, title_memory_remapping, title_memory_remapping_of, title_memory_splitting, title_memory_unmapping,
    title_memory_written, title_placeholder_reserved, use_lazy_views, use_soft_views,
    stream_written as stream_memory_written, writing as kernel_will_write, Remapping,
};

#[doc(hidden)]
pub use watch::set_range_lock;

#[cfg(test)]
mod world_tests {
    #[test]
    fn a_frame_of_500_draws_is_the_world() {
        assert!(!super::world_reached(0, 499));
        assert!(super::world_reached(0, 500));
        assert!(super::world_reached(10_000, 10_600));
        assert!(!super::world_reached(10_000, 20));
    }
}

#[cfg(test)]
mod key_stick_menu_tests {
    use super::parse_key_stick_menu;

    #[test]
    fn unset_or_invalid_is_half_a_push() {
        assert_eq!(parse_key_stick_menu(None), 0.5);
        assert_eq!(parse_key_stick_menu(Some("")), 0.5);
        assert_eq!(parse_key_stick_menu(Some("fast")), 0.5);
        assert_eq!(parse_key_stick_menu(Some("NaN")), 0.5);
    }

    #[test]
    fn set_values_are_kept_within_bounds() {
        assert_eq!(parse_key_stick_menu(Some("1")), 1.0);
        assert_eq!(parse_key_stick_menu(Some(" 0.25 ")), 0.25);
        assert_eq!(parse_key_stick_menu(Some("0")), 0.1);
        assert_eq!(parse_key_stick_menu(Some("7")), 1.0);
    }
}
