use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

const GAME: &str = "game_scarlett_master.exe";

const FETCH: &str = include_str!("../../../scripts/get-nvidia-sdks.ps1");

const FETCH_FSR: &str = include_str!("../../../scripts/get-amd-fsr.ps1");

const FETCH_D3D12: &str = include_str!("../../../scripts/get-d3d12.ps1");

const FSR_FILES: [&str; 2] = ["amd_fidelityfx_loader_dx12.dll", "amd_fidelityfx_framegeneration_dx12.dll"];

const SETTINGS: &[(&str, &str)] = &[
    ("LEILA_THIN", "1"),
    ("LEILA_JOIN_PARTS", "8"),
    ("LEILA_RELAY", "2"),
    ("LEILA_RELAY_COPY", "1"),
    ("LEILA_WIDE_BACK", "1"),
    ("LEILA_CARD_REHASH_RUNS", "1"),
    ("LEILA_JOIN_COPIES", "1"),
    ("LEILA_CARD_STEPS", "2"),
    ("LEILA_CARD_BUFFERS_MIN_KB", "64"),
    ("LEILA_INDIRECT_WINDOW", "1"),
    ("LEILA_INDIRECT_BATCH", "2"),
    ("LEILA_UPLOAD_AHEAD", "1"),
    ("LEILA_SHOW_AFTER", "1"),
    ("LEILA_KEEP_SHOWN", "2"),
    ("LEILA_TEX_PARK", "1"),
    ("LEILA_PAGE_BUFFERS", "3"),
    ("LEILA_ASK_JOIN_COST", "1"),
    ("LEILA_MAP_THREADS", "1"),
    ("LEILA_TEXSPK_PASS_MS", "8"),
    ("LEILA_PASSES_HOT", "1"),
    ("LEILA_HELPER_PRIORITY", "1"),
    ("LEILA_TITLE_PRIORITY_MAX", "0"),
    ("LEILA_WC_NO_BACK", "1"),
    ("LEILA_WC_NO_BACK_MIN_KB", "1024"),
    ("LEILA_SOFT_VIEWS", "copies"),
    ("LEILA_TEXTURE_POOL", "1"),
    ("LEILA_RIPE_BLOCKS", "0"),
    ("LEILA_TEXTURE_NO_WAIT", "1"),
    ("LEILA_TEXTURE_CATCHUP", "1"),
    ("LEILA_TEXTURE_STAGE_MS", "24"),
    ("LEILA_LEVELS_ON_DEMAND", "0"),
    ("LEILA_PRELUDE_UPLOADS", "1"),
    ("LEILA_SHOW_NEW_LATER", "1"),
    ("LEILA_POOL_SMALL", "0"),
    ("LEILA_TABLED_REREAD", "1"),
    ("LEILA_QUEUE_HOST_TEXTURES", "0"),
    ("LEILA_HEAP_SYNC_FIRST", "1"),
    ("LEILA_SYNC_IN_PLACE", "1"),
    ("LEILA_SPANS_QUICK", "1"),
    ("LEILA_SYNC_FINE", "1"),
    ("LEILA_HEAP_SYNC_AT_SUBMIT", "1"),
    ("LEILA_AMBIENT", "0.8"),
    ("LEILA_AMBIENT_AIR", "1"),
    ("LEILA_AMBIENT_ALPHA", "4"),
    ("LEILA_BVH_MISS", "1"),
    ("LEILA_NAN_SCRUB", "1"),
    ("LEILA_EARLY_DEPTH", "1"),
    ("LEILA_LEAVE_OUT", "02384a60fda6f2d0,731a39171b568298"),
    ("LEILA_PIPELINE_BOOK", "1"),
    ("LEILA_SLOT_EVICT", "1"),
    ("LEILA_SAMPLED_MARKS", "0"),
    ("LEILA_SAMPLED_EVICT", "0"),
    ("LEILA_ALLOCATOR_TRIM", "1"),
    ("LEILA_BUDGET_PACK", "1"),
    ("LEILA_CARD_ALL", "1"),
    ("LEILA_WAIT_SHARE", "1"),
    ("LEILA_QUIET_WAITS", "1"),
    ("LEILA_TEXTURE_SOFT_MB", "3000"),
    ("LEILA_LAZY_COMPARE_MB", "64"),
    ("LEILA_LAZY_NARROW", "1"),
    ("LEILA_TABLE_SAME", "1"),
    ("LEILA_CARD_CPU_FILE", "1"),
    ("LEILA_HEAP_TWIN", "1"),
    ("LEILA_CBV_ALIGN", "1"),
    ("LEILA_WRITE_SITES", "auto"),
    ("LEILA_TITLE_AFFINITY", "free"),
    ("LEILA_NONCOHERENT_NO_BACK", "1"),
    ("LEILA_EXACT64", "71883e40620a567a+7168dd781ca7efb9"),
    ("LEILA_DLSS_WINDOW_HOLD", "1"),
];

const LOW_RAM_GB: u64 = 20;

#[cfg(windows)]
fn pc_ram_gb() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then(|| status.ullTotalPhys.div_ceil(1 << 30))
}

#[cfg(not(windows))]
fn pc_ram_gb() -> Option<u64> {
    None
}

#[cfg(windows)]
pub(crate) fn linux_tmpfs_mirrors() -> Option<std::path::PathBuf> {
    if std::env::var("LEILA_MIRRORS_TMPFS").as_deref() == Ok("0") || !crate::on_wine() {
        return None;
    }
    let shm = std::path::Path::new(r"Z:\dev\shm");
    let room_gb = free_gb(shm)?;
    if !pc_ram_gb().is_some_and(|gb| gb > LOW_RAM_GB) || room_gb < TMPFS_ROOM_GB {
        return None;
    }
    let folder = shm.join("leila-cpu-mirrors");
    std::fs::create_dir_all(&folder).ok()?;
    for entry in std::fs::read_dir(&folder).ok()?.flatten() {
        let _ = std::fs::remove_file(entry.path());
    }
    println!("cpu mirrors    on tmpfs (/dev/shm, {room_gb} GB free): no disk file system locks (LEILA_MIRRORS_TMPFS=0 for the cache folder)");
    Some(folder)
}

#[cfg(not(windows))]
pub(crate) fn linux_tmpfs_mirrors() -> Option<std::path::PathBuf> {
    None
}

const TMPFS_ROOM_GB: u64 = 8;

#[cfg(windows)]
fn free_gb(path: &std::path::Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    if !path.is_dir() {
        return None;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    (unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) } != 0).then_some(free >> 30)
}

const KEPT: &[&str] = &[
    "LEILA_HOME",
    "LEILA_HOME_PICKED",
    "LEILA_CACHE_DIR_PICKED",
    "LEILA_KEEP_OLD_SHADERS",
    "LEILA_ADAPTER",
    "LEILA_CONFIG",
    "LEILA_GAME_DIR",
    "LEILA_CACHE_DIR",
    "LEILA_DATA_DIR",
    "LEILA_STREAMLINE_DIR",
    "LEILA_FIDELITYFX_DIR",
    "LEILA_LOG",
    "LEILA_ALLOW_MODDED",
    "LEILA_MENU_PAD",
    "LEILA_NATIVE_MOUSE",
    "LEILA_MOUSE_SENS",
    "LEILA_MOUSE_INVERT_Y",
    "LEILA_WHEEL_SENS",
    "LEILA_WHEEL_SCROLL_INVERT",
    "LEILA_MAP_DRAG_SENS",
    "LEILA_MAP_DRAG_INVERT",
    "LEILA_MENU_MOUSE",
    "LEILA_VEHICLE_AUTO_CENTER",
    "LEILA_PROMPTS",
    "LEILA_VIEW_START_REMAINDER",
];

fn stale_switch(name: &str) -> bool {
    name.get(.."LEILA_".len()).is_some_and(|p| p.eq_ignore_ascii_case("LEILA_")) && !KEPT.iter().any(|kept| name.eq_ignore_ascii_case(kept))
}

const FG_TYPES: [&str; 4] = ["auto", "dlss", "fsr", "fsr4"];
const NO_DLSS_NOTE: &str = "LEILA_MENU_NO_DLSS_NOTE";
const MNK_BINDINGS: &str = include_str!("../../../bindings.ini");

fn default_bindings(file: &Path) -> std::io::Result<()> {
    match std::fs::OpenOptions::new().write(true).create_new(true).open(file) {
        Ok(mut new) => new.write_all(MNK_BINDINGS.as_bytes()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

const RESOLUTIONS: [&str; 3] = ["1440", "1080to1440", "4k"];
const DLSS_MODES: [&str; 6] = ["off", "dlaa", "quality", "balanced", "performance", "ultraperformance"];
const S_SIZES: [(&str, &str); 4] = [("720", "quality"), ("626", "balanced"), ("540", "performance"), ("360", "ultraperformance")];

#[derive(clap::Args, Clone, Debug)]
pub(crate) struct Play {
    exe: Option<PathBuf>,
    #[arg(long)]
    series_s: bool,
    #[arg(long, default_value = "1440", value_parser = RESOLUTIONS)]
    res: String,
    #[arg(long, default_value = "quality", value_parser = DLSS_MODES)]
    dlss: String,
    #[arg(long, value_parser = clap::value_parser!(u32).range(2..=6))]
    framegen: Option<u32>,
    #[arg(long)]
    framegen_ready: bool,
    #[arg(long)]
    no_framegen_ready: bool,
    #[arg(long, default_value = "auto", value_parser = FG_TYPES)]
    fg_type: String,
    #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u32).range(1..=1000))]
    fps: u32,
    #[arg(long = "set", value_name = "NAME=VALUE")]
    more: Vec<String>,
    #[arg(long)]
    pub(crate) preload: bool,
}

pub(crate) fn print_defaults() {
    for (name, value) in SETTINGS {
        println!("{name}={value}");
    }
}

pub(crate) fn explain_preload() {
    println!();
    println!("Preloading shaders: every shader of the title is translated, then the pipelines the game");
    println!("made in earlier runs are built, and those it needs while loading are stored where it loads");
    println!("them from at the start, so it does not stop to make them while you play.");
    println!("This takes a while, and possibly a long time, depending on your hardware (CPU above all).");
    println!("What is done is kept: stopped (close this window), the next preload goes on from there.");
    println!("A later update of this build, or a new graphics driver, may need a new preload.");
    println!();
}

const SHADER_FOLDERS: [&str; 2] = ["shaders", "pipelines"];

pub(crate) fn clear_shaders() -> Result<()> {
    let cfg = leila_core::Config::load()?;
    println!("Clearing the shader cache in {} ...", cfg.cache_dir.display());
    let freed = clear_shaders_in(&cfg.cache_dir)
        .with_context(|| format!("clearing the shader cache in {} (is the game still running?)", cfg.cache_dir.display()))?;
    println!("Shader cache cleared: {:.0} MB freed. Shaders are made again as you play, or all at once with a preload.", freed as f64 / 1e6);
    Ok(())
}

const TRANSLATOR_MARK: &str = "translator.txt";

pub(crate) fn clear_stale_shaders(named_cache: bool) {
    if named_cache || std::env::var_os("LEILA_KEEP_OLD_SHADERS").is_some_and(|v| v == "1") {
        return;
    }
    let Some(id) = leila_hle::modules::d3d12x::shader_translator_id() else { return };
    let Ok(cfg) = leila_core::Config::load() else { return };
    match clear_stale_in(&cfg.cache_dir, &id) {
        Ok(Some(freed)) => println!(
            "This update translates shaders differently: the old shader cache ({:.0} MB) was deleted; shaders are made again.",
            freed as f64 / 1e6
        ),
        Ok(None) => {}
        Err(e) => println!("The old shader cache was not deleted: {e}. Starting the game."),
    }
}

fn clear_stale_in(cache: &Path, id: &str) -> std::io::Result<Option<u64>> {
    let mark = cache.join(TRANSLATOR_MARK);
    let old = match std::fs::read(&mark) {
        Ok(bytes) => String::from_utf8(bytes).ok(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if old.as_deref().map(str::trim) == Some(id) {
        return Ok(None);
    }
    let freed = clear_stale_artifacts_in(cache)?;
    std::fs::create_dir_all(cache)?;
    std::fs::write(&mark, id)?;
    Ok(freed)
}

fn is_stale_pipeline_entry(name: &str) -> bool {
    name == "adapters"
        || name == "warm-done.txt"
        || name == "warm-bad.txt"
        || name.starts_with("host-pipelines.")
}

fn clear_stale_artifacts_in(cache: &Path) -> std::io::Result<Option<u64>> {
    let mut removed = false;
    let mut freed = 0u64;
    let shaders = cache.join("shaders");
    if shaders.is_dir() {
        freed += dir_size(&shaders);
        std::fs::remove_dir_all(&shaders)?;
        removed = true;
    }
    let pipelines = cache.join("pipelines");
    if pipelines.is_dir() {
        for entry in std::fs::read_dir(&pipelines)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !is_stale_pipeline_entry(name) {
                continue;
            }
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                freed += dir_size(&path);
                std::fs::remove_dir_all(&path)?;
            } else {
                freed += entry.metadata().map_or(0, |m| m.len());
                std::fs::remove_file(&path)?;
            }
            removed = true;
        }
    }
    Ok(removed.then_some(freed))
}

fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

fn clear_shaders_in(cache: &Path) -> std::io::Result<u64> {
    let mut freed = 0;
    for folder in SHADER_FOLDERS {
        let dir = cache.join(folder);
        if !dir.is_dir() {
            continue;
        }
        let held = dir_size(&dir);
        std::fs::remove_dir_all(&dir)?;
        freed += held;
    }
    Ok(freed)
}

pub(crate) fn preload(exe: &Path, warmup_mark: Option<&Path>) {
    let folder = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let began = std::time::Instant::now();
    let done = match std::env::current_exe().map(|program| crate::preload_ui::run(&program, &folder)) {
        Ok(crate::preload_ui::Outcome::Finished(done)) => done,
        Ok(crate::preload_ui::Outcome::PlayNow) => {
            println!(
                "The preload was stopped to play after {:.1} min; what it made is kept, and the next preload goes on from there. Starting the game.",
                began.elapsed().as_secs_f64() / 60.0
            );
            return;
        }
        Ok(crate::preload_ui::Outcome::Quit) => {
            println!("The preload was stopped; what it made is kept. Not starting the game.");
            std::process::exit(0);
        }
        Err(e) => Err(e),
    };
    finish_preload(done, warmup_mark, began.elapsed().as_secs_f64() / 60.0);
}

fn finish_preload(done: std::io::Result<std::process::ExitStatus>, warmup_mark: Option<&Path>, minutes: f64) {
    match done {
        Ok(s) if s.success() => {
            if let Some(mark) = warmup_mark {
                let written = mark.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| {
                    std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(mark)
                });
                if let Err(e) = written {
                    println!("Could not record the completed preload ({}): {e}", mark.display());
                }
            }
            println!("Shaders preloaded in {minutes:.1} min. Starting the game.");
        }
        Ok(s) => println!("The preload stopped ({s}) after {minutes:.1} min; what it did is kept. Starting the game."),
        Err(e) => println!("The preload did not start ({e}). Starting the game."),
    }
}

fn without_verbatim_prefix(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => PathBuf::from(format!(r"\\{rest}")),
        None => PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text)),
    }
}

#[cfg(windows)]
pub(crate) fn one_at_a_time() -> Result<()> {
    let restart = std::env::var_os("LEILA_MENU_PLAY").is_some() || std::env::var_os("LEILA_RELAUNCHED_FROM").is_some();
    let held = one_at_a_time_in(&home()?, restart)?;
    std::mem::forget(held);
    Ok(())
}

#[cfg(windows)]
fn one_at_a_time_in(home: &Path, restart: bool) -> Result<Option<OwnedMutex>> {
    use std::hash::{Hash, Hasher};
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    home.to_string_lossy().to_lowercase().hash(&mut hasher);
    let name: Vec<u16> = format!("Local\\leila-engine-play-{:016x}", hasher.finish()).encode_utf16().chain([0]).collect();
    let (mutex, existed) = unsafe {
        let m = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        (m, GetLastError() == ERROR_ALREADY_EXISTS)
    };
    if mutex.is_null() {
        return Ok(None);
    }
    let mutex = OwnedMutex(mutex);
    if !existed {
        return Ok(Some(mutex));
    }
    if !restart {
        anyhow::bail!(
            "the game is already running from this Leila folder ({}). Close it first; a second one would share its saves and shader cache",
            home.display()
        );
    }
    let waited = unsafe { WaitForSingleObject(mutex.0, 60_000) };
    if waited != WAIT_OBJECT_0 && waited != WAIT_ABANDONED {
        println!("The run before this restart has not ended after a minute; starting anyway.");
    }
    Ok(Some(mutex))
}

#[cfg(windows)]
struct OwnedMutex(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for OwnedMutex {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Threading::ReleaseMutex(self.0);
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn one_at_a_time() -> Result<()> {
    Ok(())
}

fn home() -> Result<PathBuf> {
    if let Some(home) = leila_core::config::home_override() {
        return Ok(home);
    }
    let base = std::env::var_os("LOCALAPPDATA").context("no %LOCALAPPDATA% to keep settings and logs in")?;
    Ok(PathBuf::from(base).join("leila-engine"))
}

pub fn pad_settings() {
    let Ok(home) = home() else { return };
    let text = std::fs::read_to_string(home.join("leila-settings.txt")).unwrap_or_default();
    for (k, v) in parse_menu(&text).into_iter().rev() {
        let pads = k.starts_with("LEILA_PAD_") || k == "LEILA_GENERIC_PADS" || k == "LEILA_DUALSENSE";
        if pads && std::env::var_os(&k).is_none() {
            unsafe { std::env::set_var(k, v) };
        }
    }
}

fn nvidia_home() -> Result<PathBuf> {
    Ok(home()?.join("nvidia-sdk"))
}

fn has_streamline(dir: &Path) -> bool {
    dir.join("sl.interposer.dll").is_file()
}

const STREAMLINE_FILES: [&str; 8] = [
    "sl.interposer.dll",
    "sl.common.dll",
    "sl.dlss.dll",
    "sl.dlss_g.dll",
    "sl.reflex.dll",
    "sl.pcl.dll",
    "nvngx_dlss.dll",
    "nvngx_dlssg.dll",
];

fn fetched_streamline(dir: &Path) -> bool {
    STREAMLINE_FILES.iter().all(|f| dir.join(f).is_file())
}

fn streamline_dir(here: &Path) -> Option<PathBuf> {
    let named = std::env::var_os("LEILA_STREAMLINE_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
    let ours = nvidia_home().ok().map(|d| d.join("Streamline").join("bin").join("x64")).filter(|d| fetched_streamline(d));
    let beside = [here.join("nvidia-sdk").join("Streamline").join("bin").join("x64"), here.to_path_buf()];
    named.into_iter().chain(ours).chain(beside).find(|d| has_streamline(d))
}

fn amd_home() -> Result<PathBuf> {
    Ok(home()?.join("amd-fidelityfx"))
}

fn has_fsr(dir: &Path) -> bool {
    FSR_FILES.iter().all(|f| dir.join(f).is_file())
}

fn fidelityfx_dir(here: &Path) -> Option<PathBuf> {
    let named = std::env::var_os("LEILA_FIDELITYFX_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
    let ours = amd_home().ok();
    let beside = [here.join("fidelityfx"), here.join("amd-sdk").join("FidelityFX").join("bin"), here.to_path_buf()];
    named.into_iter().chain(ours).chain(beside).find(|d| has_fsr(d))
}

const ULTRA: &str = "LEILA_MENU_ULTRA";
const PRESET: &str = "LEILA_MENU_PRESET";
const PRESETS: [&str; 7] = ["custom", "ultra", "low", "medium", "high", "veryhigh", "max"];
const RT: &str = "LEILA_MENU_RT";
const ULTRA_OFF: &[&str] = &[
    "LEILA_BVH_BUILDER",
    "LEILA_HW_RT",
    "LEILA_WATER_LIGHT",
    "LEILA_AMBIENT",
    "LEILA_AMBIENT_SPECULAR",
    "LEILA_AMBIENT_AIR",
    "LEILA_PAINTED_EVERY",
    "LEILA_SHADOW_LIFT",
];
const ULTRA_MEMORY: &[(&str, &str)] = &[("LEILA_VRAM_BUDGET_MB", "6144"), ("LEILA_MEMORY_CARD_MB", "1536")];
const ULTRA_LEAVE_OUT: &str = "02384a60fda6f2d0,731a39171b568298";

const SAFE_START_LEAVES_OUT: &[&str] = &[
    "LEILA_MENU_RES",
    "LEILA_MENU_S_OUT",
    "LEILA_MENU_RT",
    "LEILA_MENU_PRESET",
    "LEILA_MENU_ULTRA",
    "LEILA_MENU_FRAMEGEN",
    "LEILA_HW_RT",
    "LEILA_BVH_BUILDER",
    "LEILA_PAINTED_EVERY",
    "LEILA_VRAM_BUDGET_MB",
    "LEILA_TEXTURE_QUALITY",
    "LEILA_FULLSCREEN",
    "LEILA_HDR",
];

fn safe_start() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
        (unsafe { GetAsyncKeyState(i32::from(VK_SHIFT)) } as u16 & 0x8000) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

const SETTINGS_VERSION: u32 = 2;
const SETTINGS_VERSION_KEY: &str = "LEILA_MENU_SETTINGS_VERSION";
fn players_own(key: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "LEILA_MENU_",
        "LEILA_PANEL",
        "LEILA_MNK",
        "LEILA_MOUSE_",
        "LEILA_WHEEL_",
        "LEILA_MAP_DRAG_",
        "LEILA_PAD_",
    ];
    const NAMES: &[&str] = &[
        "LEILA_ADAPTER",
        "LEILA_ADVISOR",
        "LEILA_FPS_LINE",
        "LEILA_HUD_SIDE",
        "LEILA_FULLSCREEN",
        "LEILA_CONTROLS",
        "LEILA_NATIVE_MOUSE",
        "LEILA_VEHICLE_AUTO_CENTER",
        "LEILA_IME_ENGLISH",
        "LEILA_PROMPTS",
        "LEILA_GENERIC_PADS",
        "LEILA_DUALSENSE",
        "LEILA_DLSS_PRESET",
        "LEILA_MOVIE_GATE",
        "LEILA_MFG_UNLOCKER",
        "LEILA_FORCE_MFG_RTX40",
        "LEILA_TEXTURE_QUALITY",
        "LEILA_VRAM_BUDGET_MB",
        "LEILA_AMBIENT",
        "LEILA_AMBIENT_SPECULAR",
        "LEILA_AMBIENT_AIR",
        "LEILA_WATER_LIGHT",
        "LEILA_SHADOW_LIFT",
        "LEILA_PROBE_NEUTRAL",
        "LEILA_TEARING",
        "LEILA_SHARPEN",
        "LEILA_KEY_STICK_MENU",
        "LEILA_SHOW_CONSOLE",
    ];
    PREFIXES.iter().any(|p| key.starts_with(p)) || NAMES.contains(&key)
}

fn migrated(text: &str) -> Option<(String, Vec<String>)> {
    let key_of = |l: &str| l.split_once('=').map(|(k, _)| k.trim().to_owned());
    let version = text
        .lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| k.trim() == SETTINGS_VERSION_KEY)
        .filter_map(|(_, v)| v.trim().parse::<u32>().ok())
        .next_back()
        .unwrap_or(0);
    if version >= SETTINGS_VERSION {
        return None;
    }
    let (mut kept, mut gone) = (String::new(), Vec::new());
    for line in text.lines() {
        match key_of(line) {
            Some(k) if k == SETTINGS_VERSION_KEY => {}
            Some(k) if k.starts_with("LEILA_") && !players_own(&k) => gone.push(line.trim().to_owned()),
            _ => {
                kept.push_str(line);
                kept.push_str("\r\n");
            }
        }
    }
    kept.push_str(&format!("{SETTINGS_VERSION_KEY}={SETTINGS_VERSION}\r\n"));
    Some((kept, gone))
}

fn write_whole(file: &Path, text: &str) -> std::io::Result<()> {
    let target = if std::fs::symlink_metadata(file).is_ok_and(|e| e.is_symlink()) {
        std::fs::canonicalize(file)?
    } else {
        file.to_owned()
    };
    let dir = target.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut pending = tempfile::NamedTempFile::new_in(dir)?;
    pending.write_all(text.as_bytes())?;
    pending.as_file().sync_all()?;
    pending.persist(&target).map(|_| ()).map_err(|e| e.error)
}

fn migrate_settings(file: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(file) else { return Vec::new() };
    let Some((new, gone)) = migrated(&text) else { return Vec::new() };
    if !gone.is_empty() && !ask_reset(&gone) {
        let mut same = text.clone();
        if !same.is_empty() && !same.ends_with('\n') {
            same.push_str("\r\n");
        }
        same.push_str(&format!("{SETTINGS_VERSION_KEY}={SETTINGS_VERSION}\r\n"));
        let _ = write_whole(file, &same);
        return vec!["Settings kept as they are (the recommended defaults of this version were declined).".to_owned()];
    }
    if !gone.is_empty() {
        let backup = file.with_file_name(format!("leila-settings.txt.before-v{SETTINGS_VERSION}"));
        if !backup.exists() && std::fs::write(&backup, &text).is_err() {
            return Vec::new();
        }
    }
    if write_whole(file, &new).is_err() {
        return Vec::new();
    }
    if gone.is_empty() {
        return Vec::new();
    }
    let mut said = vec![format!(
        "Settings updated for this version: {} engine switch line(s) were removed so the tested defaults apply (your file as it was: leila-settings.txt.before-v{SETTINGS_VERSION}):",
        gone.len()
    )];
    said.extend(gone.iter().map(|l| format!("  {l}")));
    said
}

fn ask_reset(gone: &[String]) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONQUESTION, MB_SETFOREGROUND, MB_YESNO, MessageBoxW};
        let mut text = String::from(
            "This version of Leila changes how textures and video memory are handled, and its built-in engine settings are the ones tested to work best with it.\n\nYour settings file has engine switches from an earlier version, or set by hand, that would override them:\n\n",
        );
        for line in gone.iter().take(24) {
            text.push_str("    ");
            text.push_str(line);
            text.push('\n');
        }
        if gone.len() > 24 {
            text.push_str(&format!("    ... and {} more\n", gone.len() - 24));
        }
        text.push_str(
            "\nRecommended: remove these lines so the tested defaults apply. Your picture, texture quality, video memory limit, frame generation, controls and stats panel choices are kept, and your file as it was is saved as leila-settings.txt.before-v2.\n\nYes: use the recommended settings.\nNo: keep my lines as they are.\n\nYou are asked this once.",
        );
        let wide = |t: &str| t.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (text, caption) = (wide(&text), wide("Leila: recommended settings"));
        let answer = unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND) };
        answer == IDYES
    }
    #[cfg(not(windows))]
    {
        let _ = gone;
        false
    }
}

fn parse_menu(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .filter(|(k, _)| {
            k.starts_with("LEILA_") && k.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
        .collect()
}

fn settings(o: &Play, menu: &[(String, String)], streamline: Option<&Path>) -> (BTreeMap<String, String>, bool) {
    let saved = |k: &str| menu.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let preset = saved(PRESET).filter(|p| PRESETS.contains(p));
    let ultra = preset.map_or(saved(ULTRA) == Some("1"), |p| p == "ultra");
    let series_s = ultra || saved("LEILA_MENU_CONSOLE").map_or(o.series_s, |c| c == "series-s");
    let res = saved("LEILA_MENU_RES").filter(|r| RESOLUTIONS.contains(r)).unwrap_or(&o.res);
    let saved_dlss = saved("LEILA_MENU_DLSS").filter(|d| DLSS_MODES.contains(d));
    let mut dlss = saved_dlss.unwrap_or(&o.dlss);
    let s_res = (if ultra { Some("540") } else { saved("LEILA_MENU_S_RES") })
        .and_then(|r| S_SIZES.iter().find(|(h, _)| *h == r))
        .or_else(|| S_SIZES.iter().find(|(_, m)| *m == dlss))
        .map_or("720", |(h, _)| *h);
    let s_out = saved("LEILA_MENU_S_OUT").filter(|o| series_s && s_output_switches(Some(o)).is_some());
    if ultra {
        dlss = "performance";
    }
    if series_s
        && dlss != "off"
        && let Some((_, mode)) = S_SIZES.iter().find(|(h, _)| *h == s_res)
    {
        dlss = *mode;
    }
    let (mut framegen, mut times) = (o.framegen.is_some(), o.framegen.unwrap_or(2));
    if let Some(saved) = saved("LEILA_MENU_FRAMEGEN") {
        let n = saved.parse::<u32>().ok().filter(|n| (1..=6).contains(n));
        framegen = n.is_some();
        if let Some(n) = n.filter(|n| *n >= 2) {
            times = n;
        }
    }
    let fg_type = saved("LEILA_MENU_FG_TYPE").filter(|t| FG_TYPES.contains(t)).unwrap_or(&o.fg_type);
    let pc_fsr = fg_type == "fsr4";
    let fps = saved("LEILA_MENU_FPS")
        .and_then(|f| f.parse::<u32>().ok())
        .filter(|f| (1..=1000).contains(f))
        .unwrap_or(o.fps);

    let mut s: BTreeMap<String, String> = SETTINGS.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
    if !series_s {
        match res {
            "1440" => set("LEILA_NATIVE_1440P", "1"),
            "1080to1440" => set("LEILA_RENDER_1080P", "1"),
            _ => {}
        }
    }
    let (mut dlss_on, mut framegen_x) = (false, None);
    if pc_fsr {
        set("LEILA_PC_FSR", "1");
        set("LEILA_DLSS_MODE", "quality");
    }
    if !pc_fsr && dlss != "off"
        && let Some(dir) = streamline
    {
        dlss_on = true;
        set("LEILA_DLSS", "1");
        set("LEILA_DLSS_MODE", dlss);
        set("LEILA_STREAMLINE_DIR", &dir.to_string_lossy());
        for (k, v) in s_output_switches(s_out).unwrap_or_default() {
            set(k, v);
        }
        if !series_s && res == "4k" && dlss == "dlaa" {
            set("LEILA_RT_HEAP_MB", "8000");
            set("LEILA_SCENE_POOL_MB", "1600");
        }
        if framegen {
            framegen_x = Some(times);
        } else if o.framegen_ready && !o.no_framegen_ready {
            framegen_x = Some(0);
        }
        if let Some(x) = framegen_x {
            set("LEILA_FRAMEGEN", "1");
            set("LEILA_FRAMEGEN_X", &x.to_string());
            set("LEILA_TEXTURE_ROOM_PERCENT", if framegen { "80" } else { "86" });
            set("LEILA_FRAMEGEN_ROOM_RESERVE", "1");
            if framegen {
                set("LEILA_TEX_PARK_LESS_MB", "2300");
            }
        }
    }
    let wants_fg = framegen || o.framegen_ready && !o.no_framegen_ready;
    if (pc_fsr || dlss_on && dlss != "dlaa" && fg_type != "dlss") && wants_fg {
        set("LEILA_FSR_FRAMEGEN", if pc_fsr { "4" } else { "1" });
        if matches!(fg_type, "fsr" | "fsr4") {
            s.remove("LEILA_FRAMEGEN");
        }
        let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
        let x = *framegen_x.get_or_insert(if framegen { times } else { 0 });
        set("LEILA_FRAMEGEN_X", &x.to_string());
        if !s.contains_key("LEILA_TEXTURE_ROOM_PERCENT") {
            s.insert("LEILA_TEXTURE_ROOM_PERCENT".to_owned(), if framegen { "80" } else { "86" }.to_owned());
            s.insert("LEILA_FRAMEGEN_ROOM_RESERVE".to_owned(), "1".to_owned());
        }
    }
    let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
    set("LEILA_FRAME_INTERVAL_US", &(1_000_000.0 / f64::from(fps)).round().to_string());
    for (k, v) in menu.iter().filter(|(k, _)| !k.starts_with("LEILA_MENU_")) {
        if k == "LEILA_TEXTURE_ROOM_PERCENT" {
            s.remove("LEILA_FRAMEGEN_ROOM_RESERVE");
        }
        if v.is_empty() {
            s.remove(k);
        } else {
            s.insert(k.clone(), v.clone());
        }
    }
    if let Some(rt) = saved(RT).filter(|r| ["off", "software", "hardware"].contains(r)) {
        s.remove("LEILA_BVH_BUILDER");
        s.remove("LEILA_HW_RT");
        match rt {
            "software" => drop(s.insert("LEILA_BVH_BUILDER".to_owned(), "1".to_owned())),
            "hardware" => drop(s.insert("LEILA_HW_RT".to_owned(), "1".to_owned())),
            _ => {}
        }
    }
    let more: Vec<String> = o.more.iter().map(|m| leila_core::renamed::new_names(m)).collect();
    for (k, v) in more.iter().filter_map(|m| m.split_once('=')) {
        if k.trim() == "LEILA_TEXTURE_ROOM_PERCENT" {
            s.remove("LEILA_FRAMEGEN_ROOM_RESERVE");
        }
        s.insert(k.trim().to_owned(), v.trim().to_owned());
    }
    if ultra {
        for k in ULTRA_OFF {
            s.remove(*k);
        }
        s.insert("LEILA_LEAVE_OUT".to_owned(), ULTRA_LEAVE_OUT.to_owned());
        for (k, v) in ULTRA_MEMORY {
            if *k == "LEILA_VRAM_BUDGET_MB" && saved(k) == Some("") {
                continue;
            }
            s.entry((*k).to_owned()).or_insert_with(|| (*v).to_owned());
        }
    }
    let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
    set(ULTRA, if ultra { "1" } else { "0" });
    set(PRESET, if ultra { "ultra" } else { preset.unwrap_or("custom") });
    let rt = if s.get("LEILA_HW_RT").is_some_and(|v| v == "1") {
        "hardware"
    } else if s.get("LEILA_BVH_BUILDER").is_some_and(|v| v == "1") {
        "software"
    } else {
        "off"
    };
    s.insert(RT.to_owned(), rt.to_owned());
    let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
    set("LEILA_MENU_CONSOLE", if series_s { "series-s" } else { "series-x" });
    set("LEILA_MENU_RES", res);
    set("LEILA_MENU_S_RES", if dlss_on { s_res } else { "720" });
    set("LEILA_MENU_S_OUT", s_out.filter(|_| dlss_on).unwrap_or(""));
    set("LEILA_MENU_DLSS", if dlss_on { dlss } else { saved_dlss.unwrap_or("off") });
    let menu_framegen = if pc_fsr && framegen { times } else { framegen_x.unwrap_or(0) };
    set("LEILA_MENU_FRAMEGEN", &menu_framegen.to_string());
    set("LEILA_MENU_FG_TYPE", fg_type);
    set("LEILA_MENU_FPS", &fps.to_string());
    if !dlss_on {
        let mut off = Vec::new();
        if !pc_fsr && fg_type != "dlss" && (framegen || o.framegen_ready && !o.no_framegen_ready) {
            off.push("FRAME GEN OFF: DLSS IS OFF (FSR 3 NEEDS DLSS'S UPSCALING)");
        }
        if series_s && s_res != "720" {
            off.push("SERIES S PICTURE SET BACK TO 1280X720: OTHER SIZES NEED DLSS");
        }
        if series_s && s_out.is_some() {
            off.push("SERIES S PICTURE SIZE SET BACK TO 1920X1080: LARGER NEEDS DLSS");
        }
        if !off.is_empty() {
            set(NO_DLSS_NOTE, &off.join("\n"));
        }
    }
    (s, series_s)
}

fn s_output_switches(saved: Option<&str>) -> Option<&'static [(&'static str, &'static str)]> {
    match saved? {
        "1440" => Some(&[("LEILA_NATIVE_1440P", "1")]),
        "4k" => Some(&[("LEILA_NATIVE_1440P", "1"), ("LEILA_NATIVE_SIZE", "3840x2160")]),
        _ => None,
    }
}

fn stamp(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}{month:02}{day:02}-{:02}{:02}{:02}", rest / 3600, rest % 3600 / 60, rest % 60)
}

fn log_file(logs: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(logs).with_context(|| format!("creating {}", logs.display()))?;
    let mut old: Vec<(String, PathBuf)> = std::fs::read_dir(logs)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((log_stamp(&e.file_name().to_string_lossy())?.to_owned(), e.path())))
        .collect();
    old.sort();
    for (_, gone) in old.iter().rev().skip(9) {
        let _ = std::fs::remove_file(gone);
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    Ok(logs.join(format!("{LOG_PREFIX}{}-{}.log", stamp(now), std::process::id())))
}

const LOG_PREFIX: &str = "leila-play-";

fn log_stamp(name: &str) -> Option<&str> {
    [LOG_PREFIX, "victory-nvidia-play-", "play-"].iter().find_map(|prefix| name.strip_prefix(prefix))
}

pub(crate) fn record_startup_error(error: &anyhow::Error) {
    let write = || -> Result<PathBuf> {
        let log = log_file(&home()?.join("logs"))?;
        let version = leila_hle::start_notice::BUILD;
        std::fs::write(&log, format!("# version={version}\nError preparing to play: {error:#}\n"))
            .with_context(|| format!("writing {}", log.display()))?;
        Ok(log)
    };
    match write() {
        Ok(log) => eprintln!("Log: {}", log.display()),
        Err(log_error) => eprintln!("Could not save the play log: {log_error:#}"),
    }
}

fn fetch(to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    let script = to.join("get-nvidia-sdks.ps1");
    std::fs::write(&script, FETCH).with_context(|| format!("writing {}", script.display()))?;
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-To")
        .arg(to)
        .status()
        .context("starting Windows PowerShell")?;
    let _ = std::fs::remove_file(&script);
    anyhow::ensure!(
        status.success() && fetched_streamline(&to.join("Streamline").join("bin").join("x64")),
        "NVIDIA's files did not arrive (see above); the title runs without DLSS and frame generation"
    );
    Ok(())
}

pub(crate) fn get_dlss() -> Result<()> {
    let to = nvidia_home()?;
    let _ = std::fs::remove_file(to.join("declined"));
    fetch(&to)
}

fn offer_dlss(picked: bool) {
    let Ok(to) = nvidia_home() else { return };
    if picked {
        println!("DLSS was picked in the F1 menu: fetching NVIDIA's DLSS and frame generation files from");
        println!("github.com/NVIDIA-RTX/Streamline (NVIDIA's own, under NVIDIA's licences; about 70 MB, once).");
        let _ = std::fs::remove_file(to.join("declined"));
        if let Err(e) = fetch(&to) {
            println!("{e:#}");
        }
        return;
    }
    let declined = to.join("declined");
    if declined.exists() || !std::io::stdin().is_terminal() {
        println!("No NVIDIA files: running without DLSS and frame generation (`leila get-dlss` fetches them).");
        return;
    }
    println!("NVIDIA's DLSS and frame generation files are not on this PC yet. They are NVIDIA's own,");
    println!("under NVIDIA's licences, and come from github.com/NVIDIA-RTX/Streamline (about 70 MB, once).");
    print!("Download them now? [Y/n] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    if answer.trim().to_ascii_lowercase().starts_with('n') {
        let _ = std::fs::create_dir_all(&to);
        let _ = std::fs::write(&declined, "asked once; `leila get-dlss` fetches them\r\n");
        println!("Not downloaded. `leila get-dlss` does it later; the title runs with its own upscaling.");
    } else if let Err(e) = fetch(&to) {
        println!("{e:#}");
    }
}

fn fetch_fsr(to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    let script = to.join("get-amd-fsr.ps1");
    std::fs::write(&script, FETCH_FSR).with_context(|| format!("writing {}", script.display()))?;
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-To")
        .arg(to)
        .status()
        .context("starting Windows PowerShell")?;
    let _ = std::fs::remove_file(&script);
    anyhow::ensure!(
        status.success() && has_fsr(to),
        "AMD's files did not arrive (see above); the title runs without FSR 3 frame generation"
    );
    Ok(())
}

pub(crate) fn get_fsr() -> Result<()> {
    let to = amd_home()?;
    let _ = std::fs::remove_file(to.join("declined"));
    fetch_fsr(&to)
}

fn offer_fsr(card: &str) {
    let Ok(to) = amd_home() else { return };
    let declined = to.join("declined");
    if declined.exists() || !std::io::stdin().is_terminal() {
        println!("No AMD FSR 3 files: frame generation stays off on this card (`leila get-fsr` fetches them).");
        return;
    }
    if card.is_empty() {
        println!("FSR 3 frame generation is chosen, and AMD's files for it are not on this PC yet.");
    } else {
        println!("This card ({card}) has no DLSS frame generation (it needs an RTX 40 or later), but AMD's");
        println!("FSR 3 frame generation runs on it (2x). AMD's files for it are not on this PC yet.");
    }
    println!("They are AMD's own, under AMD's licence, and come from github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK");
    println!("(about 30 MB, once).");
    print!("Download them now? [Y/n] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    if answer.trim().to_ascii_lowercase().starts_with('n') {
        let _ = std::fs::create_dir_all(&to);
        let _ = std::fs::write(&declined, "asked once; `leila get-fsr` fetches them\r\n");
        println!("Not downloaded. `leila get-fsr` does it later; the title runs without frame generation.");
    } else if let Err(e) = fetch_fsr(&to) {
        println!("{e:#}");
    }
}

const FETCH_MFG: &str = include_str!("../../../scripts/get-mfg-unlocker.ps1");

const MFG_DLL: &str = "MFGUnlocker.dll";

fn mfg_home() -> Result<PathBuf> {
    Ok(home()?.join("mfg-unlocker"))
}

fn older_rtx(name: &str) -> bool {
    leila_hle::streamline::rtx_generation(name).is_some_and(|(series, workstation)| !workstation && matches!(series, 20 | 30))
}

fn fetch_mfg(to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    let script = to.join("get-mfg-unlocker.ps1");
    std::fs::write(&script, FETCH_MFG).with_context(|| format!("writing {}", script.display()))?;
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-To")
        .arg(to)
        .status()
        .context("starting Windows PowerShell")?;
    let _ = std::fs::remove_file(&script);
    anyhow::ensure!(
        status.success() && to.join(MFG_DLL).is_file(),
        "MFG Unlocker did not arrive (see above); the game runs without it"
    );
    Ok(())
}

pub(crate) fn get_mfg() -> Result<()> {
    let to = mfg_home()?;
    let _ = std::fs::remove_file(to.join("declined"));
    fetch_mfg(&to)?;
    println!("Turn it on in the game: F1, MFG UNLOCKER, ON (or `leila play --set LEILA_MFG_UNLOCKER=1`).");
    Ok(())
}

fn offer_mfg(card: &str, menu_file: &Path) -> bool {
    let Ok(to) = mfg_home() else { return false };
    let declined = to.join("declined");
    if declined.exists() || !std::io::stdin().is_terminal() {
        return false;
    }
    println!("This card ({card}) runs DLSS, but NVIDIA's DLSS frame generation only on RTX 40 and later.");
    println!("MFG Unlocker, someone else's mod (github.com/dashdogy/MFG-Unlocker, MIT licence, about 5 MB),");
    println!("unlocks it on RTX 20 and 30 cards. NVIDIA does not support that, and it was not tested with");
    println!("this game. On, it is downloaded now and loaded by leila.exe at every start with DLSS frame");
    println!("generation on or ready; F1, MFG UNLOCKER turns it off again. Off, the game uses AMD's FSR 3");
    println!("frame generation (2x) on this card.");
    print!("Turn MFG Unlocker on? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    let _ = std::fs::create_dir_all(&to);
    if !answer.trim().to_ascii_lowercase().starts_with('y') {
        let _ = std::fs::write(&declined, "asked once; F1, MFG UNLOCKER turns it on\r\n");
        println!("Left off. F1, MFG UNLOCKER turns it on later.");
        return false;
    }
    let mut text = std::fs::read_to_string(menu_file).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push_str("\r\n");
    }
    text.push_str("LEILA_MFG_UNLOCKER=1\r\n");
    if let Err(e) = write_whole(menu_file, &text) {
        println!("Could not save the choice ({e}); on for this start only.");
    }
    true
}

fn force_mfg(s: &mut std::collections::BTreeMap<String, String>) {
    s.insert("LEILA_MFG_UNLOCKER".to_owned(), "1".to_owned());
    if s.get("LEILA_FRAMEGEN_X").is_some_and(|x| x == "2") {
        s.insert("LEILA_FRAMEGEN_X".to_owned(), "3".to_owned());
        s.insert("LEILA_MENU_FRAMEGEN".to_owned(), "3".to_owned());
    }
}

fn mfg_dll() -> Option<PathBuf> {
    let to = mfg_home().ok()?;
    let dll = to.join(MFG_DLL);
    if !dll.is_file() {
        println!("MFG UNLOCKER is on and not on this PC yet: downloading it.");
        if let Err(e) = fetch_mfg(&to) {
            println!("{e:#}");
            return None;
        }
    }
    Some(dll)
}

fn mfg_loaded(s: &BTreeMap<String, String>) -> bool {
    let on = |k: &str| s.get(k).is_some_and(|v| v.trim() == "1");
    on("LEILA_MFG_UNLOCKER") && on("LEILA_FRAMEGEN")
}

fn load_mfg_dll(dll: &Path) {
    match leila_hle::streamline::load_mfg("MFG Unlocker (F1, MFG UNLOCKER)", dll) {
        Ok(()) => println!("MFG Unlocker loaded ({}). Backspace opens its menu.", dll.display()),
        Err(code) => println!("MFG Unlocker did not load (Windows error {code}): running without it."),
    }
}

pub(crate) fn load_mfg() {
    let Some(dll) = std::env::var_os("LEILA_MFG_UNLOCKER_DLL").filter(|v| !v.is_empty()).map(PathBuf::from) else {
        return;
    };
    load_mfg_dll(&dll);
}

pub(crate) fn load_mfg_from_menu() {
    let on = |k: &str| std::env::var(k).is_ok_and(|v| v.trim() == "1");
    if !on("LEILA_MFG_UNLOCKER") {
        return;
    }
    if !on("LEILA_FRAMEGEN") {
        println!("MFG Unlocker is on but not loaded: this start has no DLSS frame generation (off, or");
        println!("AMD's FSR 3 picked), the one thing it unlocks. A start with it on or ready loads it.");
        return;
    }
    if let Some(dll) = mfg_dll() {
        load_mfg_dll(&dll);
    }
}

pub(crate) fn load_mods() {
    let Some(dir) = home().ok().map(|h| h.join("mods")) else {
        return;
    };
    let Ok(listed) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut dlls: Vec<PathBuf> = listed
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")))
        .collect();
    dlls.sort();
    for dll in dlls {
        let name = dll.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match leila_hle::streamline::load_mod(&format!("mod {name} (leila\\mods)"), &dll) {
            Ok(()) => println!("Mod {name} loaded ({}).", dll.display()),
            Err(code) => println!("Mod {name} did not load (Windows error {code}): running without it."),
        }
    }
}

fn d3d12_dir() -> Result<PathBuf> {
    let program = std::env::current_exe().context("this program's own path")?;
    Ok(program.parent().map(Path::to_path_buf).unwrap_or_default().join("D3D12"))
}

fn shader_model() -> Option<((u32, u32), Option<String>)> {
    let program = std::env::current_exe().ok()?;
    let out = std::process::Command::new(program)
        .arg("shader-model")
        .env_remove("LEILA_LOG_FILE")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    read_shader_model(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(windows)]
fn card_has_hardware_rt() -> bool {
    let Ok(program) = std::env::current_exe() else { return false };
    std::process::Command::new(program)
        .arg("hardware-rt")
        .env_remove("LEILA_LOG_FILE")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).lines().any(|l| l.trim() == "dxr 1.1"))
}

fn prefer_hardware_rt(s: &mut BTreeMap<String, String>, card: impl FnOnce() -> bool) -> bool {
    let on = |k: &str| s.get(k).is_some_and(|v| v == "1");
    if !on("LEILA_BVH_BUILDER") || s.contains_key("LEILA_HW_RT") || s.get("LEILA_RT_HARDWARE").is_some_and(|v| v == "0") {
        return false;
    }
    if !card() {
        return false;
    }
    s.insert("LEILA_HW_RT".to_owned(), "1".to_owned());
    true
}

#[cfg(windows)]
pub(crate) fn prefer_hardware_rt_env() {
    let names = ["LEILA_BVH_BUILDER", "LEILA_HW_RT", "LEILA_RT_HARDWARE"];
    let mut s: BTreeMap<String, String> =
        names.iter().filter_map(|&k| std::env::var(k).ok().map(|v| (k.to_owned(), v))).collect();
    if prefer_hardware_rt(&mut s, card_has_hardware_rt) {
        unsafe { std::env::set_var("LEILA_HW_RT", "1") };
        println!("Ray tracing runs on this card's ray tracing cores (LEILA_HW_RT=1; LEILA_RT_HARDWARE=0: in shaders).");
        if let Some(log) = std::env::var_os("LEILA_LOG_FILE") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(log) {
                let _ = writeln!(f, "# ray tracing: on the card's cores (LEILA_HW_RT=1 from F1 RAY TRACING; LEILA_RT_HARDWARE=0 keeps it in shaders)");
            }
        }
    }
}

fn read_shader_model(text: &str) -> Option<((u32, u32), Option<String>)> {
    let (major, minor) = text.lines().rev().find_map(|l| l.trim().split_once('.'))?;
    let card = text.lines().find_map(|l| l.trim().strip_prefix("card ")).map(str::trim).filter(|c| !c.is_empty());
    Some(((major.parse().ok()?, minor.parse().ok()?), card.map(str::to_owned)))
}

fn fetch_d3d12(to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("creating {} (beside leila.exe)", to.display()))?;
    let script = std::env::temp_dir().join(format!("leila-get-d3d12-{}.ps1", std::process::id()));
    std::fs::write(&script, FETCH_D3D12).with_context(|| format!("writing {}", script.display()))?;
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-To")
        .arg(to)
        .status()
        .context("starting Windows PowerShell")?;
    let _ = std::fs::remove_file(&script);
    anyhow::ensure!(
        status.success() && to.join("D3D12Core.dll").is_file(),
        "Microsoft's Direct3D 12 runtime did not arrive (see above)"
    );
    Ok(())
}

pub(crate) fn get_d3d12() -> Result<()> {
    fetch_d3d12(&d3d12_dir()?)
}

fn check_shader_model() -> Result<()> {
    if crate::on_wine() {
        return Ok(());
    }
    let needed = leila_hle::streamline::SHADER_MODEL_NEEDED;
    let asked = shader_model();
    let on = asked.as_ref().and_then(|(_, card)| card.as_deref()).map(|c| format!(" on {c}")).unwrap_or_default();
    let found = asked.map(|(model, _)| model);
    let to = d3d12_dir()?;
    let had = to.join("D3D12Core.dll").is_file();
    let windows_10 = !had && crate::windows_build().is_some_and(|build| build < 22000);
    if found.is_some_and(|found| found >= needed) && !windows_10 {
        return Ok(());
    }
    if !had {
        match found {
            Some(found) if found < needed => {
                println!("This PC's Direct3D 12 runs shader model {}.{}{on}, and the game's translated shaders need 6.6.", found.0, found.1);
                println!("Windows 10's own Direct3D 12 stops at 6.5; Microsoft's newer runtime (the D3D12 Agility SDK)");
                println!("runs 6.6.");
            }
            Some(_) => {
                println!("This is Windows 10: its own Direct3D 12 refuses root signatures the game's translated shaders");
                println!("need, and the game would close at the start. Microsoft's newer runtime (the D3D12 Agility SDK)");
                println!("takes them.");
            }
            None => {
                println!("No Direct3D 12 device could be made with this PC's own runtime, and the game's translated");
                println!("shaders need shader model 6.6. Microsoft's newer runtime (the D3D12 Agility SDK) runs 6.6.");
            }
        }
        println!("It is Microsoft's own, under Microsoft's licence, from nuget.org (about 22 MB, once),");
        println!("and goes into {}.", to.display());
        let yes = if std::io::stdin().is_terminal() {
            print!("Download it now? [Y/n] ");
            let _ = std::io::stdout().flush();
            let mut answer = String::new();
            let _ = std::io::stdin().read_line(&mut answer);
            !answer.trim().to_ascii_lowercase().starts_with('n')
        } else {
            true
        };
        if yes {
            match fetch_d3d12(&to) {
                Ok(()) => {
                    crate::match_d3d12_core();
                    match shader_model().map(|(model, _)| model) {
                        Some(now) if now >= needed => {
                            println!("Shader model {}.{} with Microsoft's runtime. Starting the game.", now.0, now.1);
                            return Ok(());
                        }
                        Some(now) => {
                            println!("With Microsoft's runtime the GPU{on} still runs shader model {}.{}.", now.0, now.1);
                        }
                        None => println!("With Microsoft's runtime still no Direct3D 12 device could be made."),
                    }
                }
                Err(e) => println!("{e:#}"),
            }
        }
    }
    if found.is_some_and(|found| found >= needed) {
        println!("Starting with Windows 10's own Direct3D 12: the game may close at the start.");
        println!("`leila get-d3d12` fetches Microsoft's newer runtime later.");
        return Ok(());
    }
    let Some(now) = shader_model().map(|(model, _)| model).or(found) else { return Ok(()) };
    if now >= needed {
        return Ok(());
    }
    anyhow::bail!(
        "this PC's Direct3D 12 runs shader model {}.{}{on}, and the game needs 6.6: every shader would be \
         refused and the game would close at once. {}",
        now.0,
        now.1,
        if to.join("D3D12Core.dll").is_file() {
            runtime_in_place_advice(crate::windows_build())
        } else {
            "`leila get-d3d12` fetches Microsoft's newer runtime into D3D12 beside leila.exe; \
             or use Windows 11"
                .to_owned()
        }
    )
}

fn runtime_in_place_advice(build: Option<u32>) -> String {
    match build {
        Some(build) if build < 22000 => format!(
            "Microsoft's newer runtime is in place (D3D12 beside leila.exe), and this Windows 10 \
             (build {build}) did not take it. Windows 10 loads it from version 1909 with its updates \
             (build 18363.1350, or 19041.789 for 2004 and 20H2; 1809 and LTSC 2019 not at all): \
             update Windows (Windows Update), or the graphics driver"
        ),
        _ => "Microsoft's newer runtime is in place (D3D12 beside leila.exe), so it is the graphics \
              driver: update it, or use Windows 11"
            .to_owned(),
    }
}

fn mod_dlls(here: &Path) -> Vec<String> {
    const NAMES: [&str; 7] = ["winmm.dll", "version.dll", "dxgi.dll", "d3d12.dll", "xinput1_4.dll", "dinput8.dll", "winhttp.dll"];
    NAMES.iter().filter(|n| here.join(n).is_file()).map(|n| (*n).to_owned()).collect()
}

const MEMORY_NEEDED_GB: u64 = 52;

fn page_files_most_mb(files: &[String]) -> Option<u64> {
    let mut most = 0;
    for file in files {
        if file.starts_with('?') {
            return None;
        }
        let mut words = file.split_whitespace().rev();
        let (Some(max), Some(min), Some(_path)) = (words.next(), words.next(), words.next()) else { return None };
        let (Ok(min), Ok(max)) = (min.parse::<u64>(), max.parse::<u64>()) else { return None };
        if min == 0 && max == 0 {
            return None;
        }
        most += max;
    }
    Some(most)
}

fn memory_warning(ram: u64, files: &[String]) -> Option<String> {
    let most_mb = page_files_most_mb(files)?;
    let ram_gb = ram as f64 / (1u64 << 30) as f64;
    let total_gb = ram_gb + most_mb as f64 / 1024.0;
    if total_gb >= MEMORY_NEEDED_GB as f64 {
        return None;
    }
    let file = if most_mb == 0 { "no page file".to_owned() } else { format!("a page file of at most {:.0} GB", most_mb as f64 / 1024.0) };
    let needed_mb = (MEMORY_NEEDED_GB as f64 - ram_gb).ceil() * 1024.0;
    Some(format!(
        "Windows can give programs at most {total_gb:.0} GB of memory on this PC: {ram_gb:.0} GB of RAM and {file}.\n\
         While the game runs it can take about 48 GB; when Windows runs out, the game stops, often with \"Failed to allocate\".\n\
         Fix: Start, type \"View advanced system settings\", then Performance: Settings, Advanced, Virtual memory: Change.\n\
         Tick \"Automatically manage paging file size for all drives\" (or set a maximum of at least {needed_mb:.0} MB),\n\
         then restart Windows."
    ))
}

fn warmup_mark(home: &Path, program: &Path) -> Option<PathBuf> {
    mark_path(home, program).filter(|mark| !mark.is_file())
}

fn relaunched() -> bool {
    std::env::var_os("LEILA_MENU_PLAY").is_some() || std::env::var_os("LEILA_RELAUNCHED_FROM").is_some()
}

fn mark_path(home: &Path, program: &Path) -> Option<PathBuf> {
    let bytes = std::fs::read(program).ok()?;
    let hash = blake3::hash(&bytes).to_hex();
    Some(home.join("warmed").join(&hash.as_str()[..16]))
}

fn set_restart(
    settings: &mut BTreeMap<String, String>,
    program: &Path,
    exe: &Path,
    options: &Play,
) {
    settings.insert(
        "LEILA_MENU_PLAY".to_owned(),
        program.to_string_lossy().into_owned(),
    );
    settings.insert(
        "LEILA_MENU_EXE".to_owned(),
        exe.to_string_lossy().into_owned(),
    );
    if let Ok(cwd) = std::env::current_dir() {
        settings.insert(
            "LEILA_MENU_CWD".to_owned(),
            cwd.to_string_lossy().into_owned(),
        );
    }
    settings.insert("LEILA_MENU_ARGS".to_owned(), restart_args(options));
}

pub(crate) struct Ready {
    pub(crate) exe: PathBuf,
    pub(crate) series_s: bool,
    pub(crate) warmup_mark: Option<PathBuf>,
    pub(crate) preload_mark: Option<PathBuf>,
}

pub(crate) fn preload_needed(ready: &Ready) -> Option<PathBuf> {
    if ready.warmup_mark.is_some() {
        return ready.warmup_mark.clone();
    }
    if std::env::var("LEILA_FIRST_START_PRELOAD").as_deref() == Ok("0") || relaunched() {
        return None;
    }
    let cfg = leila_core::Config::load().ok()?;
    let empty = needs_pipelines(&cfg.cache_dir.join("pipelines"));
    if empty && ready.preload_mark.is_some() {
        println!("The shader cache has no pipelines made for this version: preloading shaders before the game starts.");
        println!("This can take a while.");
    }
    empty.then(|| ready.preload_mark.clone()).flatten()
}

fn needs_pipelines(pipelines: &Path) -> bool {
    fn made_in(dir: &Path) -> bool {
        std::fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                made_in(&e.path())
            } else {
                e.file_name().to_string_lossy().starts_with("host-pipelines.bin") && e.metadata().is_ok_and(|m| m.len() > 0)
            }
        })
    }
    pipelines.join("known-pipelines.bin").is_file() && !made_in(pipelines)
}

pub(crate) fn prepare(o: &Play) -> Result<Ready> {
    let program = std::env::current_exe().context("this program's own path")?;
    let here = program.parent().map(Path::to_path_buf).unwrap_or_default();
    let exe = match &o.exe {
        Some(exe) => exe.clone(),
        None => [here.join(GAME), PathBuf::from(GAME)].into_iter().find(|p| p.is_file()).with_context(|| {
            format!(
                "no {GAME} beside this program ({}): put the program into your own dump's folder, \
                 or name the title's executable (`leila play <path to {GAME}>`)",
                here.display()
            )
        })?,
    };
    anyhow::ensure!(exe.is_file(), "no {}", exe.display());
    let exe =
        std::fs::canonicalize(&exe).map_or(exe, |canonical| without_verbatim_prefix(&canonical));

    check_shader_model()?;
    if let Some((ram, files)) = leila_hle::streamline::ram_and_page_files()
        && let Some(warning) = memory_warning(ram, &files)
    {
        println!("{warning}");
    }

    let home = home()?;
    std::fs::create_dir_all(&home).with_context(|| format!("creating {}", home.display()))?;
    let menu_file = home.join("leila-settings.txt");
    for line in migrate_settings(&menu_file) {
        println!("{line}");
    }
    let mut menu = parse_menu(&std::fs::read_to_string(&menu_file).unwrap_or_default());
    if safe_start() {
        menu.retain(|(k, _)| !SAFE_START_LEAVES_OUT.contains(&k.as_str()));
        println!("Safe start (Shift held): resolution, ray tracing, preset, frame generation, texture quality and the video memory limit are the defaults for this start. Change them in F1.");
    }
    let picked = menu.iter().rev().find(|(k, _)| k == "LEILA_MENU_DLSS").map(|(_, v)| v.as_str());
    let (planned, _) = settings(o, &menu, Some(Path::new(".")));
    let uses_pc_fsr = planned.get("LEILA_PC_FSR").is_some_and(|v| v == "1");
    if !uses_pc_fsr && planned.contains_key("LEILA_DLSS") && streamline_dir(&here).is_none() {
        offer_dlss(picked.is_some_and(|d| DLSS_MODES.contains(&d)));
    }
    let streamline = streamline_dir(&here);
    let (mut s, series_s) = settings(o, &menu, streamline.as_deref());
    let no_dlss_note = s.remove(NO_DLSS_NOTE).unwrap_or_default();
    if s.get("LEILA_MNK").is_some_and(|v| v == "1") && !s.contains_key("LEILA_MNK_BINDINGS") {
        let file = home.join("bindings.ini");
        let _ = default_bindings(&file);
        if file.is_file() {
            println!("mouse/keyboard on: keys and sensitivity in {}", file.display());
            s.insert("LEILA_MNK_BINDINGS".to_owned(), file.to_string_lossy().into_owned());
        }
    }
    if s.contains_key("LEILA_FSR_FRAMEGEN") || uses_pc_fsr {
        if !uses_pc_fsr && fidelityfx_dir(&here).is_none() {
            let chosen = s.get("LEILA_MENU_FG_TYPE").is_some_and(|t| matches!(t.as_str(), "fsr" | "fsr4"));
            let card = leila_hle::streamline::adapter_name().unwrap_or_default();
            if chosen || !leila_hle::streamline::dlss_framegen_card(&card) {
                offer_fsr(if chosen { "" } else { &card });
            }
        }
        if let Some(dir) = fidelityfx_dir(&here) {
            s.insert("LEILA_FIDELITYFX_DIR".to_owned(), dir.to_string_lossy().into_owned());
        }
    }
    let mods = mod_dlls(&here);
    if s.contains_key("LEILA_DLSS")
        && !menu.iter().any(|(k, _)| k == "LEILA_MFG_UNLOCKER")
        && !s.contains_key("LEILA_MFG_UNLOCKER")
        && mods.is_empty()
        && let Some(card) = leila_hle::streamline::adapter_name().filter(|c| older_rtx(c))
        && offer_mfg(&card, &menu_file)
    {
        s.insert("LEILA_MFG_UNLOCKER".to_owned(), "1".to_owned());
    }
    let forced = s.get("LEILA_FORCE_MFG_RTX40").map(String::as_str)
        .or_else(|| menu.iter().find(|(k, _)| k == "LEILA_FORCE_MFG_RTX40").map(|(_, v)| v.as_str()))
        == Some("1");
    if forced {
        force_mfg(&mut s);
    }
    if s.get("LEILA_MFG_UNLOCKER").is_some_and(|v| v == "1")
        && let Some(dll) = mfg_dll()
    {
        if mfg_loaded(&s) {
            s.insert("LEILA_MFG_UNLOCKER_DLL".to_owned(), dll.to_string_lossy().into_owned());
        } else {
            println!("MFG Unlocker is on but not loaded: this start has no DLSS frame generation (off, or");
            println!("AMD's FSR 3 picked), the one thing it unlocks. A start with it on or ready loads it.");
        }
    }
    let restart = s.contains_key("LEILA_WARMUP_RESTART");
    let named_cache = leila_core::folders::cache_named();
    let first_start = s.get("LEILA_FIRST_START_PRELOAD").is_none_or(|v| v != "0") && !relaunched();
    let warmup_mark = if restart || named_cache || !first_start { None } else { warmup_mark(&home, &program) };
    let preload_mark = (!restart).then(|| mark_path(&home, &program)).flatten();
    if warmup_mark.is_some() {
        println!("The shaders are not fully preloaded for this version of leila.exe: preloading them before the game starts.");
        println!("This can take a while. \"Play now\" in the window starts the game at once; what was made is kept.");
    }
    s.insert("LEILA_MENU_FILE".to_owned(), menu_file.to_string_lossy().into_owned());
    set_restart(&mut s, &program, &exe, o);
    let log = log_file(&home.join("logs"))?;
    let console = if series_s { "series-s" } else { "series-x" };
    let line: Vec<String> = s.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let mods_line = if mods.is_empty() {
        String::new()
    } else {
        println!("Beside this program, loaded in its place by Windows: {} (a mod, e.g. MFG Unlocker).", mods.join(", "));
        format!("# beside leila.exe (mods, loaded instead of Windows' own): {}\n", mods.join(" "))
    };
    let note_lines: String = no_dlss_note.lines().map(|l| format!("# {l}\n")).collect();
    for l in no_dlss_note.lines() {
        println!("{l}");
    }
    std::fs::write(&log, format!("# console={console} build=release version={} switches: {}\n{mods_line}{note_lines}", leila_hle::start_notice::BUILD, line.join(" ")))
        .with_context(|| format!("writing {}", log.display()))?;
    println!("Log: {}", log.display());
    s.insert("LEILA_LOG_FILE".to_owned(), log.to_string_lossy().into_owned());

    let leftover = leftovers(std::env::vars_os().filter_map(|(k, _)| k.into_string().ok()));
    unsafe {
        for k in leftover {
            std::env::remove_var(k);
        }
        for (k, v) in &s {
            std::env::set_var(k, v);
        }
    }
    keep_ram();
    Ok(Ready { exe, series_s, warmup_mark, preload_mark })
}

fn keep_ram() {
    let Some(gb) = std::env::var("LEILA_KEEP_RAM_GB")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|gb| *gb > 0)
    else {
        return;
    };
    if std::env::var("LEILA_RAM_TRIM").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "whole" | "soft")) {
        println!("Memory: LEILA_KEEP_RAM_GB={gb} left off, LEILA_RAM_TRIM hands memory back instead.");
        return;
    }
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn SetProcessWorkingSetSizeEx(process: isize, min: usize, max: usize, flags: u32) -> i32;
        fn GetLastError() -> u32;
    }
    const FLAGS: u32 = 0x1 | 0x8;
    let min = gb << 30;
    let (ok, error) = unsafe {
        let ok = SetProcessWorkingSetSizeEx(GetCurrentProcess(), min, min.saturating_mul(2), FLAGS) != 0;
        (ok, if ok { 0 } else { GetLastError() })
    };
    if ok {
        println!("Memory: at least {gb} GB of the game's memory is kept in RAM (LEILA_KEEP_RAM_GB).");
    } else {
        println!("Memory: Windows refused to keep {gb} GB in RAM (error {error}); running without it.");
    }
}

pub(crate) fn apply_defaults() {
    #[derive(clap::Parser)]
    struct Plain {
        #[command(flatten)]
        play: Play,
    }
    use clap::Parser;
    let Ok(home) = home() else { return };
    let menu = parse_menu(&std::fs::read_to_string(home.join("leila-settings.txt")).unwrap_or_default());
    let (s, _) = settings(&Plain::parse_from(["play"]).play, &menu, None);
    unsafe {
        for (k, v) in s.iter().filter(|(k, _)| std::env::var_os(k).is_none()) {
            std::env::set_var(k, v);
        }
    }
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn restart_args(o: &Play) -> String {
    let mut args = vec!["play".to_owned(), "$env:LEILA_MENU_EXE".to_owned()];
    if o.series_s {
        args.push("--series-s".to_owned());
    }
    args.extend(["--res".to_owned(), quoted(&o.res), "--dlss".to_owned(), quoted(&o.dlss)]);
    if let Some(x) = o.framegen {
        args.extend(["--framegen".to_owned(), x.to_string()]);
    }
    if o.framegen_ready && !o.no_framegen_ready {
        args.push("--framegen-ready".to_owned());
    }
    args.extend(["--fg-type".to_owned(), quoted(&o.fg_type), "--fps".to_owned(), o.fps.to_string()]);
    for more in &o.more {
        args.extend(["--set".to_owned(), quoted(more)]);
    }
    args.join(" ")
}

fn leftovers(names: impl Iterator<Item = String>) -> Vec<String> {
    names.filter(|k| stale_switch(k)).collect()
}

pub(crate) fn console_is_ours() -> bool {
    use windows_sys::Win32::System::Console::GetConsoleProcessList;
    let mut ids = [0u32; 4];
    let count = unsafe { GetConsoleProcessList(ids.as_mut_ptr(), ids.len() as u32) };
    count == 1 || std::env::var_os("LEILA_MENU_PLAY").is_some()
}

fn console_window() -> Option<windows_sys::Win32::Foundation::HWND> {
    use windows_sys::Win32::System::Console::GetConsoleWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GA_ROOTOWNER, GetAncestor};
    unsafe {
        let console = GetConsoleWindow();
        if console.is_null() {
            return None;
        }
        let top = GetAncestor(console, GA_ROOTOWNER);
        Some(if top.is_null() { console } else { top })
    }
}

pub(crate) fn minimise_console(ours: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_SHOWMINNOACTIVE, ShowWindow};
    if !ours || std::env::var_os("LEILA_SHOW_CONSOLE").is_some_and(|v| v == "1") {
        return;
    }
    if let Some(window) = console_window() {
        unsafe { ShowWindow(window, SW_SHOWMINNOACTIVE) };
    }
}

pub(crate) fn restore_console() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_RESTORE, ShowWindow};
    if let Some(window) = console_window() {
        unsafe { ShowWindow(window, SW_RESTORE) };
    }
}

pub(crate) fn hold_window() {
    if std::io::stdin().is_terminal() {
        print!("Press Enter to close this window.");
        let _ = std::io::stdout().flush();
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_logs_are_kept_under_any_of_their_names() {
        let dir = tempfile::tempdir().unwrap();
        let mut names = Vec::new();
        for day in 10..20 {
            names.push(format!("play-202611{day}-120000-1.log"));
        }
        for day in 27..30 {
            names.push(format!("victory-nvidia-play-202611{day}-120000-1.log"));
        }
        for hour in 10..13 {
            names.push(format!("{LOG_PREFIX}20261202-{hour}0000-1.log"));
        }
        names.push("notes.txt".into());
        for name in &names {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        let new = log_file(dir.path()).unwrap();
        assert!(new.file_name().unwrap().to_string_lossy().starts_with(LOG_PREFIX));
        let mut left: Vec<String> =
            std::fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        let mut kept: Vec<String> = names[7..].to_vec();
        kept.sort();
        assert_eq!(left, kept, "the nine newest and the other file; the new log makes ten");
    }

    #[test]
    fn a_fetch_is_finished_only_with_every_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("sl.interposer.dll"), b"").unwrap();
        assert!(has_streamline(dir.path()) && !fetched_streamline(dir.path()));
        for f in STREAMLINE_FILES {
            std::fs::write(dir.path().join(f), b"").unwrap();
        }
        assert!(fetched_streamline(dir.path()));
    }

    #[test]
    fn the_powershell_launcher_sets_no_play_default_differently() {
        let script = include_str!("../../../scripts/play-nvidia.ps1");
        let table = &script[script.find("$settings = @{").unwrap()..];
        let table = &table[..table.find("\n}").unwrap()];
        for line in table.lines().filter(|l| !l.trim_start().starts_with('#')) {
            for part in line.split(';') {
                let Some((name, value)) = part.split_once('=') else { continue };
                let (name, value) = (name.trim(), value.trim().trim_matches('\''));
                if let Some((_, ours)) = SETTINGS.iter().find(|(n, _)| *n == name) {
                    assert_eq!(value, *ours, "scripts\\play-nvidia.ps1 sets {name}={value}, play mode {name}={ours}");
                }
            }
        }
    }

    #[test]
    fn an_older_settings_file_loses_its_engine_switches_once() {
        let old = "# Saved\r\nLEILA_MENU_RES=1440\r\nLEILA_ALIAS_TARGETS=0\r\nLEILA_TEX_PARK=\r\nLEILA_AMBIENT=0.8\r\nLEILA_RELAY=2\r\nLEILA_TEXTURE_QUALITY=half\r\nLEILA_PANEL_SEE=25\r\n";
        let (new, gone) = migrated(old).unwrap();
        assert_eq!(
            new,
            "# Saved\r\nLEILA_MENU_RES=1440\r\nLEILA_AMBIENT=0.8\r\nLEILA_TEXTURE_QUALITY=half\r\nLEILA_PANEL_SEE=25\r\nLEILA_MENU_SETTINGS_VERSION=2\r\n"
        );
        assert_eq!(gone, ["LEILA_ALIAS_TARGETS=0", "LEILA_TEX_PARK=", "LEILA_RELAY=2"]);
        assert!(migrated(&new).is_none());
        assert!(migrated(&format!("{new}LEILA_ALIAS_TARGETS=0\r\n")).is_none());
        let (again, more) = migrated("LEILA_MENU_SETTINGS_VERSION=1\r\nLEILA_THIN=1\r\nLEILA_MENU_RT=off\r\n").unwrap();
        assert_eq!((again.as_str(), more), ("LEILA_MENU_RT=off\r\nLEILA_MENU_SETTINGS_VERSION=2\r\n", vec!["LEILA_THIN=1".to_owned()]));
        let (plain, none) = migrated("LEILA_MENU_RES=1440\r\n").unwrap();
        assert_eq!((plain.as_str(), none.len()), ("LEILA_MENU_RES=1440\r\nLEILA_MENU_SETTINGS_VERSION=2\r\n", 0));
    }

    #[test]
    fn ray_tracing_takes_the_cards_cores_where_it_has_them() {
        let map = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
        };
        let mut s = map(&[("LEILA_BVH_BUILDER", "1")]);
        assert!(prefer_hardware_rt(&mut s, || true));
        assert_eq!(s.get("LEILA_HW_RT").map(String::as_str), Some("1"));

        let mut s = map(&[("LEILA_BVH_BUILDER", "1")]);
        assert!(!prefer_hardware_rt(&mut s, || false), "a card without DXR 1.1 keeps the shaders' walk");
        assert!(!s.contains_key("LEILA_HW_RT"));

        for given in [
            map(&[("LEILA_BVH_BUILDER", "1"), ("LEILA_HW_RT", "0")]),
            map(&[("LEILA_BVH_BUILDER", "1"), ("LEILA_RT_HARDWARE", "0")]),
            map(&[("LEILA_BVH_BUILDER", "0")]),
            map(&[]),
        ] {
            let mut s = given.clone();
            assert!(!prefer_hardware_rt(&mut s, || panic!("the card is not asked here")));
            assert_eq!(s, given);
        }
    }

    #[test]
    fn clearing_the_shader_cache_leaves_the_translated_title() {
        let cache = std::env::temp_dir().join(format!("leila-clear-shaders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        for (file, bytes) in [("shaders/00/a.bin", 3), ("shaders/01/b.bin", 4), ("pipelines/known-pipelines.bin", 5), ("images/title.dll", 7)] {
            let path = cache.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, vec![0u8; bytes]).unwrap();
        }
        assert_eq!(clear_shaders_in(&cache).unwrap(), 12);
        assert!(!cache.join("shaders").exists());
        assert!(!cache.join("pipelines").exists());
        assert!(cache.join("images/title.dll").is_file());
        assert_eq!(clear_shaders_in(&cache).unwrap(), 0);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn shaders_of_another_translator_are_deleted_once() {
        let cache = std::env::temp_dir().join(format!("leila-stale-shaders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        let put = |file: &str, bytes: usize| {
            let path = cache.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, vec![0u8; bytes]).unwrap();
        };
        put("shaders/00/a.bin", 4);
        put("pipelines/host-pipelines.bin", 6);
        put("pipelines/host-pipelines.next", 2);
        put("pipelines/host-pipelines.lock", 0);
        put("pipelines/host-pipelines.tmp-1", 3);
        put("pipelines/adapters/gpu0/host-pipelines.bin", 8);
        put("pipelines/warm-done.txt", 5);
        put("pipelines/warm-bad.txt", 1);
        let book = [
            "pipelines/known-pipelines.bin",
            "pipelines/known-shaders.bin",
            "pipelines/early-pipelines.txt",
            "pipelines/slow-pipelines.txt",
            "pipelines/static-samplers.txt",
        ];
        for file in book {
            put(file, 9);
        }
        put("images/title.dll", 7);
        assert_eq!(clear_stale_in(&cache, "new 1").unwrap(), Some(29));
        assert!(!cache.join("shaders").exists());
        for gone in [
            "pipelines/host-pipelines.bin",
            "pipelines/host-pipelines.next",
            "pipelines/host-pipelines.lock",
            "pipelines/host-pipelines.tmp-1",
            "pipelines/adapters",
            "pipelines/warm-done.txt",
            "pipelines/warm-bad.txt",
        ] {
            assert!(!cache.join(gone).exists(), "{gone} should be deleted");
        }
        for kept in book {
            assert!(cache.join(kept).is_file(), "{kept} should be kept");
        }
        assert!(cache.join("images/title.dll").is_file());
        put("shaders/00/b.bin", 4);
        put("pipelines/adapters/gpu0/host-pipelines.bin", 8);
        assert_eq!(clear_stale_in(&cache, "new 1").unwrap(), None);
        assert!(cache.join("shaders/00/b.bin").is_file());
        assert!(cache.join("pipelines/adapters/gpu0/host-pipelines.bin").is_file());
        assert_eq!(clear_stale_in(&cache, "newer 1").unwrap(), Some(12));
        for kept in book {
            assert!(cache.join(kept).is_file(), "{kept} should survive a second translator change");
        }
        assert_eq!(std::fs::read_to_string(cache.join(TRANSLATOR_MARK)).unwrap(), "newer 1");
        let _ = std::fs::remove_file(cache.join(TRANSLATOR_MARK));
        assert_eq!(clear_stale_in(&cache, "newest 1").unwrap(), None);
        assert_eq!(std::fs::read_to_string(cache.join(TRANSLATOR_MARK)).unwrap(), "newest 1");
        for kept in book {
            assert!(cache.join(kept).is_file());
        }
        let _ = std::fs::remove_dir_all(&cache);
        assert_eq!(clear_stale_in(&cache, "new 1").unwrap(), None);
        assert!(cache.join(TRANSLATOR_MARK).is_file());
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn an_unsuccessful_preload_is_retried_on_the_next_start() {
        use std::os::windows::process::ExitStatusExt;
        use std::process::ExitStatus;

        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("launcher");
        std::fs::write(&program, b"test launcher").unwrap();
        let mark = warmup_mark(dir.path(), &program).unwrap();
        assert!(!mark.exists());

        finish_preload(Err(std::io::ErrorKind::NotFound.into()), Some(&mark), 0.0);
        assert_eq!(warmup_mark(dir.path(), &program).as_deref(), Some(mark.as_path()));

        finish_preload(Ok(ExitStatus::from_raw(1)), Some(&mark), 0.0);
        assert_eq!(warmup_mark(dir.path(), &program).as_deref(), Some(mark.as_path()));

        finish_preload(Ok(ExitStatus::from_raw(0)), Some(&mark), 0.0);
        assert!(mark.is_file());
        assert!(warmup_mark(dir.path(), &program).is_none());
    }

    #[test]
    fn the_default_bindings_are_never_written_over_a_file_that_is_there() {
        let home = std::env::temp_dir().join(format!("leila-default-bindings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let file = home.join("bindings.ini");
        default_bindings(&file).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), MNK_BINDINGS);
        for own in ["Y = E\nSensitivity = 0.3\n", ""] {
            std::fs::write(&file, own).unwrap();
            default_bindings(&file).expect("a file already there is not an error");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), own);
        }
        let nowhere = home.join("gone").join("bindings.ini");
        assert!(default_bindings(&nowhere).is_err());
        assert!(!nowhere.exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    fn options() -> Play {
        Play {
            exe: None,
            series_s: false,
            res: "1440".to_owned(),
            dlss: "quality".to_owned(),
            framegen: None,
            framegen_ready: false,
            no_framegen_ready: false,
            fg_type: "auto".to_owned(),
            fps: 1000,
            more: Vec::new(),
            preload: false,
        }
    }

    #[test]
    fn a_differently_cased_leila_leftover_is_cleared_too() {
        let names = [
            "leila_framegen",
            "Leila_Fps",
            "LEILA_GAME_DIR",
            "OTHER_LEILA",
            "leila_lowercase",
        ];
        let gone = leftovers(names.into_iter().map(String::from));
        assert_eq!(
            gone,
            ["leila_framegen", "Leila_Fps", "leila_lowercase"]
        );
    }

    #[test]
    fn restart_arguments_keep_the_title_path_out_of_powershell_source() {
        let launcher = Path::new(r"C:\Player’s files\leila-engine.exe");
        let title = Path::new(r"D:\Jeux 雪\Player's game.exe");
        let mut settings = BTreeMap::new();
        for (ready, disabled) in [(false, false), (true, false), (true, true)] {
            let o = Play {
                framegen_ready: ready,
                no_framegen_ready: disabled,
                ..options()
            };
            set_restart(&mut settings, launcher, title, &o);
            assert_eq!(Path::new(&settings["LEILA_MENU_PLAY"]), launcher);
            assert_eq!(Path::new(&settings["LEILA_MENU_EXE"]), title);
            assert_eq!(
                Path::new(&settings["LEILA_MENU_CWD"]),
                std::env::current_dir().unwrap()
            );
            let args = &settings["LEILA_MENU_ARGS"];
            assert!(args.starts_with("play $env:LEILA_MENU_EXE "));
            assert_eq!(
                args.split_whitespace().any(|arg| arg == "--framegen-ready"),
                ready && !disabled
            );
        }
    }

    #[test]
    fn a_restart_keeps_the_options_of_the_command_line() {
        use clap::Parser;
        #[derive(clap::Parser)]
        struct Line {
            #[command(flatten)]
            play: Play,
        }
        let first = [
            "x", "--series-s", "--dlss", "performance", "--framegen", "2", "--fg-type", "dlss", "--set", "LEILA_MFG_UNLOCKER=1", "--set",
            "LEILA_X=a b's", "--preload",
        ];
        let o = Line::try_parse_from(first).unwrap().play;
        let args = restart_args(&o);
        assert_eq!(
            args,
            r"play $env:LEILA_MENU_EXE --series-s --res '1440' --dlss 'performance' --framegen 2 --fg-type 'dlss' --fps 1000 --set 'LEILA_MFG_UNLOCKER=1' --set 'LEILA_X=a b''s'"
        );
        let mut words: Vec<String> = Vec::new();
        let (mut word, mut open, mut chars) = (String::new(), false, args.chars().peekable());
        while let Some(c) = chars.next() {
            match c {
                '\'' if open && chars.peek() == Some(&'\'') => {
                    word.push('\'');
                    chars.next();
                }
                '\'' => open = !open,
                ' ' if !open => words.push(std::mem::take(&mut word)),
                _ => word.push(c),
            }
        }
        words.push(word);
        assert_eq!(words[1], "$env:LEILA_MENU_EXE");
        let again = Line::try_parse_from(std::iter::once("x".to_owned()).chain(words.into_iter().skip(2))).unwrap().play;
        assert_eq!(restart_args(&again), args);
        assert!(o.preload && !again.preload);
        let plain = Line::try_parse_from(["x"]).unwrap().play;
        assert_eq!(
            restart_args(&plain),
            r"play $env:LEILA_MENU_EXE --res '1440' --dlss 'quality' --fg-type 'auto' --fps 1000"
        );
    }

    #[test]
    fn the_verbatim_prefix_goes_and_a_share_keeps_its_server() {
        let plain = |p: &str| without_verbatim_prefix(Path::new(p));
        assert_eq!(
            plain(r"\\?\C:\Games\NVIDIA\game_scarlett_master.exe"),
            Path::new(r"C:\Games\NVIDIA\game_scarlett_master.exe")
        );
        assert_eq!(
            plain(r"\\?\UNC\nas\games\NVIDIA\game_scarlett_master.exe"),
            Path::new(r"\\nas\games\NVIDIA\game_scarlett_master.exe")
        );
        assert_eq!(
            plain(r"D:\dump\game_scarlett_master.exe"),
            Path::new(r"D:\dump\game_scarlett_master.exe")
        );
    }

    #[cfg(windows)]
    #[test]
    fn one_game_runs_per_leila_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let first = one_at_a_time_in(tmp.path(), false).unwrap();
        assert!(first.is_some());
        let second = std::thread::scope(|s| s.spawn(|| one_at_a_time_in(tmp.path(), false).map(|m| m.is_some())).join().unwrap());
        assert!(second.unwrap_err().to_string().contains("already running"));
        let other = tmp.path().join("other");
        assert!(one_at_a_time_in(&other, false).unwrap().is_some());
        drop(first);
        let again = std::thread::scope(|s| s.spawn(|| one_at_a_time_in(tmp.path(), false).map(|m| m.is_some())).join().unwrap());
        assert!(again.unwrap(), "free once the first has ended");
    }

    #[test]
    fn play_keeps_the_storage_paths_when_resetting_switches() {
        for name in ["LEILA_HOME", "LEILA_Home", "LEILA_CACHE_DIR", "LEILA_DATA_DIR"] {
            assert!(!stale_switch(name), "{name}");
        }
        assert!(!stale_switch("LEILA_KEEP_OLD_SHADERS"));
        assert!(!stale_switch("Leila_Keep_Old_Shaders"));
        assert!(stale_switch("LEILA_PRELOAD"));
        assert!(stale_switch("LEILA_LOG_FILE"));
    }

    #[test]
    fn a_plain_start_is_the_launchers() {
        let dir = Path::new(r"C:\nvidia");
        let (s, series_s) = settings(&options(), &[], Some(dir));
        assert!(!series_s);
        for (k, v) in SETTINGS {
            assert_eq!(s.get(*k).map(String::as_str), Some(*v), "{k}");
        }
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!(get("LEILA_NATIVE_1440P"), Some("1"));
        assert_eq!((get("LEILA_DLSS"), get("LEILA_DLSS_MODE")), (Some("1"), Some("quality")));
        assert_eq!(get("LEILA_STREAMLINE_DIR"), Some(r"C:\nvidia"));
        assert!(!s.contains_key("LEILA_FRAMEGEN") && !s.contains_key("LEILA_FRAMEGEN_X"));
        assert!(!s.contains_key("LEILA_FSR_FRAMEGEN") && !s.contains_key("LEILA_TEXTURE_ROOM_PERCENT"));
        let mut o = options();
        o.framegen_ready = true;
        let (s, _) = settings(&o, &[], Some(dir));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("LEILA_FRAMEGEN"), get("LEILA_FRAMEGEN_X")), (Some("1"), Some("0")));
        assert_eq!(get("LEILA_TEXTURE_ROOM_PERCENT"), Some("86"));
        assert_eq!(get("LEILA_FRAMEGEN_ROOM_RESERVE"), Some("1"));
        assert_eq!(get("LEILA_FRAME_INTERVAL_US"), Some("1000"));
        assert_eq!((get("LEILA_MENU_DLSS"), get("LEILA_MENU_FRAMEGEN")), (Some("quality"), Some("0")));
        assert_eq!((get("LEILA_MENU_CONSOLE"), get("LEILA_MENU_FPS")), (Some("series-x"), Some("1000")));
    }

    #[test]
    fn a_book_without_made_pipelines_is_preloaded() {
        let dir = std::env::temp_dir().join(format!("leila-needs-pipelines-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("adapters/gpu0")).unwrap();
        assert!(!needs_pipelines(&dir));
        std::fs::write(dir.join("known-pipelines.bin"), [1u8; 8]).unwrap();
        assert!(needs_pipelines(&dir));
        std::fs::write(dir.join("adapters/gpu0/host-pipelines.bin"), [1u8; 8]).unwrap();
        assert!(!needs_pipelines(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ultra_performance_overrides_every_row() {
        let menu = parse_menu(
            "LEILA_MENU_CONSOLE=series-x
LEILA_MENU_S_RES=720
LEILA_HW_RT=1
LEILA_AMBIENT=1
LEILA_LEAVE_OUT=
LEILA_MENU_ULTRA=1
",
        );
        let (s, series_s) = settings(&options(), &menu, Some(Path::new("sdk")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert!(series_s);
        assert_eq!(get("LEILA_DLSS_MODE"), Some("performance"));
        assert_eq!(get("LEILA_MENU_S_RES"), Some("540"));
        for k in ULTRA_OFF {
            assert!(!s.contains_key(*k), "{k} still set");
        }
        assert_eq!(get("LEILA_LEAVE_OUT"), Some(ULTRA_LEAVE_OUT));
        assert_eq!((get("LEILA_VRAM_BUDGET_MB"), get("LEILA_MEMORY_CARD_MB")), (Some("6144"), Some("1536")));
        assert_eq!(get("LEILA_MENU_ULTRA"), Some("1"));
        let (s, series_s) = settings(&options(), &parse_menu("LEILA_MENU_ULTRA=0
"), None);
        assert!(!series_s && !s.contains_key("LEILA_VRAM_BUDGET_MB"));
        assert_eq!(s.get("LEILA_MENU_ULTRA").map(String::as_str), Some("0"));
    }

    #[test]
    fn ultra_performance_honours_the_saved_video_memory_limit() {
        let run = |limit: &str, cli_limit: Option<&str>| {
            let menu = parse_menu(&format!("LEILA_MENU_PRESET=ultra\n{limit}"));
            let mut opts = options();
            if let Some(value) = cli_limit {
                opts.more.push(format!("LEILA_VRAM_BUDGET_MB={value}"));
            }
            settings(&opts, &menu, Some(Path::new("sdk"))).0
        };
        let limit = "LEILA_VRAM_BUDGET_MB";
        let default = run("", None);
        assert_eq!(default.get(limit).map(String::as_str), Some("6144"));
        let auto = run("LEILA_VRAM_BUDGET_MB=\n", None);
        assert!(!auto.contains_key(limit));
        assert_eq!(auto.get("LEILA_MEMORY_CARD_MB").map(String::as_str), Some("1536"));
        let saved = run("LEILA_VRAM_BUDGET_MB=8192\n", None);
        assert_eq!(saved.get(limit).map(String::as_str), Some("8192"));
        let cli = run("LEILA_VRAM_BUDGET_MB=\n", Some("10240"));
        assert_eq!(cli.get(limit).map(String::as_str), Some("10240"));
    }

    #[test]
    fn presets_and_the_one_ray_tracing_row() {
        let run = |text: &str| settings(&options(), &parse_menu(text), Some(Path::new("sdk"))).0;
        let get = |s: &BTreeMap<String, String>, k: &str| s.get(k).cloned();
        let s = run("LEILA_MENU_PRESET=ultra\r\n");
        assert_eq!(get(&s, "LEILA_VRAM_BUDGET_MB").as_deref(), Some("6144"));
        assert_eq!(get(&s, "LEILA_MENU_PRESET").as_deref(), Some("ultra"));
        let s = run("LEILA_MENU_ULTRA=1\r\nLEILA_MENU_PRESET=max\r\n");
        assert_eq!((get(&s, "LEILA_VRAM_BUDGET_MB"), get(&s, "LEILA_MENU_PRESET").as_deref()), (None, Some("max")));
        assert_eq!(get(&run("LEILA_MENU_ULTRA=1\r\n"), "LEILA_MENU_PRESET").as_deref(), Some("ultra"));
        assert_eq!(get(&run(""), "LEILA_MENU_PRESET").as_deref(), Some("custom"));
        let s = run("LEILA_HW_RT=1\r\nLEILA_MENU_RT=software\r\n");
        assert_eq!((get(&s, "LEILA_BVH_BUILDER").as_deref(), get(&s, "LEILA_HW_RT")), (Some("1"), None));
        let s = run("LEILA_BVH_BUILDER=1\r\nLEILA_MENU_RT=hardware\r\n");
        assert_eq!((get(&s, "LEILA_BVH_BUILDER"), get(&s, "LEILA_HW_RT").as_deref()), (None, Some("1")));
        let s = run("LEILA_BVH_BUILDER=1\r\nLEILA_MENU_RT=off\r\n");
        assert_eq!((get(&s, "LEILA_BVH_BUILDER"), get(&s, "LEILA_HW_RT")), (None, None));
        assert_eq!(get(&run("LEILA_HW_RT=1\r\n"), "LEILA_MENU_RT").as_deref(), Some("hardware"));
        assert_eq!(get(&run("LEILA_BVH_BUILDER=1\r\n"), "LEILA_MENU_RT").as_deref(), Some("software"));
        assert_eq!(get(&run(""), "LEILA_MENU_RT").as_deref(), Some("off"));
    }

    #[test]
    fn without_nvidias_files_there_is_no_dlss() {
        let (s, _) = settings(&options(), &[], None);
        let get = |k: &str| s.get(k).map(String::as_str);
        assert!(!s.contains_key("LEILA_DLSS") && !s.contains_key("LEILA_FRAMEGEN"));
        assert_eq!(get("LEILA_MENU_DLSS"), Some("off"));
        assert!(!s.contains_key("LEILA_FSR_FRAMEGEN") && !s.contains_key("LEILA_FRAMEGEN_X"));
        assert!(!s.contains_key("LEILA_TEXTURE_ROOM_PERCENT"));
        assert_eq!(get("LEILA_MENU_FG_TYPE"), Some("auto"));
        let mut o = options();
        o.framegen_ready = true;
        let (s, _) = settings(&o, &[], None);
        assert!(!s.contains_key("LEILA_FSR_FRAMEGEN") && !s.contains_key("LEILA_FRAMEGEN_X"));
    }

    #[test]
    fn saved_dlss_is_shown_even_when_the_download_failed() {
        let mut o = options();
        o.dlss = "off".into();
        let menu = parse_menu("LEILA_MENU_DLSS=quality\r\nLEILA_MENU_DLSS=balanced\r\n");
        let (missing, _) = settings(&o, &menu, None);
        assert_eq!(missing["LEILA_MENU_DLSS"], "balanced");
        assert!(!missing.contains_key("LEILA_DLSS"));
        assert!(!missing.contains_key("LEILA_DLSS_MODE"));
        let (installed, _) = settings(&o, &menu, Some(Path::new("sdk")));
        assert_eq!(installed["LEILA_DLSS_MODE"], "balanced");
        assert_eq!(installed["LEILA_DLSS"], "1");
    }

    #[test]
    fn experimental_fsr4_uses_pc_upscaling_without_streamline() {
        let mut options = options();
        options.fg_type = "fsr4".to_owned();
        options.framegen = Some(2);
        let (settings, _) = settings(&options, &[], None);
        assert_eq!(settings["LEILA_PC_FSR"], "1");
        assert_eq!(settings["LEILA_FSR_FRAMEGEN"], "4");
        assert_eq!(settings["LEILA_DLSS_MODE"], "quality");
        assert_eq!(settings["LEILA_MENU_FRAMEGEN"], "2");
        assert!(!settings.contains_key("LEILA_DLSS"));
        assert!(!settings.contains_key("LEILA_FRAMEGEN"));
    }

    #[test]
    fn what_dlss_off_turns_off_is_said() {
        let note = |o: &Play, menu: &str, dir: Option<&Path>| settings(o, &parse_menu(menu), dir).0.remove(NO_DLSS_NOTE);
        let mut o = options();
        assert_eq!(note(&o, "", None), None);
        (o.series_s, o.framegen, o.dlss) = (true, Some(2), "performance".to_owned());
        let said = note(&o, "", None).unwrap();
        assert!(said.contains("FRAME GEN OFF") && said.contains("SERIES S PICTURE"), "{said}");
        assert_eq!(note(&o, "", Some(Path::new("x"))), None);
        let said = note(&o, "LEILA_MENU_DLSS=off\r\nLEILA_MENU_S_RES=720\r\n", Some(Path::new("x"))).unwrap();
        assert!(said.contains("FRAME GEN OFF") && !said.contains("SERIES S PICTURE"), "{said}");
    }

    #[test]
    fn fsr_chosen_leaves_dlss_frame_generation_unasked() {
        let mut o = options();
        o.framegen = Some(3);
        let menu = parse_menu("LEILA_MENU_FG_TYPE=fsr\r\n");
        let (s, _) = settings(&o, &menu, Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("LEILA_DLSS"), get("LEILA_FRAMEGEN")), (Some("1"), None));
        assert_eq!((get("LEILA_FSR_FRAMEGEN"), get("LEILA_FRAMEGEN_X")), (Some("1"), Some("3")));
        assert_eq!((get("LEILA_MENU_FG_TYPE"), get("LEILA_MENU_FRAMEGEN")), (Some("fsr"), Some("3")));
        o.fg_type = "dlss".to_owned();
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        assert_eq!((s.get("LEILA_FRAMEGEN").map(String::as_str), s.get("LEILA_FSR_FRAMEGEN")), (Some("1"), None));
    }

    #[test]
    fn dlaa_at_4k_makes_room_for_the_full_scene() {
        let mut o = options();
        (o.res, o.dlss) = ("4k".to_owned(), "dlaa".to_owned());
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("LEILA_RT_HEAP_MB"), get("LEILA_SCENE_POOL_MB")), (Some("8000"), Some("1600")));
        assert_eq!(get("LEILA_NATIVE_SIZE"), None);
        for (res, dlss, series_s) in [("1440", "dlaa", false), ("4k", "quality", false), ("4k", "dlaa", true)] {
            let mut o = options();
            (o.res, o.dlss, o.series_s) = (res.to_owned(), dlss.to_owned(), series_s);
            let (s, _) = settings(&o, &[], Some(Path::new("x")));
            assert!(!s.contains_key("LEILA_RT_HEAP_MB") && !s.contains_key("LEILA_NATIVE_SIZE"), "{res} {dlss} {series_s}");
        }
    }

    #[test]
    fn dlaa_does_not_enable_fsr_frame_generation() {
        let mut o = options();
        o.dlss = "dlaa".to_owned();
        o.framegen = Some(3);
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!(get("LEILA_DLSS"), Some("1"));
        assert_eq!(get("LEILA_DLSS_MODE"), Some("dlaa"));
        assert!(!s.contains_key("LEILA_FSR_FRAMEGEN"));
        assert_eq!(get("LEILA_FRAMEGEN"), Some("1"));
    }

    #[test]
    fn what_the_menu_saved_goes_over_the_options() {
        let menu = parse_menu(
            "# Saved by the F1 menu\r\nLEILA_MENU_FRAMEGEN=6\r\nLEILA_MENU_CONSOLE=series-s\r\n\
             LEILA_MENU_DLSS=performance\r\nLEILA_MENU_FPS=60\r\nLEILA_BVH_BUILDER=\r\n\
             LEILA_AMBIENT=0.5\r\nLEILA_EARLY_DEPTH=\r\nnot a setting=1\r\n",
        );
        let (s, series_s) = settings(&options(), &menu, Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert!(series_s);
        assert_eq!(get("LEILA_NATIVE_1440P"), None);
        assert_eq!((get("LEILA_DLSS_MODE"), get("LEILA_FRAMEGEN_X")), (Some("performance"), Some("6")));
        assert_eq!(get("LEILA_TEXTURE_ROOM_PERCENT"), Some("80"));
        assert_eq!(get("LEILA_FRAME_INTERVAL_US"), Some("16667"));
        assert_eq!((get("LEILA_AMBIENT"), get("LEILA_EARLY_DEPTH")), (Some("0.5"), None));
        assert_eq!(get("LEILA_BVH_BUILDER"), None);
        assert_eq!(get("LEILA_MENU_FRAMEGEN"), Some("6"));
    }

    #[test]
    fn the_series_s_picture_size_sets_its_switches() {
        let get = |s: &BTreeMap<String, String>, k: &str| s.get(k).cloned();
        let s_menu = |more: &str| parse_menu(&format!("LEILA_MENU_CONSOLE=series-s
LEILA_MENU_DLSS=performance
{more}"));
        let (s, _) = settings(&options(), &s_menu(""), Some(Path::new("x")));
        assert_eq!((get(&s, "LEILA_NATIVE_1440P"), get(&s, "LEILA_MENU_S_OUT").as_deref()), (None, Some("")));
        let (s, _) = settings(&options(), &s_menu("LEILA_MENU_S_OUT=1440
"), Some(Path::new("x")));
        assert_eq!((get(&s, "LEILA_NATIVE_1440P").as_deref(), get(&s, "LEILA_NATIVE_SIZE")), (Some("1"), None));
        assert_eq!(get(&s, "LEILA_MENU_S_OUT").as_deref(), Some("1440"));
        let (s, _) = settings(&options(), &s_menu("LEILA_MENU_S_OUT=4k
"), Some(Path::new("x")));
        assert_eq!((get(&s, "LEILA_NATIVE_1440P").as_deref(), get(&s, "LEILA_NATIVE_SIZE").as_deref()), (Some("1"), Some("3840x2160")));
        let (s, _) = settings(&options(), &s_menu("LEILA_MENU_S_OUT=4k
"), None);
        assert_eq!((get(&s, "LEILA_NATIVE_1440P"), get(&s, "LEILA_MENU_S_OUT").as_deref()), (None, Some("")));
        assert!(get(&s, NO_DLSS_NOTE).is_some_and(|n| n.contains("1920X1080")));
        let (s, series_s) = settings(&options(), &parse_menu("LEILA_MENU_CONSOLE=series-x
LEILA_MENU_DLSS=quality
LEILA_MENU_S_OUT=4k
"), Some(Path::new("x")));
        assert!(!series_s);
        assert_eq!(get(&s, "LEILA_NATIVE_SIZE"), None);
        assert_eq!(get(&s, "LEILA_MENU_S_OUT").as_deref(), Some(""));
    }

    #[test]
    fn the_series_s_picture_sets_the_scene() {
        let get = |s: &BTreeMap<String, String>, k: &str| s.get(k).cloned();
        let s_menu = |more: &str| parse_menu(&format!("LEILA_MENU_CONSOLE=series-s\r\n{more}"));
        let (s, _) = settings(&options(), &s_menu("LEILA_MENU_DLSS=balanced\r\n"), Some(Path::new("x")));
        assert_eq!(get(&s, "LEILA_MENU_S_RES").as_deref(), Some("626"));
        assert_eq!(get(&s, "LEILA_DLSS_MODE").as_deref(), Some("balanced"));
        let (s, _) = settings(&options(), &s_menu("LEILA_MENU_DLSS=quality\r\nLEILA_MENU_S_RES=540\r\n"), Some(Path::new("x")));
        assert_eq!(get(&s, "LEILA_DLSS_MODE").as_deref(), Some("performance"));
        assert_eq!(get(&s, "LEILA_MENU_DLSS").as_deref(), Some("performance"));
        assert_eq!(get(&s, "LEILA_FSR_PATH"), None);
        let (s, _) = settings(&options(), &s_menu("LEILA_MENU_DLSS=quality
LEILA_MENU_S_RES=360
"), Some(Path::new("x")));
        assert_eq!(get(&s, "LEILA_DLSS_MODE").as_deref(), Some("ultraperformance"));
        assert_eq!(get(&s, "LEILA_MENU_S_RES").as_deref(), Some("360"));
        for more in ["LEILA_MENU_DLSS=dlaa\r\n", "LEILA_MENU_DLSS=dlaa\r\nLEILA_MENU_S_RES=1080\r\n"] {
            let (s, _) = settings(&options(), &s_menu(more), Some(Path::new("x")));
            assert_eq!(get(&s, "LEILA_DLSS_MODE").as_deref(), Some("quality"), "{more}");
            assert_eq!((get(&s, "LEILA_MENU_S_RES").as_deref(), get(&s, "LEILA_MENU_DLSS").as_deref()), (Some("720"), Some("quality")));
        }
        let mut o = options();
        (o.series_s, o.dlss) = (true, "dlaa".to_owned());
        let (s, series_s) = settings(&o, &[], Some(Path::new("x")));
        assert!(series_s);
        assert_eq!(get(&s, "LEILA_DLSS_MODE").as_deref(), Some("quality"));
        let (s, _) = settings(&options(), &parse_menu("LEILA_MENU_DLSS=dlaa\r\n"), Some(Path::new("x")));
        assert_eq!(get(&s, "LEILA_DLSS_MODE").as_deref(), Some("dlaa"));
        for (more, dir) in [("LEILA_MENU_DLSS=off\r\nLEILA_MENU_S_RES=540\r\n", Some(Path::new("x"))), ("LEILA_MENU_S_RES=540\r\n", None)] {
            let (s, _) = settings(&options(), &s_menu(more), dir);
            assert_eq!((get(&s, "LEILA_DLSS"), get(&s, "LEILA_FSR_PATH"), get(&s, "LEILA_DLSS_MODE")), (None, None, None));
            assert_eq!(get(&s, "LEILA_MENU_S_RES").as_deref(), Some("720"));
        }
        let (s, _) = settings(&options(), &s_menu("LEILA_MENU_DLSS=off\r\nLEILA_MENU_S_RES=720\r\n"), None);
        assert_eq!((get(&s, "LEILA_FSR_PATH"), get(&s, "LEILA_DLSS_MODE")), (None, None));
        let (s, series_s) = settings(&options(), &parse_menu("LEILA_MENU_S_RES=540\r\n"), Some(Path::new("x")));
        assert!(!series_s);
        assert_eq!((get(&s, "LEILA_DLSS_MODE").as_deref(), get(&s, "LEILA_FSR_PATH")), (Some("quality"), None));
    }

    #[test]
    fn options_and_set_are_applied() {
        let mut o = options();
        (o.res, o.dlss, o.framegen, o.fps) = ("1080to1440".to_owned(), "off".to_owned(), Some(4), 30);
        o.more = vec!["LEILA_AMBIENT=0".to_owned(), "LEILA_NEW = 2".to_owned()];
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("LEILA_RENDER_1080P"), get("LEILA_NATIVE_1440P")), (Some("1"), None));
        assert_eq!((get("LEILA_DLSS"), get("LEILA_FRAMEGEN")), (None, None));
        assert_eq!(get("LEILA_FRAME_INTERVAL_US"), Some("33333"));
        assert_eq!((get("LEILA_AMBIENT"), get("LEILA_NEW")), (Some("0"), Some("2")));
    }

    #[test]
    fn an_explicit_texture_room_limit_is_not_marked_as_a_frame_generation_reserve() {
        let mut o = options();
        o.more = vec!["VICTORY_TEXTURE_ROOM_PERCENT=92".to_owned()];
        let (s, _) = settings(&o, &[], Some(Path::new(r"C:\nvidia")));
        assert_eq!(s.get("LEILA_TEXTURE_ROOM_PERCENT").map(String::as_str), Some("92"));
        assert!(!s.contains_key("LEILA_FRAMEGEN_ROOM_RESERVE"));
    }

    #[test]
    fn cards_with_dlss_frame_generation() {
        use leila_hle::streamline::dlss_framegen_card as fg;
        assert!(fg("NVIDIA GeForce RTX 5070") && fg("NVIDIA GeForce RTX 4070 SUPER") && fg("NVIDIA GeForce RTX 5090 Laptop GPU"));
        assert!(!fg("NVIDIA GeForce RTX 3080 Ti") && !fg("NVIDIA GeForce RTX 2060") && !fg("NVIDIA GeForce GTX 1080"));
        assert!(!fg("AMD Radeon RX 7900 XTX") && !fg("Intel(R) Arc(TM) A770 Graphics") && !fg(""));
        assert!(fg("NVIDIA RTX PRO 4000 Blackwell SFF Edition") && fg("NVIDIA RTX PRO 6000 Blackwell Workstation Edition"));
        assert!(fg("NVIDIA RTX 2000 Ada Generation") && fg("NVIDIA RTX 6000 Ada Generation") && fg("NVIDIA RTX 3500 Ada Generation Laptop GPU"));
        assert!(!fg("Quadro RTX 5000") && !fg("NVIDIA Quadro RTX 4000") && !fg("NVIDIA RTX A4500") && !fg("NVIDIA RTX A500 Laptop GPU"));
    }

    #[test]
    fn rtx_generations_from_names() {
        use leila_hle::streamline::rtx_generation as rg;
        assert_eq!(rg("NVIDIA GeForce RTX 3070"), Some((30, false)));
        assert_eq!(rg("NVIDIA GeForce RTX 5090 Laptop GPU"), Some((50, false)));
        assert_eq!(rg("NVIDIA RTX PRO 4000 Blackwell SFF Edition"), Some((50, true)));
        assert_eq!(rg("NVIDIA RTX 2000E Ada Generation"), Some((40, true)));
        assert_eq!(rg("NVIDIA RTX A2000 12GB"), Some((30, true)));
        assert_eq!(rg("Quadro RTX 8000"), Some((20, true)));
        assert_eq!((rg("NVIDIA GeForce GTX 1080"), rg("AMD Radeon RX 7900 XTX"), rg("")), (None, None, None));
    }

    #[test]
    fn the_runtime_in_place_advice_names_windows_10s_floor() {
        let ten = runtime_in_place_advice(Some(17763));
        assert!(ten.contains("build 17763") && ten.contains("1909") && ten.contains("18363.1350"), "{ten}");
        assert!(ten.contains("update Windows") && ten.contains("graphics driver"), "{ten}");
        for build in [Some(22631), None] {
            let other = runtime_in_place_advice(build);
            assert!(other.contains("so it is the graphics driver") && !other.contains("1909"), "{other}");
        }
    }

    #[test]
    fn cards_offered_mfg_unlocker() {
        assert!(older_rtx("NVIDIA GeForce RTX 3080 Ti") && older_rtx("NVIDIA GeForce RTX 2060 SUPER") && older_rtx("NVIDIA GeForce RTX 3050 Laptop GPU"));
        assert!(!older_rtx("NVIDIA GeForce RTX 5070") && !older_rtx("NVIDIA GeForce RTX 4090") && !older_rtx("NVIDIA GeForce GTX 1080"));
        assert!(!older_rtx("NVIDIA RTX A2000") && !older_rtx("AMD Radeon RX 7900 XTX") && !older_rtx(""));
        assert!(!older_rtx("NVIDIA RTX 2000 Ada Generation") && !older_rtx("NVIDIA RTX 3500 Ada Generation Laptop GPU"));
        assert!(!older_rtx("NVIDIA RTX PRO 2000 Blackwell") && !older_rtx("Quadro RTX 5000"));
        assert!(older_rtx("NVIDIA GeForce RTX\u{2122} 3080") && !older_rtx("NVIDIA GeForce RTX\u{2122} 5080"));
        assert!(!older_rtx("NVIDIA RTX 2000 Ada Generation") && !older_rtx("NVIDIA RTX 3000 Ada Generation Laptop GPU"));
    }

    #[test]
    fn the_shader_model_answer_names_its_card() {
        let answer = "card NVIDIA GeForce RTX 5070 Ti\r\nruntime C:\\WINDOWS\\SYSTEM32\\D3D12Core.dll\r\n6.8\r\n";
        assert_eq!(read_shader_model(answer), Some(((6, 8), Some("NVIDIA GeForce RTX 5070 Ti".to_owned()))));
        let older = "runtime C:\\Games\\D3D12\\D3D12Core.dll\r\n6.5\r\n";
        assert_eq!(read_shader_model(older), Some(((6, 5), None)));
        let none = "card Intel(R) UHD Graphics 630\r\nruntime C:\\WINDOWS\\SYSTEM32\\D3D12Core.dll\r\nnone\r\n";
        assert_eq!(read_shader_model(none), None);
        assert_eq!(read_shader_model(""), None);
    }

    #[test]
    fn mfg_unlocker_is_loaded_only_with_dlss_frame_generation() {
        let dir = Path::new(r"C:\nvidia");
        let on = parse_menu("LEILA_MFG_UNLOCKER=1\r\n");
        let loaded = |o: &Play, menu: &[(String, String)]| mfg_loaded(&settings(o, menu, Some(dir)).0);
        let mut o = options();
        assert!(!loaded(&o, &on));
        o.framegen = Some(2);
        assert!(loaded(&o, &on));
        assert!(!loaded(&o, &parse_menu("LEILA_MFG_UNLOCKER=1\r\nLEILA_MENU_FG_TYPE=fsr\r\n")));
        assert!(!loaded(&o, &[]));
        assert!(!loaded(&o, &parse_menu("LEILA_MFG_UNLOCKER=1\r\nLEILA_MFG_UNLOCKER=\r\n")));
        o.framegen = None;
        o.framegen_ready = true;
        assert!(loaded(&o, &on));
        assert!(!mfg_loaded(&settings(&o, &on, None).0));
    }

    #[test]
    fn paths_and_the_named_card_are_kept() {
        for k in [
            "LEILA_HOME",
            "LEILA_ADAPTER",
            "LEILA_CACHE_DIR",
            "LEILA_DATA_DIR",
            "LEILA_WHEEL_SCROLL_INVERT",
            "LEILA_MAP_DRAG_SENS",
            "LEILA_MAP_DRAG_INVERT",
            "LEILA_MENU_MOUSE",
            "LEILA_VEHICLE_AUTO_CENTER",
        ] {
            assert!(KEPT.contains(&k), "{k}");
        }
    }

    #[test]
    fn controller_menu_mode_survives_startup_cleanup() {
        assert!(KEPT.contains(&"LEILA_MENU_PAD"));
        assert!(!KEPT.contains(&"LEILA_MENU_ARGS"));
    }

    #[test]
    fn stamps_are_dates() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(1_795_753_200), "20261127-042000");
        assert_eq!(stamp(951_782_400), "20000229-000000");
    }

    #[test]
    fn page_files_as_windows_keeps_them() {
        let files = |f: &[&str]| f.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(page_files_most_mb(&[]), Some(0), "no page file");
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys 16384 32768"])), Some(32768));
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys 1024 2048", r"D:\page files\pagefile.sys 4096 8192"])), Some(10240));
        assert_eq!(page_files_most_mb(&files(&[r"?:\pagefile.sys"])), None);
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys"])), None);
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys 0 0"])), None);
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys 1024 2048", r"D:\pagefile.sys 0 0"])), None);
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys some 2048"])), None);
    }

    #[test]
    fn memory_warned_under_52_gb() {
        const GB: u64 = 1 << 30;
        let files = |f: &[&str]| f.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let warning = memory_warning(32 * GB, &files(&[r"C:\pagefile.sys 4096 8192"])).expect("40 GB in all");
        assert!(warning.contains("at most 40 GB") && warning.contains("32 GB of RAM and a page file of at most 8 GB"), "{warning}");
        assert!(warning.contains("at least 20480 MB"), "{warning}");
        assert!(memory_warning(16 * GB, &[]).expect("16 GB in all").contains("no page file"));
        assert_eq!(memory_warning(32 * GB, &files(&[r"C:\pagefile.sys 16384 20480"])), None, "52 GB");
        assert_eq!(memory_warning(64 * GB, &[]), None);
        assert_eq!(memory_warning(16 * GB, &files(&[r"?:\pagefile.sys"])), None);
    }
}
